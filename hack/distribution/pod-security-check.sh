#!/usr/bin/env bash
# ADR-0036 on kind: the operator and a served model in namespaces that
# enforce the Pod Security Standard `restricted`. On the current kube
# context, with the operator installed from the chart into a namespace that
# already enforces it (the job does that):
#   H1  without runAsUser the API server refuses the pod (the ReplicaSet
#       reports "violates PodSecurity"), no pod exists, and the VllmService
#       reads Stalled=True, Ready=False RolloutStuck with the refusal in its
#       message: the reason is visible on the service itself, not only in
#       the namespace's events
#   H2  with runAsUser the pod is admitted, runs as that user (id -u in the
#       container), reaches Ready with no restart, and the first request
#       after Ready is a 200
# The model is downloaded from the Hugging Face Hub at MODEL_REVISION: the
# node-local cache of the other jobs is a hostPath, which `restricted`
# refuses. Prints one JSON line, exits non-zero if H1 or H2 is refuted.
set -euo pipefail
: "${IMAGE:?}" "${MODEL:?}" "${MODEL_REVISION:?}" "${VLLM_VERSION:?}"
k() { kubectl --request-timeout=30s "$@"; }
NS=restricted
k create namespace "$NS"
k label namespace "$NS" pod-security.kubernetes.io/enforce=restricted pod-security.kubernetes.io/enforce-version=latest

svc() { # name extra-spec-lines
  k apply -f - <<YAML
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: $1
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
  progressDeadlineSeconds: 30
  extraArgs: ["--revision", "${MODEL_REVISION}", "--tokenizer-revision", "${MODEL_REVISION}", "--max-model-len", "2048", "--dtype", "bfloat16"]
  env:
    - name: VLLM_CPU_KVCACHE_SPACE
      value: "1"
$2
YAML
}
cond() { k get vllmservice "$1" -n "$NS" -o jsonpath="{.status.conditions[?(@.type==\"$2\")].$3}" 2>/dev/null || true; }

echo "== H1: no runAsUser, refused at admission"
svc rootful ""
h1=false refused="" t0=$SECONDS
while [ $((SECONDS - t0)) -lt 300 ]; do
  refused=$(k get events -n "$NS" --field-selector reason=FailedCreate -o jsonpath='{.items[*].message}' | grep -o 'violates PodSecurity "restricted:[^"]*"' | head -1 || true)
  stalled=$(cond rootful Stalled status) reason=$(cond rootful Ready reason)
  pods=$(k get pods -n "$NS" -l app=rootful -o name | wc -l)
  says=$(cond rootful Stalled message | grep -c 'violates PodSecurity' || true)
  echo "$((SECONDS - t0)) s refused=${refused:+yes} Stalled=${stalled:-none} Ready.reason=${reason:-none} pods=$pods message-names-refusal=$says"
  if [ -n "$refused" ] && [ "$stalled" = True ] && [ "$reason" = RolloutStuck ] && [ "$pods" = 0 ] && [ "$says" = 1 ]; then h1=true; break; fi
  sleep 10
done
h1_s=$((SECONDS - t0))
echo "refusal: $refused"
echo "VllmService message: $(k get vllmservice rootful -n "$NS" -o jsonpath='{.status.message}' | head -c 600)"
k delete vllmservice rootful -n "$NS" --wait=true

echo "== H2: runAsUser 1000, admitted and serving"
svc nonroot "  runAsUser: 1000"
t0=$SECONDS phase=""
while [ $((SECONDS - t0)) -lt 1200 ]; do
  phase=$(k get vllmservice nonroot -n "$NS" -o jsonpath='{.status.phase}' 2>/dev/null || true)
  restarts=$(k get pods -n "$NS" -l app=nonroot -o jsonpath='{.items[*].status.containerStatuses[*].restartCount}' 2>/dev/null || true)
  echo "$((SECONDS - t0)) s phase=${phase:-none} restarts=${restarts:-none}"
  [ "$phase" = Ready ] && break
  sleep 15
done
ready_s=$((SECONDS - t0))
pod=$(k get pods -n "$NS" -l app=nonroot -o name | head -1)
uid=$(k exec -n "$NS" "$pod" -c inference -- id -u 2>/dev/null || echo none)
first='{"code": 0, "s": null}'
if [ "$phase" = Ready ]; then
  k port-forward -n "$NS" svc/nonroot 8002:8000 > /dev/null 2>&1 &
  pf=$!
  for i in $(seq 1 30); do curl -sf http://127.0.0.1:8002/health > /dev/null && break; sleep 1; done
  first=$(python3 hack/first-request/measure.py http://127.0.0.1:8002 "$MODEL" "client:32:Kubernetes is" | sed -n 1p)
  kill "$pf" 2>/dev/null || true
fi
restarts=$(k get pods -n "$NS" -l app=nonroot -o jsonpath='{.items[*].status.containerStatuses[*].restartCount}' 2>/dev/null || true)
operator_ns_enforce=$(k get namespace vllm-system -o jsonpath='{.metadata.labels.pod-security\.kubernetes\.io/enforce}')
python3 - "$VLLM_VERSION" "$h1" "$h1_s" "$refused" "$phase" "$ready_s" "$uid" "$first" "${restarts:-}" "$operator_ns_enforce" <<'PY'
import json, sys
v, h1, h1_s, refused, phase, ready_s, uid, first, restarts, op_enforce = sys.argv[1:]
f = json.loads(first)
h2 = phase == "Ready" and uid == "1000" and f.get("code") == 200 and restarts in ("0", "")
r = {"vllm": v, "operator_namespace_enforce": op_enforce,
     "h1": h1 == "true", "h1_s": int(h1_s), "refusal": refused,
     "h2": h2, "phase": phase, "ready_s": int(ready_s), "uid": uid,
     "first_code": f.get("code"), "first_s": f.get("s"), "restarts": restarts}
print(json.dumps(r))
open("pod-security-result.json", "w").write(json.dumps(r) + "\n")
print(f"H1 refused at admission, visible as Stalled/RolloutStuck: {'holds' if r['h1'] else 'refuted'}")
print(f"H2 runAsUser admitted, uid 1000, Ready, first request 200: {'holds' if h2 else 'refuted'}")
sys.exit(0 if r["h1"] and h2 and op_enforce == "restricted" else 1)
PY
