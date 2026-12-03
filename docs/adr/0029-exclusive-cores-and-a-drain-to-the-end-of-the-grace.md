# ADR-0029: Exclusive cores on request, and vLLM drains to the end of the grace

Status: Accepted; unit-tested; CRD rule checked by the API server in CI (e2e
job); rollout measurement against this release pending in
eks-llm-inference-platform (`experiments/canary-rollback`, amendment 6)
Date: 2026-12-03
Amends: ADR-0019 (a pod leaves the Service before it stops serving)

## Context

eks-llm-inference-platform measured a rolling update of the Deployment this
operator writes, v0.18.0 as shipped, on kind (`docs/evidence/
zero-downtime-operator-2026-12-03.md`, run 47046743484, two jobs on an Intel
Xeon 6975P-C, 0.6 req/s, one stable pod and its surge pod on a four-core
node).

## Facts that constrain the design

1. **No request is lost.** Make-before-break (maxSurge 1, maxUnavailable 0)
   and the 110 s pre-stop sleep drained every rep, good and bad version,
   with vLLM's `--shutdown-timeout` at its default.
2. **A good update burns 5.6 to 6.6 times the baseline's error budget**
   (663 % and 564 % against 137 % and 124 %), all through time per output
   token: TPOT p95 rises from 0.12 to 0.16-0.19 s, over the 0.17 s
   objective; TTFT stays inside its bucket.
3. Every operator pod was Burstable, `Cpus_allowed_list: 0-3`: the operator
   sets the CPU as a request only, so the kubelet's static CPU manager pins
   nothing, and the stable pod shares all four cores with the surge pod
   while that one loads, warms and serves, about 190 s.
4. The same bench with Guaranteed pods on exclusive cores (amendment 5, same
   CPU, the pod spec written by hand) burned 100-133 % in the same good
   update, against a 100-116 % baseline.
5. The static CPU manager gives exclusive cores only to a container of a
   Guaranteed pod (every resource with limit = request) whose CPU is a
   whole number of cores (Kubernetes, "Control CPU Management Policies on
   the Node").
6. The request-only rule was written against throttling: a CPU limit is
   enforced as a CFS quota, and a fractional limit on shared cores
   throttles the tokenizer and the HTTP front-end in bursts. On cores of
   its own a container cannot use more than its count anyway.
7. vLLM v0.34.0, `vllm serve --shutdown-timeout` (`vllm/config/vllm.py`,
   `shutdown_timeout`, default 0, `ge=0`): "Shutdown will be delayed for up
   to this amount of time to allow already-running requests to complete.
   Any remaining requests are aborted once the timeout is reached." At 0
   SIGTERM aborts whatever is still running.
8. The grace stays 120 s: on EKS AL2023 the kubelet's graceful node
   shutdown terminates pods with min(pod grace, 120 s) (ADR-0028, fact 1),
   and a Spot interruption notice gives two minutes. A larger grace would
   not be honoured on either path.

## Decisions

- **`spec.cpuPolicy`, `Shared` (default) or `Exclusive`.** `Shared` is
  v0.18.0 unchanged: CPU request only, Burstable. `Exclusive` adds a CPU
  limit equal to the request; memory is already request = limit, so the
  serving pod is Guaranteed and, on a node whose kubelet runs the static
  CPU manager policy, gets cores of its own. It applies to serving pods,
  with or without a GPU; the placeholder ignores it.
- **The API server enforces whole cores.** A CEL rule on the CRD's spec
  rejects `Exclusive` unless `cpu` is set, is a quantity, is an integer
  and above zero, and `memory` is set. `"2"` passes; `1500m` does not, and
  neither does `2000m`: the library's `isInteger()` is false for a quantity
  written in milli units even when its value is whole (seen by the API
  server of the e2e job, kind node v1.36.4). The kubelet would pin `2000m`;
  the rule is stricter and its message says how to write it. A pod that would be Guaranteed but not pinned, or not Guaranteed
  at all, is refused at admission instead of shipped looking pinned. The
  rule uses the Kubernetes CEL quantity library (GA since 1.31; the
  operator builds against the 1.36 API).
- **`--shutdown-timeout` derived from the grace:** grace 120 s − pre-stop
  110 s − 5 s exit margin = 5 s, a compile-time constant asserted positive.
  It is placed before `extraArgs`: vLLM's parser keeps the last value, so
  a service that sets its own wins.
- The pre-stop sleep stays the drain (ADR-0019, fact 1). The timeout
  closes what came after it: a request still running when the sleep ends
  gets the rest of the grace instead of an abort at SIGTERM.
- Fleets keep `Shared` for their children; a fleet field waits for a
  fleet that asks for it.
- Rejected:
  - `Exclusive` as the default: it needs the static policy on the node to
    mean anything, whole cores, and a memory size; every existing service
    would change QoS on upgrade. Opt-in, measured first.
  - CPU limit = request on any quantity: with a fractional CPU the pod is
    Guaranteed but shares cores and is quota-throttled, the case fact 6
    warns about.
  - Validating in the operator only (a status message or a reconcile
    error): the bad spec is stored and the user learns late.
  - Moving the drain into vLLM (a short pre-stop for endpoint propagation,
    then a long `--shutdown-timeout`): the llm-d simulator of the CI jobs
    exits on SIGTERM in 0.3 s and ignores the flag, and how vLLM's HTTP
    server treats a stream in flight during that wait is not measured here.
    It stays a candidate once measured.
  - A grace above 120 s to make the timeout longer (fact 8).

## Consequences

- Every serving pod rolls once on upgrade: its arguments gain
  `--shutdown-timeout 5`. The placeholder and simulator pods keep their
  template.
- `Exclusive` services are Guaranteed: the scheduler needs whole free cores
  on a node for the surge pod too, so a make-before-break update needs the
  node (or the cluster) to fit two replicas' cores at once, as it already
  needed their memory.
- Without the static CPU manager policy on the kubelet the pod is
  Guaranteed but shares the node's cores: the operator cannot see the
  kubelet's policy and does not check it. The node pool must set it
  (`cpuManagerPolicy: static` and reserved CPUs for the system).
- A CRD change: apply the release's CRDs before `helm upgrade`.

## What this ADR does not prove

- That `Exclusive` brings the operator's good update back to the baseline's
  budget: amendment 6 of eks-llm-inference-platform runs again against
  this release (dispatch `canary-rollback`, `bench=operator`). Fact 4 is
  the expectation, measured with a hand-written pod spec, not with this
  one.
- That the 5 s of `--shutdown-timeout` change any measured outcome: no
  request in the bench was running at the end of the 110 s sleep. It is a
  correctness bound, not a measured gain.
- One CPU type, kind, no GPU, no EKS.
