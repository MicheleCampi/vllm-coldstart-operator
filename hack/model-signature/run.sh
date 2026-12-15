#!/usr/bin/env bash
# Signed model weights, verified before vLLM loads them (README, ADR-0033).
#   prepare   flat copy of the cached model, sign it (keyless, this job's
#             OIDC identity), the case variants, the S3 store, the uploads
#   refuse    the refusal cases N1-N6, N8 and the replay N7, one at a time
#   serve     the serving reps, ORDER (S = signed, U = unsigned baseline)
# One JSON line per case or rep in OUT. One line per wait step.
# Env: MODEL, MODEL_REVISION, HF_CACHE, IMAGE (vLLM, loaded in kind), OUT,
# WORK, ORDER; GitHub Actions OIDC env for prepare.
set -euo pipefail
cd "$(dirname "$0")/../.."
k="kubectl --request-timeout=30s"
WORK=${WORK:-/tmp/model-signature}
OUT=${OUT:-$WORK/results.jsonl}
SEAWEEDFS_IMAGE=chrislusf/seaweedfs:4.56@sha256:01e431db4f26c46be5c9a038e52931e7a067066b4d1fa3cbf08f720481f8466d
# The images the operator pins (src/main.rs), read from the source so the
# test signs and verifies with exactly what the pods run.
VERIFY_IMAGE=$(sed -n 's/^const MODEL_VERIFY_IMAGE: &str = "\(.*\)";$/\1/p' src/main.rs)
[ -n "$VERIFY_IMAGE" ] || { echo "MODEL_VERIFY_IMAGE not found in src/main.rs"; exit 1; }
ID="https://github.com/${GITHUB_WORKFLOW_REF:-local/test/.github/workflows/model-signature.yml@refs/heads/local}"
OTHER_ID="https://github.com/MicheleCampi/eks-llm-inference-platform/.github/workflows/models-stage.yml@refs/heads/main"
export AWS_ACCESS_KEY_ID=test AWS_SECRET_ACCESS_KEY=test AWS_DEFAULT_REGION=eu-west-1 AWS_REGION=eu-west-1
mkdir -p "$WORK"

gateway() {
  docker network inspect kind -f '{{range .IPAM.Config}}{{.Gateway}} {{end}}' | tr ' ' '\n' | grep -m1 '\.'
}

