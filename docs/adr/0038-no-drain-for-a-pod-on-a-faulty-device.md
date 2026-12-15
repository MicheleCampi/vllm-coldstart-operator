# ADR-0038: No drain for a pod evicted from a faulty device

Status: Accepted, amended once (below); unit-tested; on kind in CI (workflow
`compatibility`, job "DRA claim, device fault and recovery", H5 in
`hack/distribution/dra-check.sh`). Not yet on a real GPU.
Date: 2026-12-15

## Context

Every serving pod sleeps 110 s in a pre-stop hook before SIGTERM (ADR-0019,
ADR-0024), so a stream in flight can finish while its endpoint leaves the
Service. That is right for a rollout, a node drain or a node shutdown: the
device still serves.

A `NoExecute` DeviceTaintRule says the opposite: the device must not be used.
The device taint eviction controller deletes the pods that hold it with
their own grace period, after it marks them with the condition
`DisruptionTarget`, reason `DeletionByDeviceTaintManager`. Such a pod then
spends the full 110 s drain on a device that can no longer finish a stream,
and keeps its node's CPU and memory meanwhile.

Measured twice:
- On kind (ADR-0037, run 49092144763): the evicted pod was gone 119 s after
  the taint, 110 s of it the drain.
- Live on a real L4 on GKE (gke live A-033, session 3, 2026-12-14, finding
  F11): repair to HTTP 200 took 204 s, 110 s of it the same drain. The
  replacement first read "Insufficient cpu/memory" because the draining pod
  still held the node's resources.

## Decision

1. The operator watches the pods it manages (label
   `app.kubernetes.io/managed-by`). When one is being deleted and carries
   `DisruptionTarget=True` with reason `DeletionByDeviceTaintManager`, the
   operator deletes it again with a grace period of 5 s
   (`FAULT_GRACE_SECONDS`, the ADR-0029 exit margin for vLLM). The API server
   applies a shorter grace period to a deletion in progress, and the kubelet
   cuts the pre-stop hook short.
2. Only that reason triggers it. Evictions through the Eviction API, the node
   lifecycle taint manager, a rollout or ADR-0028's node shutdown keep the
   drain. A pod whose pending deletion is already 5 s or less is left alone,
   so the watch does not loop.
3. RBAC: `watch` on `pods` (it had `get`, `list` and `delete` already for
   ADR-0028).
4. Not a spec field. Who wants a drain on a device taken out of service for
   maintenance uses the `NoSchedule` effect and a rollout, or a toleration
   with `tolerationSeconds`, which Kubernetes offers for that case.

## Amendment 1 (2026-12-15, after the first run, before any claim)

The first run refuted H5 (job 152799970528, kind 1.37.0): the operator
shortened the deletion within a second of the taint (its log says so), and
the pod was still gone only after 118 s. H1-H4 held. The cause is in the
kubelet: on Kubernetes 1.37 `executePreStopHook` waits for the hook or the
grace it started with, and a shorter grace period that arrives later does
not interrupt it. The kubelet on Kubernetes' main branch does interrupt it
("a shorter deletion grace period supersedes this hook invocation"), so
decision 1 is kept for the kubelets that carry that change.

For 1.37, the drain itself changes, for the replicas whose devices come from
DRA claims (`spec.deviceClassName`, ADR-0037), the only ones a device taint
can evict:

5. The pre-stop hook is no longer a fixed 110 s sleep. It is a script that
   waits `DRAIN_MIN_SECONDS` (15 s, for the endpoint to leave the Service
   and the routers in front of it), then reads the local server's
   `vllm:num_requests_running` and `vllm:num_requests_waiting` once a
   second and returns as soon as both are 0, at 110 s at the latest. A
   server whose metrics do not answer is drained for the full 110 s, and an
   image without `python3` (the llm-d simulator of ADR-0024) runs the fixed
   `sleep 110` through the shell, as before.
6. Consequence beyond device faults, on those replicas: a rollout or node
   drain with nothing in flight ends its drain after 15 s instead of 110 s;
   streams in flight are still waited for, up to 110 s, as ADR-0019 and
   ADR-0024 require. The image needs `/bin/sh`.
7. Every other replica keeps the fixed sleep, so its pod template does not
   change and an operator upgrade does not roll it (CI job "upgrade from the
   previous release" failed on the first version of this amendment, which
   changed the hook for every replica). A replica on DRA devices rolls once
   on the upgrade to 0.28.0.

H5 and its threshold are unchanged. The zero-downtime, fault and canary jobs
in CI, which rely on the drain, run on this change too.

## How it is proven

Pre-registered as H5 of the DRA check on kind (Kubernetes 1.37.0, DRA
example driver with two simulated GPUs): after the `NoExecute` taint on the
allocated device, the evicted pod is gone within 30 s of the taint (119 s
before this ADR), and the operator logs the shortened deletion. H1-H4 of
ADR-0037 keep their thresholds.

## Consequences

- A faulty device's pod frees its node within seconds, and the replacement
  is not held back by its CPU and memory.
- Requests in flight on that pod end at once instead of after up to 110 s.
  On a device the cluster has declared faulty they could not complete, and
  the client retries against a healthy replica.
- An administrator's `NoExecute` taint on a healthy device ends its pods
  without a drain. That is what `NoExecute` asks for; the alternatives are
  in decision 4.
