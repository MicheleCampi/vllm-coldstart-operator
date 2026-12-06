# Compatibility

What vllm-coldstart-operator 0.22.0 is tested with. "Tested" means the
workflow [`compat.yml`](../.github/workflows/compat.yml) passed on that
combination; it runs on every pull request that touches the chart or the
CRDs, on every release tag, and weekly. Anything not in these tables may
work, but is not tested. Evidence of the runs behind this page:
[distribution-2026-12-06.md](evidence/distribution-2026-12-06.md).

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
| v0.34.0 | tested | 1.00x the second |
| v0.33.0 | tested | 1.02x the second |
| v0.32.0 | tested | 1.01x the second |

- CPU images only; the operator's contract with the server (arguments,
  startup probe, `/health`, OpenAI API) is the same on GPU images, which
  this matrix does not run. GPU serving was validated by hand on A10 and L4
  (see the README).
- Seconds depend on the runner's CPU: in the run behind this table Ready
  took 61-196 s on an Intel Xeon 6975P-C (AMX) and 454 s on an AVX2-only
  AMD EPYC 7763, where the first request took 3.9 s.

## Upgrade

From the previous release (0.21.0) to this one, on Kubernetes 1.36 with
Helm 4: apply the new CRDs, `helm upgrade`; the operator is replaced and a
running service is adopted without a restart (same Deployment, same pod).
Services that set `warmupRequests` roll once on the upgrade to 0.22.0 (the
warmup's requests changed); see the CHANGELOG.