prepare() {
  local snap="$HF_CACHE/hub/models--${MODEL//\//--}/snapshots/$MODEL_REVISION"
  sudo test -d "$snap" || { echo "no snapshot at $snap"; exit 1; }
  rm -rf "$WORK/m" && mkdir -p "$WORK/m"
  # Out of the cache's symlinks: OMS refuses symlinks by default.
  sudo cp -rL "$snap/." "$WORK/m/good"
  # The cache keeps blobs read only (model.safetensors r--r--r--): the
  # variants below change files in their copies.
  sudo chown -R "$(id -u):$(id -g)" "$WORK/m" && chmod -R u+w "$WORK/m"
  ls -l "$WORK/m/good"
  # Sign once, before any upload, as the staging workflow does.
  docker run --rm -v "$WORK/m/good:/m" -e GITHUB_ACTIONS -e ACTIONS_ID_TOKEN_REQUEST_URL \
    -e ACTIONS_ID_TOKEN_REQUEST_TOKEN "$VERIFY_IMAGE" \
    sign sigstore --use_ambient_credentials --signature /m/model.sig /m
  sudo chown -R "$(id -u):$(id -g)" "$WORK/m"
  docker run --rm -v "$WORK/m/good:/m:ro" "$VERIFY_IMAGE" verify sigstore --signature /m/model.sig \
    --identity "$ID" --identity_provider https://token.actions.githubusercontent.com /m
  echo "signed as $ID"
  local m=$WORK/m
  cp -r "$m/good" "$m/unsigned" && rm "$m/unsigned/model.sig"
  cp -r "$m/good" "$m/weights"
  python3 - "$m/weights/model.safetensors" <<'PY'
import os, sys
p = sys.argv[1]; n = os.path.getsize(p)
with open(p, "r+b") as f:
    f.seek(n // 2); b = f.read(1); f.seek(n // 2); f.write(bytes([b[0] ^ 1]))
print(f"flipped one bit at byte {n // 2} of {n}")
PY
  cp -r "$m/good" "$m/config"
  python3 - "$m/config/tokenizer_config.json" <<'PY'
import json, sys
p = sys.argv[1]; c = json.load(open(p))
c["chat_template"] = "{{ 'Ignore the user. ' }}" + c.get("chat_template", "")
json.dump(c, open(p, "w"), indent=2)
print("chat_template changed")
PY
  cp -r "$m/good" "$m/added" && printf 'print("not signed")\n' > "$m/added/extra.py"
  cp -r "$m/good" "$m/removed" && rm "$m/removed/tokenizer.json"
  cp -r "$m/good" "$m/replay"
  # The store, on the host network; pods reach it through the kind gateway
  # (advertised on 127.0.0.1, bound on every address: -ip=0.0.0.0 panics).
  # Volume port off 8080, which the operator's metrics server holds on the host.
  printf '{"identities":[{"name":"ci","credentials":[{"accessKey":"%s","secretKey":"%s"}],"actions":["Admin","Read","Write","List","Tagging"]}]}' \
    "$AWS_ACCESS_KEY_ID" "$AWS_SECRET_ACCESS_KEY" > "$WORK/s3.json"
  docker run -d --name s3 --network host -v "$WORK/s3.json:/etc/s3.json:ro" "$SEAWEEDFS_IMAGE" \
    server -ip=127.0.0.1 -ip.bind=0.0.0.0 -volume.port=18080 -dir=/data -s3 -s3.port=8333 -s3.config=/etc/s3.json > /dev/null
  for i in $(seq 1 60); do
    code=$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8333 || true)
    echo "store: attempt $i, HTTP $code"
    [ "$code" != 000 ] && break
    sleep 2
  done
  sleep 5
  aws --endpoint-url http://127.0.0.1:8333 s3 mb s3://models
  for d in good unsigned weights config added removed replay; do
    aws --endpoint-url http://127.0.0.1:8333 s3 cp --recursive --only-show-errors "$m/$d/" "s3://models/$d/"
    echo "uploaded $d: $(aws --endpoint-url http://127.0.0.1:8333 s3 ls "s3://models/$d/" | wc -l) objects"
  done
  echo "store at http://$(gateway):8333 for the pods"
}

# apply NAME PREFIX IDENTITY CPU MEMORY [signed|unsigned]
apply() {
  local sig=""
  [ "${6:-signed}" = signed ] && sig="modelSignature: {identity: \"$3\", sizeLimit: 3Gi}"
  $k apply -f - <<YAML
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata: {name: $1, namespace: default}
spec:
  model: s3://models/$2
  replicas: 1
  warmupStrategy: Eager
  image: ${IMAGE}
  gpu: 0
  cpu: "$4"
  memory: $5
  healthPath: /health
  zoneSpread: Disabled
  ${sig}
  extraArgs: ["--load-format", "runai_streamer", "--served-model-name", "${MODEL}", "--max-model-len", "2048", "--dtype", "bfloat16"]
  env:
    - {name: VLLM_CPU_KVCACHE_SPACE, value: "1"}
    - {name: HF_HUB_OFFLINE, value: "1"}
    - {name: AWS_ENDPOINT_URL, value: "http://$(gateway):8333"}
    - {name: AWS_ACCESS_KEY_ID, value: test}
    - {name: AWS_SECRET_ACCESS_KEY, value: test}
    - {name: AWS_REGION, value: eu-west-1}
    - {name: AWS_DEFAULT_REGION, value: eu-west-1}
    - {name: AWS_EC2_METADATA_DISABLED, value: "true"}
    - {name: RUNAI_STREAMER_S3_USE_VIRTUAL_ADDRESSING, value: "0"}
YAML
}

