#!/usr/bin/env bash
# Control-plane checks of one cell of the compatibility matrix (ADR-0032,
# hack/distribution/README.md H3), on the current kube context:
#   install CHART_TGZ  install the packaged chart with the example on, wait
#   checks             CRDs, operator, CRD rules, example Ready, GC
#   uninstall          helm uninstall leaves no operator pod
# One line per check; exits non-zero on the first failure.
set -euo pipefail
NS=vllm-system
k() { kubectl --request-timeout=30s "$@"; }
pass() { echo "PASS $*"; }
fail() { echo "FAIL $*"; exit 1; }

install() {
  helm install vcso "${CHART_TGZ:?}" --namespace "$NS" --create-namespace \
    --set example.enabled=true --wait --timeout 5m
  pass "helm $(helm version --template '{{.Version}}') installed the chart on $(k version -o json | python3 -c 'import sys,json; print(json.load(sys.stdin)["serverVersion"]["gitVersion"])')"
}

checks() {
  for c in vllmservices fleetservices nodestates; do
    k wait --for=condition=Established "crd/$c.inference.michelecampi.dev" --timeout=60s > /dev/null || fail "crd $c not Established"
  done
  pass "3 CRDs Established"
  k rollout status -n "$NS" deploy -l app.kubernetes.io/name=vllm-coldstart-operator --timeout=120s > /dev/null || fail "operator not rolled out"
  pass "operator Deployment rolled out"

  # The CRD's validation rules, run by this API server (server-side dry run).
  try() {
    printf '%s\n' "apiVersion: inference.michelecampi.dev/v1alpha1" "kind: VllmService" \
      "metadata: {name: rule-check, namespace: default}" "spec: {model: m, gpu: 0, $1}" \
      | k apply --dry-run=server -f - > /dev/null 2>&1
  }
  try 'cpuPolicy: Exclusive, cpu: "2", memory: 6Gi' || fail "valid cpuPolicy Exclusive rejected"
  ! try 'cpuPolicy: Exclusive, cpu: 1500m, memory: 6Gi' || fail "cpuPolicy CEL rule not enforced (1500m admitted)"
  ! try 'serviceAccountName: "Model"' || fail "serviceAccountName pattern not enforced"
  one='{promptTokens: 8, maxTokens: 8}'
  try "warmupRequests: [$one]" || fail "valid warmupRequests rejected"
  ! try "warmupRequests: [$one, $one, $one, $one, $one]" || fail "warmupRequests maxItems not enforced"
  pass "CRD rules enforced by the API server (CEL cpuPolicy, serviceAccountName, warmupRequests)"

  k wait vllmservice/ci-placeholder -n "$NS" --for=jsonpath='{.status.phase}'=Ready --timeout=180s > /dev/null || fail "example VllmService not Ready"
  pass "example VllmService Ready: $(k get vllmservice ci-placeholder -n "$NS" -o jsonpath='{.status.message}')"
  owner=$(k get deploy ci-placeholder -n "$NS" -o jsonpath='{.metadata.ownerReferences[0].kind}')
  [ "$owner" = VllmService ] || fail "child Deployment owner is '$owner'"
  k delete vllmservice ci-placeholder -n "$NS" --wait=true > /dev/null
  for i in $(seq 1 60); do k get deploy ci-placeholder -n "$NS" > /dev/null 2>&1 || break; sleep 1; done
  ! k get deploy ci-placeholder -n "$NS" > /dev/null 2>&1 || fail "child Deployment not garbage-collected"
  pass "owner reference set; child garbage-collected after ${i} s"
}

uninstall() {
  helm uninstall vcso --namespace "$NS" --wait --timeout 2m > /dev/null
  for i in $(seq 1 60); do
    [ -z "$(k get pods -n "$NS" -l app.kubernetes.io/name=vllm-coldstart-operator -o name)" ] && break; sleep 1
  done
  [ -z "$(k get pods -n "$NS" -l app.kubernetes.io/name=vllm-coldstart-operator -o name)" ] || fail "operator pod left after uninstall"
  pass "helm uninstall left no operator pod"
}

"$@"
