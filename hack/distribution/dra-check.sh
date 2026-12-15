#!/usr/bin/env bash
# ADR-0037 on kind: a served model whose device comes from a DRA claim, a
# device fault injected as a DeviceTaintRule (NoExecute), and the recovery.
# On the current kube context, with the operator installed from the chart and
# the Kubernetes DRA example driver advertising two simulated GPUs
# (DeviceClass gpu.example.com) on the single node (the job does both):
#   H1  claim: with deviceClassName the pod gets one device from its own
#       ResourceClaim (allocated by the scheduler, driver gpu.example.com),
#       the driver's environment reaches the container (GPU_DEVICE_*), the
#       pod has no nvidia.com/gpu limit, and the first request after Ready
#       is a 200
#   H2  fault: a NoExecute taint on the allocated device starts the pod's
#       eviction (deletion requested) within 60 s; its replacement is allocated the other device, never
#       the tainted one, and the service is Ready again and answers 200
#       within 300 s of the taint (vLLM CPU starts in ~80 s on these runners)
#   H3  no healthy device: with the second device tainted too, the
#       replacement cannot be scheduled and, within 60 s of its eviction, the
#       VllmService reads Ready=False with the scheduler's reason in its
#       message ("pods unschedulable: ..."), not only in the pod's events
#   H4  repair: once both taint rules are deleted, the pending pod is
#       scheduled and the service is Ready again and answers 200 within 300 s
#   H5  no drain on a faulty device (ADR-0038): the pod evicted in H2 is
#       gone within 30 s of the taint, not after its 110 s pre-stop drain
#       (119 s before ADR-0038, run 49092144763); the operator logs the
#       shortened deletion. Amendment 1 (after run 1 refuted H5, 118 s: the
#       1.37 kubelet does not cut a running pre-stop hook): the drain now ends
#       once vLLM has nothing in flight; threshold unchanged
# A client pod in the cluster sends one request per second through the
# Service for the whole run; its failures are reported (not a hypothesis:
# with one replica, a device fault is an outage until the replacement is
# warm). Prints one JSON line, exits non-zero if any of H1-H4 is refuted.
set -euo pipefail
: "${IMAGE:?}" "${MODEL:?}" "${MODEL_REVISION:?}" "${VLLM_VERSION:?}"
k() { kubectl --request-timeout=30s "$@"; }
NS=dra
DRIVER=gpu.example.com
# The runner: vLLM's CPU image is measured on AVX-512 runners; record what
# this one has, so a crash on another CPU is read as such.
cpu=$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -1)
isa=$(grep -o -w -E 'amx_bf16|avx512f|avx512_bf16' /proc/cpuinfo | sort -u | paste -sd, - || true)
echo "runner cpu: $cpu (${isa:-avx2 only}), memory: $(free -m | awk '/^Mem:/{print $2" MiB total, "$7" MiB available"}')"
k create namespace "$NS"

k apply -f - <<YAML
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: dra
  namespace: $NS
spec:
  model: ${MODEL}
  replicas: 1
  warmupStrategy: Eager
  image: ${IMAGE}
  gpu: 0
  cpu: "1"
  memory: 6Gi
  healthPath: /health
  deviceClassName: ${DRIVER}
  extraArgs: ["--revision", "${MODEL_REVISION}", "--tokenizer-revision", "${MODEL_REVISION}", "--max-model-len", "2048", "--dtype", "bfloat16"]
  env:
    - name: VLLM_CPU_KVCACHE_SPACE
      value: "1"
YAML