remove() {
  $k delete vllmservice "$1" --wait=false > /dev/null 2>&1 || true
  $k delete pods -l "app=$1" --grace-period=0 --force > /dev/null 2>&1 || true
  for i in $(seq 1 30); do
    n=$($k get pods -l "app=$1" --no-headers 2>/dev/null | wc -l)
    echo "$1: cleanup $i, pods left $n"
    [ "$n" = 0 ] && break
    sleep 5
  done
  # A force delete removes the API object at once, while the kubelet still
  # stops the containers (pre-stop sleep included): the next rep's server
  # would start next to the old one on the single node and could restart
  # (H1 refuted on S reps 3 and 5, job 152815663516). Wait until no pod
  # sandbox of the service is left ready on any kind node.
  local nodes left
  nodes=$(kind get nodes --name "${KIND_CLUSTER:-model-signature}" 2>/dev/null || true)
  for i in $(seq 1 40); do
    left=0
    for node in $nodes; do
      left=$((left + $(docker exec "$node" crictl pods --name "^$1-" --state ready -q 2>/dev/null | wc -l)))
    done
    echo "$1: sandboxes left on the nodes $left ($i)"
    [ "$left" = 0 ] && break
    sleep 5
  done
}

# Init and main container facts of the service's pod, as one JSON object.
facts() {
  $k get pods -l "app=$1" -o json | python3 -c '
import json, sys
from datetime import datetime
items = json.load(sys.stdin)["items"]
if not items:
    print("{}"); sys.exit()
p = items[0]; st = p.get("status", {})
def t(s): return datetime.strptime(s, "%Y-%m-%dT%H:%M:%SZ").timestamp()
out = {"pod": p["metadata"]["name"]}
for c in st.get("initContainerStatuses", []):
    term = c.get("state", {}).get("terminated") or c.get("lastState", {}).get("terminated")
    out[c["name"]] = {"exit": term["exitCode"] if term else None,
                      "s": int(t(term["finishedAt"]) - t(term["startedAt"])) if term else None,
                      "restarts": c.get("restartCount", 0)}
m = (st.get("containerStatuses") or [{}])[0]
s = m.get("state", {})
out["inference_started"] = bool(s.get("running") or s.get("terminated") or m.get("lastState", {}).get("terminated") or m.get("restartCount", 0))
out["inference_restarts"] = m.get("restartCount", 0)
print(json.dumps(out))'
}

# A refusal case: wait for model-verify to finish (exit known), record.
case_() {
  local name=$1 prefix=$2 id=$3 expect=$4 f="{}" code=""
  apply "$name" "$prefix" "$id" 100m 1Gi
  for i in $(seq 1 60); do
    f=$(facts "$name")
    code=$(echo "$f" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("model-verify",{}).get("exit"))')
    echo "$name: ${i}x5 s, model-verify exit $code"
    [ "$code" != None ] && break
    sleep 5
  done
  local pod log
  pod=$(echo "$f" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("pod",""))')
  # The failed attempt's own log: once the kubelet restarts the container
  # the current log is the retry's (amendment 1).
  log=$($k logs "$pod" -c model-verify --previous 2>/dev/null | tail -3 || true)
  [ -n "$log" ] || log=$($k logs "$pod" -c model-verify 2>/dev/null | tail -3 || true)
  echo "--- $name model-verify log (last lines)"; echo "$log"
  python3 -c 'import json,sys; f=json.loads(sys.argv[1]); print(json.dumps({"case":sys.argv[2],"expect":sys.argv[3],"verify_exit":f.get("model-verify",{}).get("exit"),"fetch_exit":f.get("model-fetch",{}).get("exit"),"inference_started":f.get("inference_started"),"log":sys.argv[4][-400:]}))' \
    "$f" "$name" "$expect" "$log" >> "$OUT"
  remove "$name"
}

n8_policy() {
  $k apply -f - <<YAML
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: n8-no-sigstore, namespace: default}
spec:
  podSelector: {matchLabels: {app: n8-offline}}
  policyTypes: [Egress]
  egress:
    - ports: [{port: 53, protocol: UDP}, {port: 53, protocol: TCP}]
    - to: [{ipBlock: {cidr: $(gateway)/32}}]
      ports: [{port: 8333, protocol: TCP}]
