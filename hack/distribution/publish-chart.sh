#!/usr/bin/env bash
# Package, push, sign and verify the chart (ADR-0032 D1-D2), the same code on
# a release tag and in the pull request dry run:
#   MODE=release  REGISTRY=ghcr.io/michelecampi: the published chart; the
#                 signature goes to Rekor; negative control on a local copy.
#   MODE=dry-run  REGISTRY=localhost:5001 (plain HTTP): same steps, no Rekor
#                 upload (--tlog-upload=false), so a pull request publishes
#                 nothing; negative controls on the same registry.
# Env: IMAGE_DIGEST (sha256:... of the operator image the chart must run),
# IDENTITY_REGEXP (the signer the verification requires), LOCAL_REGISTRY
# (plain HTTP registry for the negative controls). Writes chart_ref and
# chart_digest to $GITHUB_OUTPUT.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${MODE:?}" "${REGISTRY:?}" "${IMAGE_DIGEST:?}" "${IDENTITY_REGEXP:?}" "${LOCAL_REGISTRY:?}"
ISSUER=https://token.actions.githubusercontent.com
pass() { echo "PASS $*"; }
fail() { echo "::error::$*"; exit 1; }
[[ $IMAGE_DIGEST =~ ^sha256:[0-9a-f]{64}$ ]] || fail "IMAGE_DIGEST '$IMAGE_DIGEST' is not a sha256 digest"

v=$(sed -n 's/^version: //p' chart/Chart.yaml)
work=$(mktemp -d)
cp -r chart "$work/chart"
# Pin the image by the digest built in this run, in the values and in the
# Artifact Hub image list.
n=$(grep -c '^  digest: ""$' "$work/chart/values.yaml")
[ "$n" = 1 ] || fail "values.yaml has $n empty image.digest lines, want 1"
sed -i "s|^  digest: \"\"$|  digest: \"$IMAGE_DIGEST\"|" "$work/chart/values.yaml"
img="ghcr.io/michelecampi/vllm-coldstart-operator:$v"
grep -q "image: $img$" "$work/chart/Chart.yaml" || fail "Chart.yaml artifacthub.io/images does not list $img"
sed -i "s|image: $img$|image: $img@$IMAGE_DIGEST|" "$work/chart/Chart.yaml"
helm lint --strict "$work/chart" > /dev/null
got=$(helm template t "$work/chart" --set example.enabled=false --show-only templates/deployment.yaml | sed -n 's/^ *image: "\(.*\)"$/\1/p')
[ "$got" = "ghcr.io/michelecampi/vllm-coldstart-operator:$v@$IMAGE_DIGEST" ] || fail "packaged chart renders image '$got'"
pass "chart $v renders the operator image by digest $IMAGE_DIGEST"
helm package "$work/chart" -d "$work/dist" > /dev/null
tgz="$work/dist/vllm-coldstart-operator-$v.tgz"

plain=() cosign_reg=() tlog=()
if [ "$MODE" = dry-run ]; then
  plain=(--plain-http); cosign_reg=(--allow-http-registry --allow-insecure-registry)
  tlog=(--tlog-upload=false); vtlog=(--insecure-ignore-tlog=true)
else
  vtlog=()
fi
out=$(helm push "$tgz" "oci://$REGISTRY/charts" "${plain[@]}" 2>&1); echo "$out"
digest=$(sed -n 's/^Digest: //p' <<<"$out")
[[ $digest =~ ^sha256:[0-9a-f]{64}$ ]] || fail "no digest in the helm push output"
ref="$REGISTRY/charts/vllm-coldstart-operator"
pass "pushed $ref:$v@$digest"

# Keyless signature, legacy .sig tag (ADR-0032 D2: Artifact Hub, Kyverno and
# Flux read it).
cosign sign --yes --new-bundle-format=false --use-signing-config=false \
  "${tlog[@]}" "${cosign_reg[@]}" "$ref@$digest"
verify() {
  cosign verify --certificate-identity-regexp "$1" --certificate-oidc-issuer "$ISSUER" \
    "${vtlog[@]}" "${cosign_reg[@]}" "${@:2}" > /dev/null 2>&1
}
verify "$IDENTITY_REGEXP" "$ref@$digest" || fail "cosign verify fails on the chart just signed"
pass "cosign verify: $ref@$digest signed by $IDENTITY_REGEXP"

# Negative controls (H5): the check must be able to fail.
! verify '^https://github\.com/someone-else/' "$ref@$digest" || fail "verify passes with another signer's identity"
pass "negative: another identity is refused"
helm push "$tgz" "oci://$LOCAL_REGISTRY/copy" --plain-http > /dev/null 2>&1
! cosign verify --certificate-identity-regexp "$IDENTITY_REGEXP" --certificate-oidc-issuer "$ISSUER" \
    --insecure-ignore-tlog=true --allow-http-registry --allow-insecure-registry \
    "$LOCAL_REGISTRY/copy/vllm-coldstart-operator@$digest" > /dev/null 2>&1 \
  || fail "verify passes on an unsigned copy of the same chart"
pass "negative: the same chart re-pushed by hand to another registry is refused"

echo "chart_ref=$ref" >> "${GITHUB_OUTPUT:-/dev/null}"
echo "chart_digest=$digest" >> "${GITHUB_OUTPUT:-/dev/null}"