phase() { k get vllmservice dra -n "$NS" -o jsonpath='{.status.phase}' 2>/dev/null || true; }
message() { k get vllmservice dra -n "$NS" -o jsonpath='{.status.message}' 2>/dev/null || true; }
ready_cond() { k get vllmservice dra -n "$NS" -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true; }
# The serving pod that is not being deleted (jsonpath filters cannot test for
# a missing field, so a go-template does it).
pod_name() { k get pods -n "$NS" -l app=dra --field-selector=status.phase!=Failed -o go-template='{{range .items}}{{if not .metadata.deletionTimestamp}}{{.metadata.name}}{{"\n"}}{{end}}{{end}}' 2>/dev/null | head -1; }
restarts() { k get pods -n "$NS" -l app=dra -o jsonpath='{.items[*].status.containerStatuses[*].restartCount}' 2>/dev/null || true; }
# The device allocated to a pod's claim, as driver/pool/device.
device_of() {
  k get resourceclaims -n "$NS" -o json | python3 -c '
import json, sys
pod = sys.argv[1]
for c in json.load(sys.stdin)["items"]:
    owners = [o["name"] for o in c["metadata"].get("ownerReferences", []) if o["kind"] == "Pod"]
    if pod not in owners:
        continue
    for r in (c.get("status", {}).get("allocation") or {}).get("devices", {}).get("results", []):
        print("/".join((r["driver"], r["pool"], r["device"])))
        break
' "$1"
}
wait_ready() { # timeout-seconds -> prints elapsed seconds, 0 if Ready + 200
  local t0=$SECONDS p
  while [ $((SECONDS - t0)) -lt "$1" ]; do
    p=$(phase)
    echo "  $((SECONDS - t0)) s phase=${p:-none} pod=$(pod_name) restarts=$(restarts)" >&2
    if [ "$p" = Ready ] && served; then echo $((SECONDS - t0)); return 0; fi
    sleep 5
  done
  echo -1
}
served() {
  local code
  code=$(k exec -n "$NS" client -- python3 -c '
import sys, urllib.request, json
body = json.dumps({"model": sys.argv[1], "prompt": "Kubernetes is", "max_tokens": 8}).encode()
req = urllib.request.Request("http://dra:8000/v1/completions", body, {"Content-Type": "application/json"})
try:
    print(urllib.request.urlopen(req, timeout=20).status)
except Exception as e:
    print(getattr(e, "code", 0))
' "$MODEL" 2>/dev/null || echo 0)
  [ "$code" = 200 ]
}
taint() { # rule-name driver/pool/device
  local d=${2#*/}
  k apply -f - <<YAML
apiVersion: resource.k8s.io/v1
kind: DeviceTaintRule
metadata:
  name: $1
spec:
  deviceSelector:
    driver: ${2%%/*}
    pool: ${d%%/*}
    device: ${d#*/}
  taint:
    key: example.com/gpu-fault
    value: injected
    effect: NoExecute
YAML
}

# The probe client: same image as the server (already on the node), labelled
# as a client the operator's NetworkPolicy admits; one request per second.
k run client -n "$NS" --image="$IMAGE" --image-pull-policy=Never \
  --labels="inference.michelecampi.dev/client=dra" --restart=Never \
  --command -- python3 -c '
import json, sys, time, urllib.request
body = json.dumps({"model": sys.argv[1], "prompt": "Kubernetes is", "max_tokens": 8}).encode()
while True:
    t = time.time()
    try:
        code = urllib.request.urlopen(urllib.request.Request("http://dra:8000/v1/completions", body, {"Content-Type": "application/json"}), timeout=20).status
    except Exception as e:
        code = getattr(e, "code", 0)
    print(json.dumps({"t": round(t, 1), "code": code}), flush=True)
    time.sleep(max(0.0, 1.0 - (time.time() - t)))
' "$MODEL"
k wait -n "$NS" --for=condition=Ready pod/client --timeout=180s

echo "== H1: the device comes from the pod's claim"
h1_ready=$(wait_ready 1200)
pod1=$(pod_name)
if [ -z "$pod1" ] || [ "$h1_ready" -lt 0 ]; then
  echo "H1 refuted: no Ready serving pod in 1200 s (pod='${pod1}', restarts=$(restarts), cpu ${isa:-avx2 only})" >&2
  exit 1
fi
dev1=$(device_of "$pod1")
gpu_env=$(k exec -n "$NS" "$pod1" -c inference -- env 2>/dev/null | grep -c '^GPU_DEVICE_[0-9]*=' || true)
limit=$(k get pod -n "$NS" "$pod1" -o jsonpath='{.spec.containers[0].resources.limits.nvidia\.com/gpu}')
claims=$(k get pod -n "$NS" "$pod1" -o jsonpath='{.spec.resourceClaims[*].resourceClaimTemplateName}')
echo "pod $pod1 device=$dev1 GPU_DEVICE_vars=$gpu_env nvidia-limit=${limit:-none} template=$claims ready_s=$h1_ready"
h1=false
if [ "$h1_ready" -ge 0 ] && [ "${dev1%%/*}" = "$DRIVER" ] && [ "$gpu_env" -ge 1 ] && [ -z "$limit" ]; then h1=true; fi

echo "== H2: NoExecute taint on $dev1"
t_taint=$SECONDS
t_taint_epoch=$(date +%s)
taint fault-1 "$dev1"
# Evicted = the taint manager asked for the pod's deletion (deletionTimestamp
# set). Gone = the pod object no longer exists: judged by H5 (ADR-0038).
evict_s=-1 gone_s=-1
while [ $((SECONDS - t_taint)) -lt 180 ]; do
  del=$(k get pod -n "$NS" "$pod1" -o jsonpath='{.metadata.deletionTimestamp}' 2>/dev/null) || { gone_s=$((SECONDS - t_taint)); [ "$evict_s" -ge 0 ] || evict_s=$gone_s; break; }
  if [ -n "$del" ] && [ "$evict_s" -lt 0 ]; then evict_s=$((SECONDS - t_taint)); fi
  sleep 2
done
evicted_event=$(k get events -n "$NS" -o jsonpath='{.items[*].reason}' | tr ' ' '\n' | grep -c DeviceTaintManagerEviction || true)
h2_ready=$(wait_ready 300)
recover_s=-1
[ "$h2_ready" -ge 0 ] && recover_s=$((SECONDS - t_taint))
pod2=$(pod_name)
dev2=$(device_of "$pod2")
echo "eviction started after ${evict_s} s, pod gone after ${gone_s} s (events DeviceTaintManagerEviction=$evicted_event); replacement $pod2 on $dev2; Ready+200 ${recover_s} s after the taint"
h2=false
if [ "$evict_s" -ge 0 ] && [ "$evict_s" -le 60 ] && [ -n "$dev2" ] && [ "$dev2" != "$dev1" ] && [ "$recover_s" -ge 0 ] && [ "$recover_s" -le 300 ]; then h2=true; fi
shortened=$(k logs -n "${OPERATOR_NS:-vllm-system}" -l app.kubernetes.io/name=vllm-coldstart-operator --tail=-1 2>/dev/null | grep -c "pod $NS/$pod1 evicted from a faulty device: deletion shortened" || true)
echo "H5: pod gone ${gone_s} s after the taint; operator log lines for the shortened deletion: $shortened"
h5=false
if [ "$gone_s" -ge 0 ] && [ "$gone_s" -le 30 ] && [ "$shortened" -ge 1 ]; then h5=true; fi

echo "== H3: the second device fails too"
t3=$SECONDS
taint fault-2 "${dev2:-$DRIVER/none/none}"
evict3_s=-1
while [ $((SECONDS - t3)) -lt 120 ]; do
  if ! k get pod -n "$NS" "$pod2" > /dev/null 2>&1; then evict3_s=$((SECONDS - t3)); break; fi
  sleep 2
done
t_evict3=$SECONDS
says_s=-1 msg="" rc=""
while [ $((SECONDS - t_evict3)) -lt 120 ]; do
  msg=$(message) rc=$(ready_cond)
  echo "  $((SECONDS - t_evict3)) s Ready=${rc:-none} message=${msg:0:160}"
  if [ "$rc" = False ] && [[ $msg == *"pods unschedulable:"* ]]; then says_s=$((SECONDS - t_evict3)); break; fi
  sleep 5
done
echo "evicted after ${evict3_s} s; service message: $msg"
h3=false
if [ "$evict3_s" -ge 0 ] && [ "$says_s" -ge 0 ] && [ "$says_s" -le 60 ]; then h3=true; fi

echo "== H4: repair (delete both taint rules)"
t4=$SECONDS
k delete devicetaintrule fault-1 fault-2
h4_ready=$(wait_ready 300)
repair_s=-1
[ "$h4_ready" -ge 0 ] && repair_s=$((SECONDS - t4))
h4=false
[ "$repair_s" -ge 0 ] && [ "$repair_s" -le 300 ] && h4=true

k logs -n "$NS" client > dra-probe.jsonl || true
python3 - "$VLLM_VERSION" "$h1" "$h1_ready" "$dev1" "$gpu_env" "$h2" "$evict_s" "$gone_s" "$evicted_event" "$dev2" "$recover_s" \
  "$h3" "$evict3_s" "$says_s" "$msg" "$h4" "$repair_s" "$t_taint_epoch" "$h5" "$shortened" <<'PY'
import json, sys
(v, h1, h1_ready, dev1, gpu_env, h2, evict_s, gone_s, ev, dev2, recover_s,
 h3, evict3_s, says_s, msg, h4, repair_s, t_taint, h5, shortened) = sys.argv[1:]
probe = [json.loads(l) for l in open("dra-probe.jsonl") if l.startswith("{")]
before = [p for p in probe if p["t"] < float(t_taint)]
after = [p for p in probe if p["t"] >= float(t_taint)]
ok_before = [p for p in before if p["code"] == 200]
first_ok = next((p["t"] for p in ok_before), None)
steady = [p for p in before if first_ok is not None and p["t"] >= first_ok]
fails_after = [p for p in after if p["code"] != 200]
r = {"vllm": v, "h1": h1 == "true", "h1_ready_s": int(h1_ready), "device_1": dev1, "gpu_env_vars": int(gpu_env),
     "h2": h2 == "true", "evict_s": int(evict_s), "gone_s": int(gone_s), "eviction_events": int(ev), "device_2": dev2, "recover_s": int(recover_s),
     "h3": h3 == "true", "evict_3_s": int(evict3_s), "says_s": int(says_s), "message": msg[:400],
     "h4": h4 == "true", "repair_s": int(repair_s),
     "h5": h5 == "true", "shortened_log_lines": int(shortened),
     "probe": {"requests": len(probe), "steady_before_fault": len(steady),
               "failed_steady_before_fault": sum(p["code"] != 200 for p in steady),
               "after_fault": len(after), "failed_after_fault": len(fails_after)}}
print(json.dumps(r))
open("dra-result.json", "w").write(json.dumps(r) + "\n")
for h, text in [("h1", "device from the pod's DRA claim, env from the driver, no device-plugin limit, 200"),
                ("h2", "NoExecute taint starts the eviction within 60 s, replacement on the other device, Ready+200 within 300 s"),
                ("h3", "no healthy device: Ready=False with the scheduler's reason on the service within 60 s"),
                ("h4", "taints removed: Ready+200 within 300 s"),
                ("h5", "evicted pod gone within 30 s of the taint, no 110 s drain (ADR-0038)")]:
    print(f"{h.upper()} {text}: {'holds' if r[h] else 'refuted'}")
sys.exit(0 if all(r[h] for h in ("h1", "h2", "h3", "h4", "h5")) else 1)
PY
