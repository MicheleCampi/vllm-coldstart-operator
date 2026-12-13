# ADR-0037: Devices through DRA claims, and a device fault the service can read

Status: Accepted; unit-tested; end to end on kind in CI (workflow
`compatibility`, job "DRA claim, device fault and recovery", protocol
`hack/distribution/dra-check.sh`, H1-H4). Not yet on a real GPU: that is
the gke L4 live it prepares.
Date: 2026-12-13

## Context

Until now the operator asked for GPUs the way Kubernetes did from 1.8: an
`nvidia.com/gpu` limit, served by the NVIDIA device plugin. The device plugin
counts GPUs and nothing else. It cannot say which GPU a pod may use, it
cannot take a faulty GPU out of service without draining the node, and the
scheduler never sees the device's attributes.

Dynamic Resource Allocation (DRA) replaces that model. It is GA since
Kubernetes 1.34 (`resource.k8s.io/v1`), and since 1.37 device taints and
tolerations are GA too:
- A driver publishes its devices with their attributes in ResourceSlices.
- A pod asks for devices through a ResourceClaim, usually created per pod
  from a ResourceClaimTemplate.
- The scheduler allocates a device to the claim.
- An administrator or a health monitor can taint a device with a
  DeviceTaintRule. `NoExecute` evicts the pods that use it.

GKE supports DRA on GPU node pools from 1.34 (NVIDIA DRA driver, manual
driver install, no autoprovisioning). NVIDIA has donated its DRA driver to
the Kubernetes project.

Two gaps followed for this operator:
- It could not serve on a cluster that hands out GPUs only through DRA.
- A pod that could not be scheduled read only "0/1 replicas ready" on the
  VllmService. The reason was in the pod's events, which an on-call engineer
  has to know to look at. Such a pod is one whose claim has no healthy device
  left, or that fits no node.

## Decision

1. **`spec.deviceClassName`** (optional). When set on a serving replica, the
   operator server-side applies a ResourceClaimTemplate that it owns. The
   template holds one request, `devices`, for `ExactCount` devices of that
   DeviceClass: `gpu` devices, or one when `gpu` is 0 (a CPU server that
   only holds the device, as the kind test does). The pod references the
   template, and the serving container consumes the claim. The
   `nvidia.com/gpu` limit is not set then. The init containers of a signed
   model do not hold the device (ADR-0033). The inert placeholder never
   holds one. Unset, nothing changes.
2. **One claim per pod.** Each pod gets its own ResourceClaim from the
   template, released with the pod. A taint on one device evicts only the
   pods that use it. Their replacements get new claims, which the scheduler
   allocates to a device that is not tainted.
3. **The template's name carries a digest** of what it asks for: the
   DeviceClass and the count, hashed with FNV-1a in 32 bits. A template's
   spec is immutable, so a change of class or count is a new template and a
   rolling update, never a rejected patch. The hash is written out in the
   code rather than taken from std, whose hasher may change between Rust
   releases and would then rename every template and roll every model.
   The old template stays until the VllmService is deleted (owner
   reference). A ReplicaSet of the previous spec can still create its pods.
4. **An unschedulable pod reads on the service.** While fewer replicas are
   ready than wanted, the operator lists the service's pods. When one has
   `PodScheduled=False` with reason `Unschedulable`, the scheduler's message
   is added to the status message as `pods unschedulable: ...`, and so to the
   Ready condition. This is not a DRA rule: it covers any pod the scheduler
   cannot place. It does not set `Stalled`. Such a pod schedules on its own
   once a device or a node frees, and kstatus keeps `Stalled` for errors that
   need someone to act.
5. **RBAC:** `get`, `create` and `patch` on `resourceclaimtemplates`. There
   is no `delete`: templates go with their VllmService, and the claims are
   the control plane's.

## How it is proven

On kind (Kubernetes 1.37.0) in CI, with the Kubernetes DRA example driver
v0.5.0 advertising two simulated GPUs. vLLM CPU serves and holds one GPU.
Pre-registered:
- **H1, claim:** the pod gets one device from its own claim (driver
  `gpu.example.com`), the driver's environment reaches the container
  (`GPU_DEVICE_*`), there is no device-plugin limit, and the first request
  after Ready returns 200.
- **H2, fault:** a `NoExecute` DeviceTaintRule on the allocated device
  evicts the pod within 60 s. The replacement is allocated the other device,
  never the tainted one. The service is Ready and answers 200 again within
  300 s of the taint.
- **H3, no healthy device:** with the second device tainted too, the
  replacement cannot be scheduled. Within 60 s of its eviction, the
  VllmService reads `Ready=False` with the scheduler's reason in its message.
- **H4, repair:** after both rules are deleted, the service is Ready and
  answers 200 within 300 s.

**Amendment 1 (2026-12-13, after the second run, before any claim):** in
H2, "evicts" now means the taint manager requested the pod's deletion
(`deletionTimestamp` set), threshold unchanged. The pod then drains through
its preStop sleep (110 s) and grace period (120 s) before it is gone. The
second run measured that removal (119 s) and counted it as the eviction, so
H2 read refuted while the mechanism worked: the replacement on the other
device was Ready and answered 200 182 s after the taint. The removal time is
still reported. That a faulty device's pod drains for 110 s is a finding, not
a hypothesis: a drain is only useful while the device still serves.

A client pod sends one request per second for the whole run. Its failures
are reported, not hypothesised: with one replica, a device fault is an
outage until the replacement is warm.

## Consequences

- The same VllmService serves on a device-plugin cluster (field unset) and
  on a DRA cluster (field set). Moving between them is one field and one
  rolling update.
- A faulty GPU is handled with the cluster's own primitive, a device taint
  set by hand or by a health monitor. The node is not drained, and other
  models on healthy GPUs of the same node keep running.
- Not covered here, said plainly:
  - Device selectors by attribute (GPU model, memory) and prioritized
    alternatives are not exposed. The DeviceClass is the selection.
  - Sharing a device between pods is not exposed either.
  - The simulated driver proves the Kubernetes side, not the NVIDIA one.
    The NVIDIA DRA driver, a real Xid fault and DCGM telemetry are the gke
    L4 live's (BUDGET row to approve before it runs).
