#!/usr/bin/env bash
# vLLM row of the compatibility matrix (ADR-0032, hack/distribution/README.md
# H4), on the current kube context with the operator installed from the
# chart: serve MODEL at MODEL_REVISION on the vLLM CPU image IMAGE (loaded
# into the node), offline from the node's /hf-cache, with a warmup request;
# time to Ready (limit 900 s, one line per 15 s), then the first request
# after Ready and a second one. Prints one JSON line and exits non-zero if
# the service is not Ready or the first request is not a 200 within 8 s.
set -euo pipefail
: "${IMAGE:?}" "${MODEL:?}" "${MODEL_REVISION:?}" "${VLLM_VERSION:?}"
k() { kubectl --request-timeout=30s "$@"; }
k apply -f - <<YAML
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: compat
  namespace: default
spec:
  model: ${MODEL}
  replicas: 1
  warmupStrategy: Eager
  image: ${IMAGE}
  gpu: 0
  cpu: "1"
  memory: 6Gi
  healthPath: /health
  modelCacheHostPath: /hf-cache
  extraArgs: ["--revision", "${MODEL_REVISION}", "--tokenizer-revision", "${MODEL_REVISION}", "--max-model-len", "2048", "--dtype", "bfloat16"]
  env:
    - name: VLLM_CPU_KVCACHE_SPACE
      value: "1"
    - name: HF_HUB_OFFLINE
      value: "1"
  # warmupRequests replaces the default probe request (ADR-0031), so the
  # short shape of the request measured below is listed too (amendment 2).
  warmupRequests:
    - promptTokens: 256
      maxTokens: 32
    - promptTokens: 2
      maxTokens: 32
YAML
t0=$SECONDS phase=""
while [ $((SECONDS - t0)) -lt 900 ]; do
  phase=$(k get vllmservice compat -o jsonpath='{.status.phase}' 2>/dev/null || true)
  restarts=$(k get pods -l app=compat -o jsonpath='{.items[*].status.containerStatuses[*].restartCount}' 2>/dev/null || true)
  echo "$((SECONDS - t0)) s phase=${phase:-none} restarts=${restarts:-none}"
  [ "$phase" = Ready ] && break
  sleep 15
done
ready_s=$((SECONDS - t0))
cpu=$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -1)
isa=$(grep -o -w -E 'amx_bf16|avx512f' /proc/cpuinfo | sort -u | paste -sd, - || true)
first='{"code": 0, "s": null}' again="$first"
if [ "$phase" = Ready ]; then
  k port-forward svc/compat 8001:8000 > /dev/null 2>&1 &
  pf=$!
  for i in $(seq 1 30); do curl -sf http://127.0.0.1:8001/health > /dev/null && break; sleep 1; done
  m=$(python3 hack/first-request/measure.py http://127.0.0.1:8001 "$MODEL" "client:32:Kubernetes is" "again:32:Kubernetes is")
  first=$(sed -n 1p <<<"$m") again=$(sed -n 2p <<<"$m")
  kill "$pf" 2>/dev/null || true
fi
restarts=$(k get pods -l app=compat -o jsonpath='{.items[*].status.containerStatuses[*].restartCount}' 2>/dev/null || true)
python3 - "$VLLM_VERSION" "$phase" "$ready_s" "$first" "$again" "$cpu" "${isa:-avx2 only}" "${restarts:-}" <<'PY'
import json, sys
v, phase, ready_s, first, again, cpu, isa, restarts = sys.argv[1:]
f, a = json.loads(first), json.loads(again)
ok = phase == "Ready" and f.get("code") == 200 and f.get("s") is not None and f["s"] < 8
ratio = round(f["s"] / a["s"], 2) if f.get("s") and a.get("s") else None
r = {"vllm": v, "ok": ok, "phase": phase, "ready_s": int(ready_s), "first_code": f.get("code"), "first_s": f.get("s"),
     "second_s": a.get("s"), "first_over_second": ratio, "restarts": restarts, "cpu": cpu, "isa": isa}
print(json.dumps(r))
open("vllm-result.json", "w").write(json.dumps(r) + "\n")
sys.exit(0 if ok else 1)
PY
