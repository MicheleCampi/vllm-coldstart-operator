# Evidence: Pod Security restricted and vLLM CPU v0.35.0 (0.26.0), 2026-12-12

Pull request #112, head `06d196d`, workflow `compatibility` run
[49019009806](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/runs/49019009806),
GitHub-hosted `ubuntu-24.04` runners, kind v0.33.0. All 35 checks of the
pull request green.

## Pod Security restricted (ADR-0036)

Job "Pod Security restricted, vLLM CPU v0.35.0 on kubernetes 1.36"
(protocol `hack/distribution/pod-security-check.sh`). The operator was
installed from the chart into `vllm-system`, labelled
`pod-security.kubernetes.io/enforce=restricted` before the install; the
model namespace `restricted` enforces the same. Runner CPU Intel Xeon
Platinum 8573C (AVX-512).

| | Result |
|---|---|
| H1: no `runAsUser` | **holds.** No pod created; the ReplicaSet was refused: `violates PodSecurity "restricted:latest": runAsNonRoot != true (pod or container "inference" must set securityContext.runAsNonRoot=true)`. At 31 s (`progressDeadlineSeconds: 30`) the VllmService read `Stalled=True`, `Ready=False` reason `RolloutStuck`, message "Deployment created; no replica ready yet; rollout stuck (ProgressDeadlineExceeded); pods not created: pods "rootful-..." is forbidden: violates PodSecurity ..." |
| H2: `runAsUser: 1000` | **holds.** Pod admitted, `id -u` in the container 1000, Ready in 76 s (weights from the Hugging Face Hub at the pinned revision), first request after Ready 200 in 2.17 s, 0 restarts |
| operator namespace | enforces `restricted`; the chart installed with `--wait` |

Result line: `{"vllm": "v0.35.0", "operator_namespace_enforce": "restricted", "h1": true, "h1_s": 31, "h2": true, "phase": "Ready", "ready_s": 76, "uid": "1000", "first_code": 200, "first_s": 2.17, "restarts": "0"}`

## vLLM CPU v0.33.0-v0.35.0 (H4 of hack/distribution/README.md)

| vLLM CPU | Ready (s) | first request after Ready | second | CPU |
|---|---|---|---|---|
| v0.33.0 | 440 | 200 in 4.13 s | 4.08 s | AMD EPYC 7763 (AVX2 only) |
| v0.34.0 | 60 | 200 in 2.64 s | 2.62 s | Intel Xeon 6975P-C (AMX, AVX-512) |
| v0.35.0 | 76 | 200 in 3.27 s | 3.27 s | Intel Xeon Platinum 8573C (AVX-512) |

H3 (Kubernetes 1.34-1.37 x Helm 4.3.2 and 3.22.1, 8 cells, upgrade from
v0.24.0 without rolling a service): holds. H4: holds.

## Quickstart on the v0.35.0 example

Workflow `quickstart`, 3 repetitions as written in docs/QUICKSTART.md:
control plane 49.0-52.2 s, first completion 134.5-179.1 s (limit 300 s).

## Why v0.35.0

trivy 0.70.0, `--ignore-unfixed`, same database, 2026-12-12: v0.34.0
(`b14c3a46…`) 2 fixable CRITICAL (CVE-2026-89652, CVE-2026-98805 in
`linux-libc-dev`) and 84 HIGH; v0.35.0 (`5af55dea…`) 0 CRITICAL, 9 HIGH.

## Not proven here

- The signed-model init containers under `runAsUser` (unit-tested only).
- GPU images under `runAsUser`.
