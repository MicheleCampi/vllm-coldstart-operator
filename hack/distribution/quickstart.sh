#!/usr/bin/env bash
# Run the bash block of docs/QUICKSTART.md between <!-- quickstart:begin -->
# and <!-- quickstart:end --> as written, time it, and print one JSON line
# (ADR-0032, hack/distribution/README.md).
#
#   MODE=published  the block unchanged: the chart from ghcr.io, the example
#                   from raw.githubusercontent.com at the release tag.
#   MODE=built      a pull request: the chart reference becomes the local
#                   registry CHART_REGISTRY (plain HTTP), the example URL the
#                   checkout, and one line is added after `kind create
#                   cluster`: `kind load docker-image $OPERATOR_IMAGE`, the
#                   image this job built under the tag the chart renders.
#                   Nothing else changes.
#
# The timings come from the shell's own trace (PS4 with a timestamp before
# each command): t_helm = helm install done (operator Ready, --wait),
# t_ready = the VllmService Ready, t_end = the completion answered.
set -euo pipefail
cd "$(dirname "$0")/../.."
MODE=${MODE:-published}
out=${OUT:-quickstart}
mkdir -p "$out"

block=$(awk '/<!-- quickstart:begin -->/{f=1;next} /<!-- quickstart:end -->/{f=0} f' docs/QUICKSTART.md | sed '/^```/d')
[ -n "$block" ] || { echo "no quickstart block in docs/QUICKSTART.md" >&2; exit 1; }

if [ "$MODE" = built ]; then
  : "${CHART_REGISTRY:?}" "${OPERATOR_IMAGE:?}"
  tag=$(sed -n 's/.*--version \([0-9][^ ]*\).*/\1/p' <<<"$block" | head -1)
  block=$(sed \
    -e "s#oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator#oci://$CHART_REGISTRY/charts/vllm-coldstart-operator --plain-http#" \
    -e "s#https://raw.githubusercontent.com/MicheleCampi/vllm-coldstart-operator/v$tag/#./#" \
    -e "/^kind create cluster/a kind load docker-image $OPERATOR_IMAGE --name vcso-quickstart" <<<"$block")
fi
printf '%s\n' "$block" > "$out/block.sh"
echo "== block run in mode $MODE"; cat "$out/block.sh"

start=$(date +%s.%N)
# Each command of the block is traced with the time it starts.
set +e
PS4='+ @$(date +%s.%N) ' bash -x -e "$out/block.sh" > "$out/stdout.txt" 2> "$out/trace.txt"
rc=$?
set -e
end=$(date +%s.%N)
cat "$out/stdout.txt"; echo
grep '^+ @' "$out/trace.txt" | cut -c1-200

python3 - "$out" "$start" "$end" "$rc" "$MODE" <<'PY'
import json, re, subprocess, sys
out, start, end, rc, mode = sys.argv[1], float(sys.argv[2]), float(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
starts = []
for line in open(f"{out}/trace.txt"):
    m = re.match(r"^\+ @([0-9.]+) (.*)", line)
    if m:
        starts.append((float(m.group(1)), m.group(2)))
def first(prefix):
    return next((t for t, c in starts if c.startswith(prefix)), None)
t_kind_done = first("kind load") or first("helm install")
t_helm = first("kubectl apply")
t_ready = first("kubectl port-forward")
cpu = open("/proc/cpuinfo").read()
model = re.search(r"model name\s*:\s*(.*)", cpu).group(1)
isa = sorted(set(re.findall(r"\b(amx_bf16|avx512f)\b", cpu))) or ["avx2 only"]
body = open(f"{out}/stdout.txt").read()
ok = rc == 0 and '"text"' in body
r = lambda t: None if t is None else round(t - start, 1)
res = {
    "mode": mode, "ok": ok, "rc": rc,
    "cluster_s": r(t_kind_done),
    "control_plane_s": r(t_helm),          # H1: kind create .. operator Ready
    "ready_s": r(t_ready),                 # .. VllmService Ready
    "total_s": round(end - start, 1),      # H2: .. first completion 200
    "cpu": model, "isa": ",".join(isa),
}
print(json.dumps(res))
open(f"{out}/result.json", "w").write(json.dumps(res) + "\n")
PY
exit "$rc"