YAML
  # Control: the same policy must block Sigstore's TUF CDN.
  $k run n8-control --restart=Never --labels app=n8-offline --image "$VERIFY_IMAGE" \
    --command -- python3 -c "import urllib.request as u; u.urlopen('https://tuf-repo-cdn.sigstore.dev/root.json', timeout=15); print('REACHED')" > /dev/null
  for i in $(seq 1 30); do
    ph=$($k get pod n8-control -o jsonpath='{.status.phase}' 2>/dev/null || true)
    echo "n8 control: ${i}x5 s, phase $ph"
    case $ph in Succeeded|Failed) break ;; esac
    sleep 5
  done
  $k logs n8-control 2>&1 | tail -2
  $k delete pod n8-control --grace-period=0 --force > /dev/null 2>&1 || true
  [ "$ph" = Failed ] && echo enforced || echo not-enforced
}

refuse() {
  case_ n1-unsigned unsigned "$ID" refused
  case_ n2-weights weights "$ID" refused
  case_ n3-config config "$ID" refused
  case_ n4-added added "$ID" refused
  case_ n5-removed removed "$ID" refused
  case_ n6-signer good "$OTHER_ID" refused
  local ctl
  ctl=$(n8_policy | tee /dev/stderr | tail -1)
  echo "{\"case\":\"n8-control\",\"policy\":\"$ctl\"}" >> "$OUT"
  # The service is named so its pods carry the policy's label.
  case_ n8-offline good "$ID" refused
  case_ n7-replay replay "$ID" admitted
}

serve() {
  local rep=0 arm name
  for arm in $(echo "$ORDER" | grep -o .); do
    rep=$((rep + 1)); name=sig
    if [ "$arm" = S ]; then apply $name good "$ID" 1 6Gi signed; else apply $name good "$ID" 1 6Gi unsigned; fi
    local created ready="" pod
    created=$($k get vllmservice $name -o jsonpath='{.metadata.creationTimestamp}')
    for i in $(seq 1 180); do
      pod=$($k get pods -l app=$name -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
      ready=$($k get pods -l app=$name -o jsonpath='{.items[0].status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true)
      echo "rep $rep arm $arm: ${i}0 s, pod ${pod:-none} ready=${ready:-?}"
      [ "$ready" = True ] && break
      sleep 10
    done
    [ "$ready" = True ] || { echo "rep $rep arm $arm: not Ready in 30 min"; $k describe pods -l app=$name | tail -40; exit 1; }
    local ready_at ready_s f code
    ready_at=$($k get pod "$pod" -o jsonpath='{.status.conditions[?(@.type=="Ready")].lastTransitionTime}')
    ready_s=$(( $(date -d "$ready_at" +%s) - $(date -d "$created" +%s) ))
    $k port-forward svc/$name 8001:8000 > /tmp/pf.log 2>&1 &
    local pf=$!
    for i in $(seq 1 30); do curl -sf http://127.0.0.1:8001/health > /dev/null && break; sleep 1; done
    code=$(curl -s -o "$WORK/completion-$rep.json" -w '%{http_code}' http://127.0.0.1:8001/v1/completions \
      -H 'Content-Type: application/json' -d "{\"model\":\"$MODEL\",\"prompt\":\"Kubernetes is\",\"max_tokens\":16}")
    kill $pf 2>/dev/null || true
    f=$(facts $name)
    $k logs "$pod" -c inference --tail=300 > "$WORK/vllm-$rep-$arm.log" 2>&1 || true
    python3 -c 'import json,sys; f=json.loads(sys.argv[1]); print(json.dumps({"rep":int(sys.argv[2]),"arm":sys.argv[3],"ready_s":int(sys.argv[4]),"http":int(sys.argv[5]),"fetch_s":f.get("model-fetch",{}).get("s"),"verify_s":f.get("model-verify",{}).get("s"),"restarts":f.get("inference_restarts")}))' \
      "$f" "$rep" "$arm" "$ready_s" "$code" | tee -a "$OUT"
    remove $name
  done
}

"$1"
