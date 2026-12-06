#!/usr/bin/env bash
# Upgrade from the previous release (ADR-0032, hack/distribution/README.md
# H3): install the chart of PREV_TAG from git with its example VllmService,
# apply this commit's CRDs, `helm upgrade` to CHART_TGZ, and require that the
# new operator adopts the running service without rolling it: the child
# Deployment keeps its UID and generation, the pod keeps its UID, and the
# service is Ready. One line per check.
set -euo pipefail
NS=vllm-system
PREV_TAG=${PREV_TAG:?}
k() { kubectl --request-timeout=30s "$@"; }
pass() { echo "PASS $*"; }
fail() { echo "FAIL $*"; exit 1; }

prev=$(mktemp -d)
git archive "$PREV_TAG" chart | tar -x -C "$prev"
helm install vcso "$prev/chart" --namespace "$NS" --create-namespace --set example.enabled=true --wait --timeout 5m > /dev/null
k wait vllmservice/ci-placeholder -n "$NS" --for=jsonpath='{.status.phase}'=Ready --timeout=180s > /dev/null || fail "$PREV_TAG example not Ready"
img0=$(k get deploy -n "$NS" -l app.kubernetes.io/name=vllm-coldstart-operator -o jsonpath='{.items[0].spec.template.spec.containers[0].image}')
uid0=$(k get deploy ci-placeholder -n "$NS" -o jsonpath='{.metadata.uid}')
gen0=$(k get deploy ci-placeholder -n "$NS" -o jsonpath='{.metadata.generation}')
pod0=$(k get pods -n "$NS" -l app=ci-placeholder -o jsonpath='{.items[0].metadata.uid}')
pass "$PREV_TAG installed (operator $img0), example Ready, child generation $gen0"

k apply --server-side --force-conflicts -f chart/crds/crd.yaml > /dev/null
pass "this commit's CRDs applied before the upgrade"
helm upgrade vcso "${CHART_TGZ:?}" --namespace "$NS" --set example.enabled=true --wait --timeout 5m > /dev/null
k rollout status -n "$NS" deploy -l app.kubernetes.io/name=vllm-coldstart-operator --timeout=120s > /dev/null
img1=$(k get deploy -n "$NS" -l app.kubernetes.io/name=vllm-coldstart-operator -o jsonpath='{.items[0].spec.template.spec.containers[0].image}')
[ "$img1" != "$img0" ] || fail "operator image unchanged after the upgrade ($img1)"
pass "upgraded: operator $img0 -> $img1"

# Let the new operator reconcile the running service a few times.
sleep 30
uid1=$(k get deploy ci-placeholder -n "$NS" -o jsonpath='{.metadata.uid}')
gen1=$(k get deploy ci-placeholder -n "$NS" -o jsonpath='{.metadata.generation}')
pod1=$(k get pods -n "$NS" -l app=ci-placeholder -o jsonpath='{.items[*].metadata.uid}')
[ "$uid1" = "$uid0" ] || fail "child Deployment recreated ($uid0 -> $uid1)"
[ "$gen1" = "$gen0" ] || fail "child Deployment generation $gen0 -> $gen1: the upgrade rolls the service"
[ "$pod1" = "$pod0" ] || fail "serving pod replaced ($pod0 -> $pod1)"
phase=$(k get vllmservice ci-placeholder -n "$NS" -o jsonpath='{.status.phase}')
[ "$phase" = Ready ] || fail "service phase $phase after the upgrade"
pass "no roll: child UID, generation $gen1 and pod UID unchanged; service Ready"
