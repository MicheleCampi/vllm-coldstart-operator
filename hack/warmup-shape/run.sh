#!/usr/bin/env bash
# One job of the warmup shape experiment (README): for each letter of ORDER
# (A = no warmupRequests, B = the traffic shape) serve the model through the
# operator, wait for the pod to be Ready, send REQUESTS requests of the
# shape, record, and remove the pod. One JSON line per rep in OUT.
# Env: ORDER, MODEL, MODEL_REVISION, IMAGE, OUT. One line per wait step.
set -euo pipefail
cd "$(dirname "$0")"
REQUESTS=${REQUESTS:-6} WORDS=${WORDS:-1024} GEN=${GEN:-128}
k="kubectl --request-timeout=30s"
rep=0
for arm in $(echo "$ORDER" | grep -o .); do
  rep=$((rep + 1))
  warm=""
  [ "$arm" = B ] && warm="warmupRequests: [{promptTokens: $WORDS, maxTokens: $GEN, stream: true}]"
  $k apply -f - <<YAML
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata: {name: ws, namespace: default}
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
    - {name: VLLM_CPU_KVCACHE_SPACE, value: "1"}
    - {name: HF_HUB_OFFLINE, value: "1"}
  ${warm}
YAML
  created=$($k get vllmservice ws -o jsonpath='{.metadata.creationTimestamp}')
  ready=""
  for i in $(seq 1 180); do
    pod=$($k get pods -l app=ws -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
    ready=$($k get pods -l app=ws -o jsonpath='{.items[0].status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true)
    echo "rep $rep arm $arm: ${i}0 s, pod ${pod:-none} ready=${ready:-?}"
    [ "$ready" = True ] && break
    sleep 10
  done
  [ "$ready" = True ] || { echo "rep $rep arm $arm: not Ready in 30 min"; $k describe pods -l app=ws | tail -30; exit 1; }
  ready_at=$($k get pod "$pod" -o jsonpath='{.status.conditions[?(@.type=="Ready")].lastTransitionTime}')
  ready_s=$(( $(date -d "$ready_at" +%s) - $(date -d "$created" +%s) ))
  $k port-forward svc/ws 8001:8000 > /tmp/pf.log 2>&1 &
  pf=$!
  for i in $(seq 1 30); do curl -sf http://127.0.0.1:8001/health > /dev/null && break; sleep 1; done
  reqs=$(python3 measure.py http://127.0.0.1:8001 "$MODEL" "$REQUESTS" "$WORDS" "$GEN" "$arm$rep" | tee /dev/stderr | python3 -c 'import sys,json; print(json.dumps([json.loads(l) for l in sys.stdin]))')
  kill $pf 2>/dev/null || true
  restarts=$($k get pod "$pod" -o jsonpath='{.status.containerStatuses[0].restartCount}')
  echo "{\"job\":\"$ORDER\",\"rep\":$rep,\"arm\":\"$arm\",\"ready_s\":$ready_s,\"restarts\":$restarts,\"requests\":$reqs}" >> "$OUT"
  echo "rep $rep arm $arm: ready in $ready_s s, restarts $restarts"
  $k logs "$pod" --tail=400 > "vllm-$rep-$arm.log" 2>&1 || true
  # The pre-stop sleep (110 s) only drains traffic; nothing is routed here.
  $k delete vllmservice ws --wait=false
  $k delete pod "$pod" --grace-period=0 --force > /dev/null 2>&1 || true
  for i in $(seq 1 30); do
    n=$($k get pods -l app=ws --no-headers 2>/dev/null | wc -l)
    echo "rep $rep arm $arm: cleanup ${i}, pods left $n"
    [ "$n" = 0 ] && ! $k get vllmservice ws > /dev/null 2>&1 && break
    sleep 5
  done
done
