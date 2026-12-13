# Compatibility

What vllm-coldstart-operator 0.26.0 is tested with. "Tested" means the
workflow [`compat.yml`](../.github/workflows/compat.yml) passed on that
combination; it runs on every pull request that touches the chart or the
CRDs, on every release tag, and weekly. Anything not in these tables may
work, but is not tested. Evidence of the runs behind this page:
[distribution-2026-12-06.md](evidence/distribution-2026-12-06.md) (first
run) and [pod-security-2026-12-12.md](evidence/pod-security-2026-12-12.md)
(0.26.0: vLLM v0.33.0-v0.35.0, Pod Security restricted).

## Kubernetes and Helm

The chart is installed with `--wait`, the CRDs and their validation rules
are checked on that API server, an example `VllmService` reaches Ready and
is garbage-collected, and `helm uninstall` removes the operator.

| Kubernetes | Helm 4.3.2 | Helm 3.22.1 |
|---|---|---|
| 1.37 (1.37.0) | tested | tested |
| 1.36 (1.36.4) | tested | tested |
| 1.35 (1.35.8) | tested | tested |
| 1.34 (1.34.11) | tested | tested |

- Upstream Kubernetes on kind v0.33.0 node images. The operator also runs on
  EKS 1.37 and GKE 1.36 in the author's platforms
  ([eks-llm-inference-platform](https://github.com/MicheleCampi/eks-llm-inference-platform),
  [gke-llm-inference-platform](https://github.com/MicheleCampi/gke-llm-inference-platform)),
  which this matrix does not test.
- The chart declares `kubeVersion: ">=1.34.0-0"`. Below 1.34 is not tested.
- Helm 3 no longer receives security fixes (since 2026-11-11); it is tested
  because many clusters still install with it.

## vLLM

Real serving on CPU: the operator, installed from the chart, serves
Qwen2.5-0.5B-Instruct with `warmupRequests`; the pod reaches Ready with no
restart, and the first request after Ready is answered 200 and as fast as
the next one.

| vLLM CPU image (x86_64) | Ready, no restart | first request after Ready |
|---|---|---|
| v0.35.0 | tested | 1.00x the second |
| v0.34.0 | tested | 1.01x the second |
| v0.33.0 | tested | 1.01x the second |

- CPU images only; the operator's contract with the server (arguments,
  startup probe, `/health`, OpenAI API) is the same on GPU images, which
  this matrix does not run. GPU serving was validated by hand on A10 and L4
  (see the README).
- Seconds depend on the runner's CPU: in the run behind this table Ready
  took 60 s (v0.34.0, Intel Xeon 6975P-C, AMX), 76 s (v0.35.0, Intel Xeon
  Platinum 8573C) and 440 s (v0.33.0, AVX2-only AMD EPYC 7763, first
  request 4.13 s).

## Pod Security

With `spec.runAsUser` (ADR-0036) the served pod passes the Pod Security
Standard `restricted`. Tested on Kubernetes 1.36 with vLLM CPU v0.35.0, the
operator's own namespace and the model's both enforcing `restricted`:
without `runAsUser` the pod is refused at admission and the service reads
`Stalled` with the refusal in its message (31 s with
`progressDeadlineSeconds: 30`); with `runAsUser: 1000` the model serves as
user 1000, Ready in 76 s, first request 200 in 2.17 s, no restart.

## Dynamic Resource Allocation

With `spec.deviceClassName` (ADR-0037) the served pod gets its devices from
a ResourceClaim (`resource.k8s.io/v1`, Kubernetes 1.34 and later) instead
of the `nvidia.com/gpu` limit. Tested on Kubernetes 1.37 with the DRA
example driver (two simulated GPUs) and vLLM CPU v0.35.0: the claim is
allocated and served (Ready in 66 s); a `NoExecute` DeviceTaintRule on the
device evicts the pod at once and the replacement serves from the other
device 120 s after the taint; with no healthy device the service reads
`Ready=False` with the scheduler's reason; after the repair it serves
again in 59 s. See `docs/evidence/dra-2026-12-13.md`.

## Upgrade

From the previous release to this one (run behind this page: 0.24.0 to
the 0.26.0 candidate), on Kubernetes 1.36 with Helm 4: apply the new CRDs, `helm upgrade`; the operator is replaced and a
running service is adopted without a restart (same Deployment, same pod).
Services that set `warmupRequests` roll once on the upgrade to 0.22.0 (the
warmup's requests changed); see the CHANGELOG.
