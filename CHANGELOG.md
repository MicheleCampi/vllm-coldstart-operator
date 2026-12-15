# Changelog

All notable changes to vllm-coldstart-operator are recorded here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.28.0] — 2026-12-15
### Changed
- **No drain for a pod evicted from a faulty device** (ADR-0038). When the device taint eviction controller deletes a serving pod (`DisruptionTarget`, reason `DeletionByDeviceTaintManager`, from a `NoExecute` DeviceTaintRule), the operator shortens its deletion to 5 s, so it does not spend the 110 s pre-stop drain on a device that can no longer serve. Live on an L4 that drain was 110 s of a 204 s repair (gke A-033, finding F11). Other evictions keep the drain.
- **On replicas with `deviceClassName`, the pre-stop drain ends when the server is idle** (ADR-0038 amendment 1; such a replica rolls once on this upgrade, every other keeps the fixed sleep and does not roll): after 15 s it reads vLLM's `num_requests_running` and `num_requests_waiting` and returns when both are 0, at 110 s at the latest, as the fixed sleep did. On Kubernetes 1.37 the kubelet does not cut a running pre-stop hook when the grace period is shortened, so this is what frees a faulty device's pod. An image without `python3` keeps `sleep 110`; the image needs `/bin/sh`.
- RBAC: `watch` on `pods`.
- CI job "DRA claim, device fault and recovery": H5, the evicted pod is gone within 30 s of the taint (119 s before).

## [0.27.0] — 2026-12-13
### Added
- **`spec.deviceClassName`** (ADR-0037): the replica's devices come from Dynamic Resource Allocation. The operator owns a ResourceClaimTemplate of that DeviceClass, asking for `gpu` devices (one for a CPU server), and the serving container consumes the pod's claim instead of the `nvidia.com/gpu` limit. A device tainted `NoExecute` (DeviceTaintRule) evicts only the pods using it; their replacements are allocated a healthy device. The template's name carries a digest of class and count, so a change is a rolling update. Unset, nothing changes.
- When a replica's pod cannot be scheduled (`PodScheduled=False`, `Unschedulable`), the scheduler's message is added to the VllmService status message (`pods unschedulable: ...`), for example no device left that the claim may use.
- CI job "DRA claim, device fault and recovery" (workflow `compatibility`): on kind 1.37 with the Kubernetes DRA example driver (two simulated GPUs), claim, device fault, no healthy device and repair (H1-H4).
### Changed
- RBAC: `get`, `create` and `patch` on `resource.k8s.io` `resourceclaimtemplates`.
### Security
- Dependencies updated (`cargo update`): 22 RustSec advisories closed, among them `rustls` 0.23.42, `rustls-webpki`, `quinn-proto`, `tokio` 1.52.3, `serde_json` 1.0.150, `kube-client` 5.1.0 and `url` 2.5.8 (OpenSSF Scorecard Vulnerabilities, 2026-12-12).
- `chrono` (unmaintained, RUSTSEC-2026-0543) replaced by `jiff`, the time crate `k8s-openapi` already uses; `serde_yaml` (deprecated, `unsafe-libyaml` RUSTSEC-2024-0449) replaced by `serde_norway` in `crdgen`, whose output is byte-identical.
- TLS uses the rustls `aws-lc-rs` provider, which offers post-quantum key exchange (X25519MLKEM768); rustls 0.23.46 deprecates the `ring` provider.
- CI fails on any RustSec advisory, unmaintained crate included (`cargo audit --deny warnings`).
- Release workflows are read-only at the top; only the jobs that publish get `packages`, `id-token` and `attestations` write.

## [0.26.0] — 2026-12-12
### Added
- **`spec.runAsUser`** (ADR-0036): the pod runs as that user id, never root (`runAsNonRoot`, user, group and `fsGroup`, seccomp `RuntimeDefault` at pod level), with a writable home on an emptyDir at `/home/vllm` (`HOME`, `USER`, `LOGNAME`) and `modelCacheHostPath` mounted under it, so it is admitted where the namespace enforces Pod Security `restricted`. Unset, the pod is unchanged.
- When the Deployment cannot create pods (`ReplicaFailure`: refused by Pod Security or a quota), its message is added to the VllmService status message, so a refused rollout reads `Stalled` with the reason on the service.
- CI job "Pod Security restricted" (workflow `compatibility`): operator and served model in namespaces enforcing `restricted` on kind; without `runAsUser` the pod is refused and the service reads why, with it the model serves as user 1000.
### Changed
- The CPU example (`deploy/examples/qwen-0-5b-cpu.yaml`, the quickstart's) serves on vLLM CPU v0.35.0 (2026-12-08). The v0.34.0 image carries two fixable CRITICAL CVEs in `linux-libc-dev` (kernel headers, CVE-2026-89652 and CVE-2026-98805); v0.35.0 has none and 9 fixable HIGH against 84 (trivy, 2026-12-12).
- Compatibility matrix: vLLM CPU v0.33.0-v0.35.0 (the current release and the two before it).
### Fixed
- The chart's install notes wait with `kubectl wait --for=condition=Ready`, as the quickstart does since 0.25.0, instead of on the phase.

## [0.25.0] — 2026-12-12
### Added
- **Standard conditions on VllmService** (ADR-0035): `status.conditions` in the shape of `metav1.Condition`, with the types the Kubernetes status library (kstatus) reads: `Ready` (reason `Serving`, `NoReplicaReady`, `Warming`, `RollingOut` or `RolloutStuck`), `Reconciling` and `Stalled` (reason `ProgressDeadlineExceeded`). `kubectl wait --for=condition=Ready` works, and Flux or kpt read the service's health without a custom check. The phase stays and is derived from the same inputs.
- **`spec.progressDeadlineSeconds`** (30-86400, API server enforced): how long a rollout may go without progress before the service reads `Stalled`. Unset keeps the Deployment default, 600 s.
- CI on kind: a new spec whose image cannot be pulled, with the previous spec serving, reads `Ready=False RolloutStuck`, `Stalled=True` and phase `Updating` within the deadline; back to a good image it reads `Ready=True` again.
### Fixed
- **The `Updating` message no longer reads as if the new spec served.** 0.24.0 wrote "1/1 replicas ready; 1/1 on the current spec" for a new pod that never started: the second number counted pods created, not pods serving. The message now says what the Deployment knows, in the words of `kubectl rollout status` (for example "1 replica of the previous spec still running").
### Changed
- The quickstart waits with `--for=condition=Ready`.
- The compatibility upgrade job starts from v0.24.0 (was v0.22.0).
### Upgrading
- New optional spec and status fields: apply the new CRDs. Services do not roll.

## [0.24.0] — 2026-12-07
### Changed
- **A VllmService reads Ready only once its current spec serves** (ADR-0034). Until 0.23.0 the phase came from ready replicas only, so a new spec whose pod could not start (model-promotion-bridge's e2e: weights changed after signing, the pod in `Init:Error`) read Ready while the previous spec's replica served. Ready now also needs the rollout to be complete, as `kubectl rollout status` decides it; while the previous spec serves the phase is the new `Updating`, with "rollout stuck (ProgressDeadlineExceeded)" in the message when the Deployment says so. FleetService and warmth read an Updating child as serving, as before.
### Added
- VllmService status: `observedGeneration` (the generation the status describes), `readyReplicas`, `updatedReplicas`.
### Upgrading
- New optional status fields: apply the new CRDs. Services do not roll.

## [0.23.0] — 2026-12-06
### Added
- **`spec.modelSignature`: weights run only if their signature verifies** (ADR-0033). For an `s3://` model, two init containers run before vLLM: `model-fetch` (AWS CLI 2.43.3) copies the location into an `emptyDir` (`sizeLimit`), `model-verify` (OpenSSF Model Signing CLI 1.1.1, Sigstore's image) checks the copy against `model.sig` and the expected signer (`identity`, `issuer`, Sigstore keyless). A missing signature, another signer, a changed, added or removed file, or an unreachable Sigstore stops the pod before vLLM starts. vLLM serves the verified copy read only, under the model's name, so the bytes it loads are the bytes checked. The CRD accepts the field only with an `s3://` model (new CI step). Experiment and gate: workflow `model signature`, `hack/model-signature/` (protocol written before the first run). Measured on kind (`docs/evidence/model-signature-2026-12-06.md`, Qwen2.5-0.5B, 0.99 GB, keyless signature by the job): unsigned, one flipped bit in the weights, a changed chat template, an added file, a removed file, another signer and an unreachable Sigstore refused before vLLM started, 7 of 7; signed model served 3 of 3; copy 2-4 s, check 2 s, time to Ready unchanged (-2 s median against the unsigned stream). Known limit, confirmed: a validly signed set copied under another location verifies.
- The init images are listed in the chart's Artifact Hub image list (CI checks the list against the source) and moved by Renovate (the verifier only with a manual approval).
### Fixed
- Chart maintainer carries an email (the GitHub noreply address): Artifact Hub drops a Helm maintainer without one, so the 0.22.0 page shows none.
### Upgrading
- New optional CRD field: apply the new CRDs. Services without `modelSignature` do not roll.

## [0.22.0] — 2026-12-06
### Added
- **The chart is published to `oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator`, signed and attested** (ADR-0032). `release-image.yml` pushes it on a release tag after the image, pins the image by the digest that run built (`image.digest`, new value), signs it with cosign keyless (the image's identity: this workflow at the tag) and attaches SLSA build provenance; the job verifies both and runs negative controls (another identity, an unsigned copy). A pull request runs the same steps against a local registry without publishing.
- Artifact Hub metadata: `artifacthub.io/*` annotations, chart README, `values.schema.json` (unknown keys and `replicaCount` above 1 rejected), `NOTES.txt`; `artifacthub-repo.yml` and the on-demand workflow `artifacthub metadata`.
- `docs/QUICKSTART.md`, run as written by the new workflow `quickstart` (pull requests on the chart or the page; release tags and weekly against the published chart).
- Compatibility matrix, workflow `compatibility` and `docs/COMPATIBILITY.md`: Kubernetes 1.34-1.37 x Helm 4.3 and 3.22, upgrade from the previous release without rolling a service, vLLM CPU v0.32.0-v0.34.0. `kubeVersion: ">=1.34.0-0"`.
### Fixed
- **`warmupRequests` now warms the sampling path** (ADR-0032 amendment 3). In 0.21.0 its requests were greedy (`temperature: 0`), while clients sample with the server's defaults, so the first sampled request after Ready still paid a one-time cost: 2.1-3.1x the second (12.8-13.0 s against 4.1-4.6 s on an AVX2-only CPU). The warmup now sets no sampling parameter; the compatibility run measured 1.00-1.02x on vLLM v0.32.0-v0.34.0. Without `warmupRequests` nothing changes (the default probe already sampled).
### Changed
- **`example.enabled` defaults to `false`**: the chart installs the operator and its CRDs, no workload.
- CI installs Helm 4.3.2 (was 3.21.0).
### Upgrading
- No CRD change. Services without `warmupRequests` do not roll (tested by the `compatibility` workflow from 0.21.0); services with `warmupRequests` roll once (new probe command).
- If you relied on the example `VllmService`, set `example.enabled=true`, or `helm upgrade` deletes it.
- Releases from this one on can be installed from the OCI registry instead of the git checkout.

## [0.21.0] — 2026-12-06
### Added
- **`spec.warmupRequests`, a warmup with the shape of real traffic** (ADR-0031). Up to 4 requests the startup probe sends before a serving pod can be Ready: API (`Completions` or `ChatCompletions`), prompt length (`promptTokens`, words built in the pod), output tokens (`maxTokens`, exact) and `stream`. They share one 110 s deadline per probe attempt; a failed attempt retries and the server keeps what it warmed. The CRD bounds the list (4 items, 1-131072 and 1-8192 tokens, the API enum); a new CI step checks the API server applies them. Measured on kind (`docs/evidence/warmup-shape-2026-12-05.md`, protocol written before the runs; vLLM CPU v0.34.0, Qwen2.5-0.5B, 1087-token streamed prompt, 128 tokens): without the field the first request waited 1.98-2.37 x the steady time to first token (Intel AMX 1.8 s against 0.9 s; AMD AVX2 173-185 s against 78 s); with it 1.00-1.12 x. The price is time to Ready: +8 s on Intel, +290 s on AMD.
- Experiment workflow `warmup shape` (on demand) and `hack/warmup-shape/`.
### Upgrading
- Apply the release's CRDs before `helm upgrade` (new field).
- No pod rolls: unset, the probe is v0.20.0's byte for byte (unit test).
- Each warmup request must fit the server's context window and finish warm within 110 s, or the pod never becomes Ready.

## [0.20.0] — 2026-12-05
### Added
- **`spec.serviceAccountName`, a ServiceAccount per service** (ADR-0030). Every pod of the service runs as the named account, so a cloud identity (EKS Pod Identity, IRSA, GKE Workload Identity) is bound to one model instead of the namespace's `default` account. The operator references the account and does not create it. The CRD checks the name (DNS subdomain, 1-253 characters). First use: eks-llm-inference-platform reads model weights from S3 through Pod Identity, which live A-030 (2026-12-05) had to bind to `default` (recorded as non-standard).
### Upgrading
- Apply the release's CRDs before `helm upgrade` (new field).
- No pod rolls: unset, the field is not written to the pod template.

## [0.19.0] — 2026-12-03
### Added
- **`spec.cpuPolicy: Exclusive`, cores of its own for a serving replica** (ADR-0029). The CPU limit equals the request, so with memory (already request = limit) the pod is Guaranteed and a kubelet with the static CPU manager policy gives it whole cores. `Shared`, the default, is v0.18.0 unchanged (request only, Burstable). Measured by eks-llm-inference-platform on kind (`docs/evidence/zero-downtime-operator-2026-12-03.md`, run 47046743484): with v0.18.0 a good rolling update lost 0 requests but burned 5.6-6.6 x the baseline's error budget through TPOT, because the stable and the surge pod shared all four cores for ~190 s; the same update with hand-written Guaranteed pods on exclusive cores stayed at 100-133 %. A CEL rule in the CRD rejects `Exclusive` unless `cpu` is whole cores above zero written as an integer (`"2"`; `2000m` is refused) and `memory` is set; a new CI step checks the API server applies it.
### Changed
- **Serving pods run `vllm serve --shutdown-timeout 5`** (ADR-0029): the grace (120 s) less the pre-stop sleep (110 s) less a 5 s exit margin. vLLM's default 0 aborts every request still running at SIGTERM; now one still running when the sleep ends keeps going for the rest of the grace. `extraArgs` can set its own value (the last one wins).
### Upgrading
- Apply the release's CRDs before `helm upgrade` (new field and rule).
- Every serving pod rolls once (new argument). Placeholder and simulator pods do not.
- `Exclusive` needs `cpuManagerPolicy: static` on the nodes' kubelet to pin anything; the operator does not check it.

## [0.18.0] — 2026-11-23
### Fixed
- **Pods leave the Service when their node shuts down** (ADR-0028). On EKS AL2023 1.34+ the kubelet drains its own pods on an instance shutdown (graceful node shutdown, 150 s) without the API: no deletionTimestamp, and the kubelet stops probing readiness as soon as the termination starts (kubernetes/kubernetes#105780), so the pod stays Ready and routed for its whole 110 s pre-stop sleep. The EKS game day re-run of 2026-11-21 lost one request 111 s after `terminate-instances` (availability SLI 99.32 % against 99.5 %). The operator now watches Nodes and, when a kubelet reports "node is shutting down", deletes through the API the pods it manages on that node: the endpoint leaves the ready set within seconds, the pre-stop sleep drains it, and the replacement starts at once.
### Changed
- RBAC: `nodes` adds `watch`, `pods` adds `list`. The chart job checks the operator's ServiceAccount can watch nodes and list and delete pods.
- New CI job `node-shutdown`: graceful node shutdown on kind (D-Bus and logind added to the workers, `PrepareForShutdown` sent to one replica's node) under a client without retry; with the operator running no request may be lost and the target leaves the Service within 10 s; with it stopped the target must stay routed until SIGTERM, the defect itself.
### Upgrading
- No pod template change, no rollout. Upgrade the chart for the new RBAC.

## [0.17.0] — 2026-11-22
### Fixed
- **Ready means warm again on vLLM v0.34.0, decode included.** The startup probe now sends a sentence prompt with 16 tokens, where it used to send `"Hi"` with 1 token. One token ran only the prefill. On v0.34.0 decode pays its own first-use cost, so the first client after Ready still paid it. Study run 44953491417, eager mode: after a 1-token warmup, the first 32-token request took 5.1 s on an Intel Xeon 6975P (AMX, steady 2.6 s) and 61.4 s on an AMD EPYC 7763 (AVX2 only, steady 4.7 s). CI on `main` after #99, AMD runner: 64.33 s against the 8 s objective. The CI job now records the runner's CPU model and ISA next to every number.
### Changed
- **vLLM CPU image v0.11.2 → v0.34.0** in the CI job `first request after Ready on vLLM CPU` and in `deploy/examples/qwen-0-5b-cpu.yaml`: `docker.io/vllm/vllm-openai-cpu:v0.34.0-x86_64`, pinned by digest (upstream moved the CPU release image from ECR Public to Docker Hub). The probe of v0.16.0 still matters on v0.34.0: in eager mode (`warmupStrategy: Eager`) the first request after `/health` took 15 to 18 s on Intel (AMX) runners and 78 to 120 s on AMD runners in the study of 2026-11-21 (run 44953491417); in the default mode (CUDA graphs and compile on) there is no first-request penalty but the server takes 95 to 206 s to start, against 30 to 46 s in eager mode. Measured by this job on v0.34.0 (run 44956125336, an Intel runner, with the 1-token probe): first request without the operator 18.22 s, first request after Ready through the operator 5.26 s (objective 8 s), second request 2.67 s. On AMD runners the 1-token probe did not hold: see Fixed.
- Metric names and histogram edges the SLO rules use (`vllm:time_to_first_token_seconds` 22 edges, `vllm:request_time_per_output_token_seconds` edge 0.1, `vllm:request_success_total`, `vllm:num_requests_*`, `vllm:prefix_cache_*`) checked unchanged in v0.34.0 source.
- **`spec.image` defaults to a pinned vLLM release, not `:latest`** (VllmService and FleetService template): `vllm/vllm-openai:v0.34.0@sha256:20fdb089…`. A service without `image` is now reproducible and passes admission policies that reject `:latest`, such as the `disallow-latest-tag` Kyverno policy of eks-llm-inference-platform. The default moves only with operator releases.
- Rust toolchain 1.95 → 1.100 (rust-toolchain.toml, `rust-version`, builder image, CI action).
- kube 2 → 5 and k8s-openapi 0.26 (`v1_34`) → 0.29 (`v1_36`): the operator now compiles against the Kubernetes 1.36 API it runs on. CRDs regenerated (only the empty `categories` list is gone).
- Dependency updates by Renovate (`renovate.json`, `config:best-practices`, digests pinned) instead of Dependabot. It also covers the Rust toolchain, kind and its node image, and the vLLM CPU image in the workflow env.
### Upgrading
- Services that relied on the default get vLLM v0.34.0 instead of whatever `:latest` resolved to; their pods roll once. Set `image` explicitly to keep another version. Apply the release's CRDs before `helm upgrade` (the default lives in the CRD schema).

## [0.16.0] — 2026-11-21
### Changed
- **Ready means warm on serving pods.** A startup probe sends one 1-token completion to the local server (model id from `/v1/models`, API key from the pod's `VLLM_API_KEY`) before readiness is checked, so the first client request no longer pays the server's one-time costs. Before, `/health` answered as soon as the server was up and `warmupStrategy: Eager` only meant `--enforce-eager`. Measured on the vLLM CPU image with Qwen2.5-0.5B: first request 15.9 s cold, 2.0 s after a 1-token warmup that took 9 s (a 32-token warmup gives the same). Found by the EKS game day of 2026-11-20 (first request 17 to 19 s on a Ready replica). New CI job `first request after Ready on vLLM CPU` serves that model through the operator on kind and asserts the first request is within the 8 s objective.

### Upgrading
- Serving pods (GPU, or CPU with `cpu` and `memory`) with a non-empty `healthPath` get the probe; their pods roll once. The image must provide `python3` (every vLLM image does).
- The startup budget is 1 h (720 x 5 s). A server that cannot answer one completion in that time is restarted, where before it stayed not Ready.

## [0.15.0] — 2026-11-21
### Added
- **`spec.zoneSpread` on VllmService**: replicas spread across zones (`topology.kubernetes.io/zone`, maxSkew 1, counted by the Deployment's selector). `Preferred` (default) is ScheduleAnyway; `Required` is DoNotSchedule, so a replica stays Pending rather than stacking in one zone and an autoscaler such as Karpenter launches a node in the other zone; `Disabled` emits nothing (not `Off`, which YAML 1.1 parsers such as the API server read as the boolean false). Not applied when `nodeName` pins the replica (fleet children). Found by the EKS game day of 2026-11-20: after a Spot interruption both replicas of a model ended in one zone.
### Upgrading
- The CRDs changed (new optional field `zoneSpread`): apply the release's CRDs before `helm upgrade`.
- Existing services get the `Preferred` constraint, so their pods roll once on upgrade (make-before-break, maxUnavailable 0). `Required` needs zone labels on the nodes: on a cluster without them (kind) the pods stay Pending.

## [0.14.0] — 2026-11-21
### Added
- **Scheduling values for the operator pod:** `nodeSelector`, `tolerations` and `affinity` in the chart, all empty by default. A platform that keeps its controllers on a dedicated, tainted node group can now place the operator there. The EKS platform needs this: its game day #1 (2026-11-20) found model replicas scheduling onto the platform's node group, so that group is getting the `CriticalAddonsOnly` taint, and an operator without the toleration would move to Spot capacity.
### Upgrading
- No CRD change. With the defaults the rendered Deployment is the same as 0.13.0.

## [0.13.0] — 2026-11-17
### Added
- **`spec.env` on VllmService**: plain environment variables for a serving replica, for engine settings with no command-line flag. The vLLM CPU image sizes its KV cache only from `VLLM_CPU_KVCACHE_SPACE` (4 GiB by default, whatever the memory limit), which OOMKilled the 6Gi CPU example on EKS (2026-11-17); the example now sets it to 1. The operator's own variables (`LD_LIBRARY_PATH`, `VLLM_API_KEY`) cannot be overridden, credentials stay in `apiKeySecretRef`, and the placeholder pod gets no env.
### Upgrading
- The CRDs changed (new optional field `env`): apply the release's CRDs before `helm upgrade`. Existing services are unchanged.

## [0.12.0] — 2026-11-17
### Fixed
- **CPU-only serving.** A VllmService with `gpu: 0` was always the inert placeholder, so `cpu`/`memory` on a GPU-less service served nothing. With `gpu: 0` and both `cpu` and `memory` set, the operator now runs `vllm serve` with the args, `/dev/shm` and sizing of a GPU replica, without the GPU limit and without the GPU driver `LD_LIBRARY_PATH`. Example: `deploy/examples/qwen-0-5b-cpu.yaml`.

### Upgrading from 0.11.0
- A `gpu: 0` service that sets both `cpu` and `memory` starts serving its model on upgrade. Placeholders (no `cpu` or no `memory`) are unchanged.
- The CRDs changed (description of `gpu` only): apply the release's CRDs before `helm upgrade`.

## [0.11.0] — 2026-11-13
### Upgrading from 0.10.0
- The TTFT recording rules are renamed: `slo:ttft_over_1s:ratio_rate*` becomes `slo:ttft_over_objective:ratio_rate*`, plus `slo:ttft_over_le:ratio_rate*` and `slo:ttft_objective_le:info`. Sync the Grafana-managed rules again; queries and dashboards on the old names must follow.
- Ship the rules with this operator: `vcso_vllmservice_objective_ttft_seconds` now has a `le` label, and the rules use it. An older operator makes every declared objective "unsupported".
### Changed
- Each service is judged at the TTFT bucket edge its team declared (`spec.objective.ttftSeconds`), any of the 22 edges of vLLM v0.11.0; `VllmTtftObjectiveUnsupported` fires only off those edges (ADR-0027, #85).

## [0.10.0] — 2026-11-12

### Added

- **Scale-up from zero (#82).** `nodePool.provisionOnEmpty` on FleetService,
  default false. With no candidate node the controller applies a pause Pod
  `<fleet>-provision` requesting one GPU with the pool's nodeSelector, so the
  cluster autoscaler adds a node; it is deleted once a candidate exists. The
  ClusterRole gains get/create/patch/delete on pods.
- **Fleet objective and budget (#83).** `objective` and `budget` on
  FleetServiceSpec, same types as VllmService, copied to every replica.
- **Full SLO policy (#81).** TPOT and request-success burn-rate alerts
  (ADR-0026).

### Upgrading from 0.9.0

- The CRDs changed: apply the release's CRDs before `helm upgrade`, since
  Helm does not update them.

## [0.9.0] — 2026-11-05

### Added

- **Per-replica CPU and memory (#77).** `spec.cpu` on VllmService and the
  FleetService template sets a CPU request with no limit, so the tokenizer
  and HTTP front-end are not throttled; `spec.memory` sets request = limit.
  Unset fields emit nothing, so existing resources keep their behaviour. The
  placeholder pod (gpu=0) requests 10m / 16Mi.

### Upgrading from 0.8.0

- The CRDs changed: apply the release's CRDs before `helm upgrade`, since
  Helm does not update them.

## [0.8.0] — 2026-10-31

### Added

- **A per-team TTFT error budget from `spec.objective` (#75).** The operator
  exports the declared objective and budget as gauges, only when declared.
  Burn-rate alerts use each team's budget, 1 - percentile/100, default 5%.
  `VllmTtftObjectiveUnsupported` fires for an objective off the 1 s bucket.
  promtool tests show the same traffic pages a p99 team and not a p90 or
  undeclared one.

## [0.7.0] — 2026-10-31

### Upgrading from 0.6.0

- The CRDs changed: apply the release's CRDs before `helm upgrade`, since
  Helm does not update them.

### Security

- Release image: signed SLSA build provenance (actions/attest-build-provenance, Sigstore via OIDC), pushed to GHCR next to the image and verifiable with `gh attestation verify`. The unsigned BuildKit provenance is kept.
- **The vLLM API key comes from a Secret (S1).** `spec.apiKeySecretRef`
  {name, key} injects `VLLM_API_KEY` with `optional=false`, so a missing
  Secret keeps the pod from starting instead of starting it open; the key
  never appears in args. Unset means no key.
- **A hardened vLLM container (T5).** Every pod gets
  `allowPrivilegeEscalation=false`, capabilities drop ALL and seccomp
  RuntimeDefault. `runAsNonRoot` is not set: the image is user-supplied and
  vllm/vllm-openai runs as root.
- **A default-deny NetworkPolicy per VllmService (#70).** Ingress is TCP 8000
  only, from the model's client pods in the same namespace or from the
  metrics namespace (`networkPolicy.metricsNamespace`, default `monitoring`).

### Added

- **An objective and a budget in the VllmService spec (#73).** Optional
  `spec.objective` {ttftSeconds, percentile} and `spec.budget` {eurPerMonth},
  bounded in the CRD schema; unset, the platform-wide ADR-0013 objective
  applies and existing manifests stay valid.

- **The cost of a run per million generated tokens (ADR-0025).**
  `hack/loadgen/cost.py` prices one loadgen run at a declared hourly rate,
  printed with every figure, by the rules of inferscope ADR-015: the run's
  window, idle time paid and shown apart, generated tokens of served
  requests only, no figure for none. On B-005 at 0.793 EUR/h, one L4
  within its objectives costs 4.38 to 8.07 EUR per million generated
  tokens; the overload costs 1.16 and misses them.

- **A replica the operator asks for and cannot see alerts (ADR-0023).**
  `vcso_vllmservice_phase` and the new `vcso_vllmservice_desired_replicas`
  are read from the controller's cache on each scrape, so a deleted
  VllmService leaves no series; `VllmServiceReplicasMissing` fires when
  replicas are asked for and no `up` series exists for 30 minutes, longer
  than the cold start measured on one L4. promtool tests it on the stack's
  labels and must fail without it.
- SLO burn-rate alerts on the time to first token (ADR-0021): `deploy/monitoring/slo-rules.yaml`, recording the share of first tokens over 1 s on 5 m, 30 m, 1 h and 6 h, and alerting on 14.4 times the 5% budget over 1 h and 5 m and on 6 times over 6 h and 30 m, with a target-down alert and `docs/runbooks/ttft-burn-rate.md`. promtool tests the logic in CI, and must fail on a wrong bucket edge; the scale-out job loads the rules and requires a ratio on the simulator's series after its load.
- **The time per output token is an objective per GPU class (ADR-0020).**
  For one L4 running Qwen2.5-7B-Instruct in bf16 on vLLM v0.11.0 it is at
  most 100 ms, in `hack/loadgen/slo-l4-qwen7b-bf16.json`: under the 137 ms a
  token of a reader at 320 words a minute, the requirement of ADR-0013,
  whose 50 ms no load meets on that GPU (floor about 64 ms).
  `test_slo_files.py` keeps every other objective equal to `slo.json`.
- **The time to first token of a prompt over 2048 tokens is at most 2000 ms
  on one L4 (ADR-0022).** A prompt of about 4080 tokens takes 1136 to
  1174 ms alone on that GPU, so 1 s held no load there. `slo_check.py`
  reads `ttft_long_above_tokens` and `ttft_long_ms` per request, one 95%
  share over all; `slo.json` has neither and is judged as before. One
  replica meets the L4 objectives at 0.229 req/s of the profile and misses
  the TPOT at 0.408.

### Changed

- **The CI simulator runs at the speed of one L4, and the pre-stop sleep is
  110 s (ADR-0024).** `hack/rehearsal/Dockerfile.sim` takes its prefill,
  inter-token latency, load factor and 256 slots from B-005. At that speed
  the 30 s sleep of ADR-0019 cut 3 of 4 probe streams in a drain on kind;
  110 s, about twice the longest response measured on the L4 (53.7 s), cut
  none. The fault probe asks 589 tokens, the drain waits 240 s, and
  `sim-load` and `fault-run.sh` judge against `slo-l4-qwen7b-bf16.json`.
  The simulator reproduces the L4's medians, not its tails: it is not a
  capacity model of the L4.

- The gke-l4 CHECKLIST checks that GKE's managed collection for Prometheus stays off (gke-llm-inference-platform PR #11): phase 4 saves the pods of gmp-system and passes only with no collector pod, and phase 5 requires the real bill to have no line for Prometheus Samples Ingested, for which B-005 paid 0.067520 EUR.
- The gke-l4 CHECKLIST repeats the deliberate overload of phase 3b, one run at a time, up to 8, until the fast-burn email has come, and starts the destroy no sooner than 10 min after the last run: on 2026-10-27 four runs carried the 1 h window past 0.72 only after the destroy had started.
- CI runs kind v0.33.0 with kindest/node:v1.36.4, the Kubernetes patch the GKE REGULAR channel defaulted to on 2026-10-25. The image checks of the chart job resolve the pod's imageID on the node to its config digest (hack/ci/pod-image-config.sh): containerd 2 reports the repo digest it made on import.
- CI runs on ubuntu-24.04 instead of ubuntu-latest, and every action is pinned by commit sha with its release in a comment (checkout v7.0.1 as in capstone-iac, cache v6.1.0, upload-artifact v7.0.2, kind-action v1.15.1, the Docker actions at their latest majors), all on the node24 runtime. The toolchain pin check now asks for one rust-toolchain sha commented with the channel.
- **Profile prompts are `context_tokens` long in real model tokens.** The
  NATO vocabulary was 1.72 Qwen2.5 tokens a word, so a GPU served prompts
  1.5 to 2.1 times the profile; 46 English words are one token each for
  Qwen2.5 and for the simulator, checked by `test_loadgen_tokens.py`
  against a pinned tokenizer. The pinned sequences change: keep 0.025
  seed 42 is `6c10349917a6`, keep 0.1 seed 42 `b5b7fff2f0fe`.

### Fixed

- README: the unit test count read 84 (61 lib, 10 operator binary); cargo test
  passes 94 (67 lib, 8 reporter, 14 operator binary, 5 property tests).
- chart/values.yaml: the image comments said ArgoCD Image Updater manages the
  image; it does only where argocd/imageupdater.yaml is deployed, which the
  GKE platform does not do (it pins a chart tag).
- README, Testing & CI: the sim-load job was described against `slo.json`
  (TPOT 50 ms); since ADR-0024 both runs are judged against
  `slo-l4-qwen7b-bf16.json`, asserted at keep 0.025 and reported at keep 0.1.

## [0.6.0] — 2026-10-23

The release in which the operator runs under a realistic load and through
faults. A fleet scales from one replica to N through the HPA and KEDA and
wakes from zero through the KEDA HTTP add-on (ADR-0014, ADR-0015); every
reconcile has a 30 s limit (ADR-0016); a cordoned node moves its replicas
like a preemption notice (ADR-0017); a fleet spreads across nodes before
warmth, and the Spread and BinPack strategies are removed (ADR-0018); a pod
leaves the Service 30 s before it stops serving, so a drain or a notice no
longer cuts a response in flight (ADR-0019). The load profile, the SLOs and
the faults that measure this run in CI on kind with the llm-d simulator
(ADR-0012, ADR-0013); none of it has run on a GPU.

### Added

- **Faults under load run in CI (ADR-0019).** A `faults-under-load` job
  serves the within-capacity replay through one NodePort over a fleet of
  two replicas on two workers, with a probe of four long streams across
  each fault, and runs a cordon and drain and a preemption notice on the
  node of one replica. It fails if a probe stream fails, if none is open
  at the fault, or if the replay is not the pinned one.
  `hack/loadgen/slo_check.py` gains `--client-only`, and its first tests.

- **The preemption path runs in CI.** A `preemption` job creates a kind
  cluster with two workers (`.github/kind/two-workers.yaml`), places a
  replica on the worker whose NodeState is Warm, signals a preemption
  notice there, and asserts that the replica moves to the Cold one: the
  placement and the child's pin change, the fleet is Ready again, and one
  child pod runs on the new node. It also asserts that the child's
  Deployment carries `maxSurge: 1` and `maxUnavailable: 0`, the strategy
  that keeps the old pod until the new one is available. The `e2e` job runs
  on one node and could not reach this path.

- **The reporter runs in CI.** The `e2e` job no longer writes the
  NodeState by hand: it starts the reporter with its synthetic source
  (`hack/e2e-reporter.sh`), which creates the NodeState and writes its
  status, and the job asserts that the reporter's next report leaves the
  warmth it writes in place. The `chart-install` job turns on the reporter
  DaemonSet with `reporter.synthetic` and a signal through
  `reporter.extraEnv`, and asserts that it reports from the image built in
  the job, through the chart's own ServiceAccount and Role.

- **KEDA scale-to-zero runs in CI.** A `keda` job installs KEDA 2.21.0
  from its chart, pinned by SHA-256, with its three images pinned by
  digest, applies `deploy/examples/keda`, and asserts that an idle queue
  takes `ci-fleet` to `spec.replicas: 0` with no child and that a waiting
  request brings it back to one Ready replica. The queue stub's nginx
  now comes from mirror.gcr.io by digest.

- **A fleet scales from 1 to N (ADR-0014).** The FleetService `scale`
  subresource now has a selector, `.status.selector`, set to
  `inference.michelecampi.dev/fleet=<name>`, so an HPA, and KEDA through
  it, can drive a fleet above one replica; until now the HPA refused a
  fleet with `InvalidSelector`. A `scale-out` job applies
  `deploy/examples/keda/scaledobject-scale-out.yaml`, a KEDA Prometheus
  trigger on the fleet's running plus waiting requests averaged over a
  minute, with a threshold of 1.3 per replica and a cap of 3; replays the
  10% trace profile through the fleet's Service; and asserts that the
  fleet reaches two replicas, never exceeds three, and serves from at
  least two pods. The objectives are reported, not asserted. The load
  generator's new `--force-close` opens one connection per request, so
  that the Service spreads requests across pods, and the run record says
  so in its `run_config`.

- **A fleet wakes from zero through the KEDA HTTP Add-on (ADR-0015).** A
  `scale-from-zero` job installs the add-on 0.16.0, its chart pinned by
  SHA-256 and its images by digest, with the interceptor fixed at three
  replicas (`hack/keda-http-install.sh`), and applies
  `deploy/examples/keda/scale-from-zero.yaml`: an `InterceptorRoute`
  that holds a request until a fleet replica is Ready, for at most 120 s
  and 16 requests per interceptor replica, and a ScaledObject from 0 to
  3 whose add-on trigger wakes the fleet and whose Prometheus trigger,
  ADR-0014's, scales it from 1 to N. The job starts the fleet at zero,
  replays the 10% trace profile through the interceptor, and asserts
  that a replica became Ready, that no request was rejected (503) or
  held past readiness (504), and that at least 99.5% were served
  (`hack/scale-from-zero/coldstart.py`); then, with no load, that the
  fleet returns to zero 300 to 480 s after the last response with no
  pod left, and it reports the replica-seconds the fleet stayed up with
  nothing to serve (`hack/scale-from-zero/idle.py`). The objectives are
  reported, not asserted: from zero they miss, and ADR-0015 breaks the
  misses down. `slo_check.py --from-zero` subtracts the wait of the
  requests held before the first token from the client's sums before
  comparing them with the simulator's, and `hack/scale-out/measure.sh`
  takes `OUT`, `HPA` and `FROM_ZERO` from the job.
- **The sim-load job records the cluster and the operator when it
  fails.** On the first attempt of 546fe53 the Ready wait timed out
  after 180 s, and `operator.log` held one reconcile that never
  finished; the client's read timeout is 295 s. On failure the job
  now prints the API server's `/readyz?verbose`, the VllmService,
  Deployment, Service and pods with their `describe`, the events in
  time order, and the operator's `vcso_` metrics. Every call is
  bounded, since the API server may be what does not answer.

### Changed

- **A fleet spreads across nodes before warmth (ADR-0018).** Every
  placement ordering now ranks first the replicas of the same fleet
  already on a node, fewer first, so a fleet shares a node only when no
  other eligible node is left. Before, warmth came first, and with one
  Warm node every replica landed there. The second replica can start on
  a colder node.

- **`Spread` and `BinPack` are removed from `placement.strategy`.** They
  were accepted and ordered like `WarmthFirst`. The CRD now refuses them.
  A fleet stored with either is not placed or moved, keeps its replicas
  running, and says why in `status.message`; the other fleets reconcile.

- **Build images come from mirror.gcr.io.** A Docker Hub outage could stop the
  release build before the Dockerfile ran: the BuildKit builder, the
  Dockerfile frontend and the Rust base image all came from Docker Hub. They
  now come from mirror.gcr.io, Google's cache of Docker Hub, which served the
  same digests for all three when this was checked. The frontend and the Rust
  base, which decide what the image contains, are pinned by digest, so a
  stale mirror fails the build instead of changing it. A CI step fails if
  any of the three stops coming from the mirror, or if the frontend or the
  base loses its digest.

- **The simulator load test replays a production trace.** The `sim-load`
  job drove 30 seconds of closed-loop load at a fixed concurrency of four,
  with prompts of one length and responses capped at 64 tokens. It now
  replays, open-loop, a seeded 10% sample of the busiest five minutes of
  the Azure LLM inference trace 2023 (conversation service, CC-BY-4.0):
  each request leaves at its time in the trace with the trace's prompt and
  response lengths (`hack/loadgen/profiles/azure-conv-2023-peak.csv`,
  rebuilt by `hack/loadgen/build_profile.py`). The job fails if the
  replayed sequence is not the one pinned in the workflow, if any request
  is not answered with 200 or is served a token count other than the
  profile's, or if a request leaves more than 250 ms after its time.
  Latency is recorded and not asserted. The simulator now admits 16,384
  tokens per request. See ADR-0012.

- **The simulator load test asserts service level objectives (ADR-0013).**
  `sim-load` replays the trace profile twice. At 2.5% it asserts, from
  `hack/loadgen/slo.json`, a time to first token of at most 1 s and a time
  per output token of at most 50 ms for 95% of requests, and 99.5% of
  requests served; one replica of the simulator met them up to about 0.4
  requests per second. At 10% it overloads the replica and reports the
  objectives, missed, with the error budget consumed. Both runs check the
  load generator's mean latencies against the ones the simulator measures,
  within 25 ms. The checks run in `hack/loadgen/slo_check.py`.

- **A fleet's pods carry the fleet's label.** A fleet's children already
  carried `inference.michelecampi.dev/fleet`; their pods now carry it
  too, in the pod template only, so the Deployment's selector, which is
  immutable, does not change. A standalone `VllmService` keeps its pod
  template as it was.

- **One KEDA install for all three jobs.** The `keda`, `scale-out` and
  `scale-from-zero` jobs install KEDA through the same script,
  `hack/keda-install.sh`.

### Fixed

- **A fault no longer cuts the responses in flight (ADR-0019).** A drain
  or a move sent SIGTERM to a pod still serving streams, and the
  simulator stops within 0.3 s. Every child pod now sleeps 30 s in a
  preStop hook first, out of the Service, and its grace is 120 s with a
  GPU and 40 s without one. Measured on kind: 3 and 2 cut streams before,
  0 after.

- **A drained node no longer strands its replicas.** A cordon now
  moves a fleet's placements off the node as a preemption notice does,
  under the same cap and drain-and-hold; the Nodes are read on every
  reconcile, and a cordoned node is never a candidate. Before, after a
  `kubectl drain` the child pod stayed Pending, pinned to the cordoned
  node. The `preemption` job now cordons and drains a worker
  (ADR-0017, amending ADR-0005 decision 1).
- **A reconcile no longer stalls for the client's read timeout.**
  Every reconcile of both controllers now fails after 30 s, is
  counted under `timeout` in `vcso_reconcile_failures_total` and
  is requeued. On the first attempt of 546fe53 one reconcile
  waited on the API server past the job's 180 s, while kube-client
  2.0.1 would have given up only at 295 s. In CI the slowest
  reconcile took 204 ms (ADR-0016).
- **The scale-from-zero job no longer races KEDA before the
  replay.** It waited for the HPA's `ScalingActive`, which is `False`
  once KEDA has taken the idle fleet to zero, and KEDA may do that as
  soon as the ScaledObject exists (ADR-0015, fact 4). On the push of
  546fe53 to main it did, in the second the HPA was created, and the
  job failed after 120 s. The job now waits for `AbleToScale`, which
  holds at zero.

### Upgrading from 0.5.0

Apply the CRDs before `helm upgrade`, with the commands given for 0.5.0
below and this release's tag. With the 0.5.0 CRDs left in place, the
FleetService `scale` subresource has no `labelSelectorPath`, and the HPA
keeps refusing a fleet with `InvalidSelector`.

Every fleet child rolls out once, because its pod template gains the
fleet label. The rollout surges first (`maxSurge: 1`,
`maxUnavailable: 0`) and the new pod is pinned to the old one's node, so
on a node with no spare GPU the new pod stays Pending while the old one
keeps serving, and the rollout completes only once a GPU is free there.
This follows from the strategy and the pin; no GPU node has run it.

Before the upgrade, list the fleets that set a removed strategy:

```
kubectl get fleetservice -A -o jsonpath='{range .items[*]}{.metadata.namespace}/{.metadata.name} {.spec.placement.strategy}{"\n"}{end}' | grep -E ' (Spread|BinPack)$'
```

Set them to `WarmthFirst`, which is what they got, or `EfficiencyAware`.
One left behind is not managed until it is changed, and recovers when
it is (ADR-0018, rehearsed on kind). Replicas already sharing a node
stay there: the new ordering applies to the next placement.

The same rollout gives every child pod the preStop sleep and the grace
(ADR-0019): from 0.5.0 both changes reach the pod template together. From then on a pod that leaves,
for a drain, a move, a scale-in or a scale to zero, takes 30 s longer to
go; a fleet scaled to zero frees its node 30 s later.

Rehearsed on kind, 2026-10-23: a v0.5.0 install made with that tag's
chart and its public 0.5.0 image, running `ci-placeholder` and the
`ci-fleet` example given a `nodePool.selector` on the kind node's
hostname (with the chart's defaults no reporter runs, so a fleet needs a
selector, ADR-0011); then this release's CRDs applied and `helm upgrade`
with its chart and the 0.6.0 image built locally and loaded into kind.
The operator pod ran that image (imageID equal to its config digest).
Both pods came back Ready with the 30 s preStop sleep and a 40 s grace,
the child's pod with the fleet label it lacked under 0.5.0; the fleet's
scale subresource returned the selector
`inference.michelecampi.dev/fleet=ci-fleet`; the operator logged no
ERROR line and no failed reconcile. The HPA refusing a fleet under the
0.5.0 CRDs is what ADR-0014 observed, not part of this rehearsal; the
0.5.0 CRD's scale subresource has no `labelSelectorPath`.

## [0.5.0] — 2026-10-10

The release in which a FleetService that sets `nodePool.selector` works on
a chart installed with its defaults. Its candidates were the NodeStates,
which only the reporter creates and the chart leaves off, and the warmth it
ranked on was either set by hand or the Cold a NodeState defaults to.
ADR-0011 makes `nodePool.selector`, when set, define the
candidates from the cluster's Nodes, derives warmth from the VllmServices
the cluster runs, keeps warmth out of the eligibility of a replacement after
a preemption notice, and has a fleet with no candidate say why in its
status. `nodePool.selector` itself, in the schema since the fleet CRDs
shipped in 0.3.0, was never read before this release.

### Upgrading from 0.4.0

Apply the CRDs before `helm upgrade`. Helm installs the CRDs in a chart's
`crds/` directory but does not upgrade them, and 0.5.0 changes the
FleetService schema: a `status.message` field, a Message column, and status
fields that are no longer required. With the 0.4.0 schema left in place, a
fleet with no candidate cannot write its status: the API server answers 422,
`[status.activeReschedules: Required value, status.readyReplicas: Required
value]`, and that fleet's reconcile fails.

```bash
git clone --branch v0.5.0 --depth 1 https://github.com/MicheleCampi/vllm-coldstart-operator
kubectl apply -f ./vllm-coldstart-operator/chart/crds/crd.yaml
helm upgrade vcso ./vllm-coldstart-operator/chart --namespace vllm-system --wait
```

`kubectl apply` warns that each CRD lacks the
`kubectl.kubernetes.io/last-applied-configuration` annotation, because Helm
created them, and adds it; the CRDs are configured all the same.

### Added

- **Printer columns on all three CRDs.** `kubectl get` showed only NAME and
  AGE. VllmService now shows PHASE, MODEL and AGE (MESSAGE with `-o wide`),
  FleetService PHASE, DESIRED, READY, WARMING and AGE, and NodeState WARMTH,
  GPU, SERVICES and AGE. CI asserts the values in the chart-install and e2e
  jobs, since a wrong jsonPath leaves a column empty without an error.
- **Chart install in CI.** A `chart-install` job builds the operator image,
  loads it into kind, installs the chart with its defaults, waits for the
  example VllmService to be Ready, and checks that the operator pod runs the
  image built in that job. Ready alone is not enough: without the load, the
  node pulls the published image with the same tag and the example still
  becomes Ready.
- **A FleetService with no candidate node says so in its status (ADR-0011
  D4).** It returned before writing any status, so its PHASE stayed empty
  and only the operator log explained why. It now writes a `message`, shown
  by `kubectl get -o wide`, plus a first phase for a fleet that has none; the
  next full status write clears the message. The status fields are now
  optional in the schema, with defaults, so that partial write can be read
  back.

### Changed

- **`rust-version` is 1.95, the toolchain CI and the Dockerfile use.** It
  said 1.83 and the README said MSRV 1.85; neither builds this lockfile.
  Cargo 1.83 stops on a dependency that needs the 2024 edition, and with
  1.85 cargo refuses `home@0.5.12`, which requires rustc 1.88. The
  toolchain check in CI now covers `rust-version` too.
- **The Helm release used by CI is declared once**, with its SHA-256, in the
  workflow `env`.
- **A preemption replacement may go to a node that is Cold for the fleet's
  model (ADR-0011 D2).** `select_replacement_node` dropped Cold survivors,
  so with no Warm or Warming node left the replica drained and held. Warmth
  now only orders the survivors; eligibility is the caller's filters
  (preemption notice, GPU capacity, node pool selector and, with a
  selector, a Node not marked unschedulable), and drain-and-hold remains
  for a replica they leave no target for. A Cold node starts slower:
  without a weights cache, minutes rather than 57 s. The kind rehearsal seeds
  its control plane Cold, which kept it out of replacement; it is now a
  possible target, ranked last.
- **Warmth is derived from the VllmServices the cluster runs (ADR-0011
  D1).** For a fleet of model M, a node reads Warm when a Ready VllmService
  of M is pinned to it, Warming when one is Warming, and Cold otherwise. The
  fleet's own children do not count: they already count as load, and as
  warmth they would pull every new replica onto the node the fleet already
  uses. The planner ranks on the warmer of that and NodeState warmth, so
  runs that seed warmth by hand rank as before, and `decidedOn.warmth`
  records the combined value. If the VllmServices cannot be listed, that
  reconcile ranks on NodeState warmth alone.
- **With `nodePool.selector` set, the candidates are the Nodes it admits
  (ADR-0011 D3).** They were the NodeStates with a status, which only the
  reporter creates, so a fleet on a chart with its defaults placed nothing.
  A selected Node without a NodeState is now a candidate with every measured
  signal absent; Nodes marked unschedulable (`kubectl cordon`) are not, and
  taints are left to the scheduler. A fleet whose selector admits no
  schedulable Node places nothing and says so in its status. Without a
  selector the candidates are the NodeStates, as before.

### Fixed

- **`nodePool.selector` restricts where a fleet places.** The CRD accepted
  it and described it as the node pool the fleet may place onto, but the
  controller never read it, so fleets placed regardless of it. New
  placements and replacements now go only to nodes carrying every listed
  label, with a Pod's nodeSelector semantics; existing placements are not
  moved. While a selector is set, a node whose labels cannot be read is not
  admitted: the opposite of the GPU capacity filter, which keeps such a
  node, because here the error would place a replica where it was
  excluded. A fleet that no node admits stays Placing, and the operator logs
  the selector. A fleet whose selector no node satisfies, which placed
  until now, stops placing new replicas. `spotPolicy` remains
  unimplemented, and the schema now says so.
- **A node with two NodeStates is one candidate.** NodeState is namespaced,
  so the reporter's and a hand-made one can share a name, and both became
  candidates: the planner counted that node twice. The one in the
  lexicographically first namespace that has a status now lends its
  signals, whatever order they are listed in; a preemption notice on either
  still counts.

## [0.4.0] — 2026-10-08

The first fleet-layer release whose chart installs the binary it
describes. The v0.3.0 chart shipped the FleetService and NodeState CRDs
but defaulted to the
0.2.1 image, which has neither the fleet controller nor the reporter. CI
now fails on that mismatch, and the release workflow will not publish an
image whose tag disagrees with the crate and the chart. Between v0.3.0 and
this tag the fleet layer gained its autoscaling surface (ADR-0009) and a
placement record that says what each decision was based on (ADR-0008).

### Upgrade notes

- **Apply the CRDs before `helm upgrade`.** Helm installs `crds/` on the
  first install and never updates it, so an upgrade from 0.3.0 keeps the
  0.3.0 schema. Apply `chart/crds/crd.yaml` from this tag first, for
  example with `kubectl apply -f chart/crds/crd.yaml`, the command the CI
  end-to-end job runs on the identical `deploy/crd.yaml`. The 0.4.0 schema
  only adds fields.
- **The default image now follows the chart's `appVersion`** (see Changed).
  Installs that set `image.tag` or `image.spec` are unaffected.

### Added

- **Scale subresource on FleetService** (`.spec.replicas` to
  `.status.replicas`), so an external autoscaler can drive the fleet, and
  `status.warmingReplicas` for placements that exist but are not serving
  yet (ADR-0009 D1, D3). KEDA can move a fleet between 0 and 1 replicas;
  scaling from 1 to N through the HPA is not supported (see
  `deploy/examples/keda`).
- **Demand signals on NodeState**: `requestsWaiting` and `requestsRunning`,
  summed by the reporter from vLLM's `num_requests_waiting` and
  `num_requests_running` (ADR-0009 D2).
- **`decidedOn` on each placement**: the strategy and the signal values the
  planner ranked on when it chose the node (ADR-0008 D1).
- **Signal age.** `kvCacheHitRateObservedAt` and `tokensPerJouleObservedAt`
  record when a value was measured, and `placement.signalMaxAgeSeconds`
  makes an older signal rank as never observed (ADR-0008 D2).
- **Release-consistency checks.** CI fails when `Cargo.toml`, the chart
  `version` and the chart `appVersion` disagree, when the chart rendered
  with its defaults and the reporter enabled produces any image other than
  `repository:appVersion` for the operator and the reporter, or when the
  workflow toolchain refs or the Dockerfile builder drift from
  `rust-toolchain.toml`. The release workflow refuses to publish an image
  under a tag that does not match `Cargo.toml` and the chart.

### Changed

- **EfficiencyAware ranks tokens/joule above KV-cache hit rate** (ADR-0008
  D4; ADR-0007 D3 had cache first).
- **Scale-down waits, scale-up does not.** Placements beyond `spec.replicas`
  are removed after `stableReconcilesRequired` consecutive reconciles
  (ADR-0009 D4).
- **Allocatable GPUs are a placement precondition.** A node without enough
  `nvidia.com/gpu` is not a candidate; a node whose capacity cannot be read
  is kept (ADR-0008 D3).
- **The chart's default image now follows `appVersion`.** `image.tag` is
  empty by default and the image helper falls back to the chart's
  `appVersion`; a `tag` or `spec` that you set still takes precedence. At
  v0.3.0, and on main until this change, the default was `0.2.1`: a chart
  installed at either ref runs an operator without the fleet controller or
  the reporter, against CRDs that declare FleetService and NodeState.
- **The Rust toolchain is pinned to 1.95** in `rust-toolchain.toml`, the
  version the Dockerfile builder already used. CI had installed `stable`,
  so its verdict depended on the day it ran: the same source passes clippy
  on 1.95.0 and fails on 1.99.0 (`double_must_use` on code generated by
  `async_trait`).

### Fixed

- **No tokens/joule for a GPU that did no work.** A reporting round with
  energy but no generated tokens published 0.0, which ranked an idle node
  last; the signal is now absent instead.
- **The committed CRDs match the types again.** Both copies were three
  fields behind (`signalMaxAgeSeconds` and the two `ObservedAt` fields) and
  the API server rejected them; CI now diffs both against the generator.
- **The agentic-kv efficiency figure in ADR-0006, ADR-0007 and the GIE
  study note.** It was cited as -69.2% tokens/joule; the experiment reports
  +69.2% for H2 over H0, which is -40.9% read from H2 toward H0. Each
  passage now gives both values and the direction.

## [0.3.0] — 2026-07-26

The fleet layer. v0.2.1 tagged a single-service operator on managed GPU
clusters and nothing more: the FleetService CRD, the placement strategies,
the per-node reporter, and every GPU number the README quotes landed on
main afterwards and were never carried by a tag. This release exists so
that the claims in the README are verifiable at a released ref rather than
at a moving branch. The crate version also rejoins reality here — it had
stayed at 0.1.0 across both 0.2.x tags.

### Added

- **FleetService CRD and fleet-level orchestration.** Placement of vLLM
  services across GPU nodes, with warmth as the first placement signal: a
  node with the model already cached locally recovers in about a minute, a
  cold one in several.
- **Spot-preemption handling, make-before-break (ADR-0005).** On a
  preemption notice the operator surges a replacement onto the warmest
  surviving node, waits for Ready, and only then drains the doomed pod,
  with a hysteresis cap against thundering herds. Validated on a real
  3-node A10 fleet under closed-loop load, 3 repetitions: zero errors on
  the unaffected service in every window of every rep, replacement Ready
  in 57 s, maximum service gap 2.3 s. Notice injection is disclosed as
  the simulation boundary. Evidence in `hack/gpu-session/runs/2026-07-04`.
- **EfficiencyAware placement strategy (ADR-0007).** Nodes ranked on
  energy and cache signals rather than warmth alone, threaded through both
  decision points (initial placement and replacement selection).
- **Per-node reporter DaemonSet.** Samples NVML energy and utilization,
  scrapes vLLM prefix-cache counters, and joins the two into
  tokens-per-joule on the same reporting round, publishing to a NodeState
  status the planner reads. Disjoint field ownership via merge-patch.
- **Apache-2.0 LICENSE**, which the repository had been published without.

### Changed

- **Placement signals are `Option`, not zero-defaulted.** Absence and
  idleness are different states; a serde default of 0.0 silently biased
  the comparators toward "idle node". The type system now prevents a real
  source from fabricating zeros.
- **Chart:** reporter DaemonSet (opt-in), namespaced least-privilege Role,
  operator ClusterRole realigned to the fleet, `image.spec` wired into the
  template helper instead of being documented but never read.
- Single-reconciler rollout pinned (`strategy: Recreate`).

### Known limits

- The level-3 GPU session (8 reps, ABBA+BAAB, 3×A10) validated the
  **mechanism**: signals populated from real hardware on every node, the
  two strategies diverging deterministically at both decision points.
  It did **not** answer whether efficiency-aware placement improves fleet
  hit-rate or tokens-per-joule — the load generator drives a fixed
  endpoint and nothing routes traffic to a service just placed, so both
  arms measure the same node. The near-zero deltas are recorded in the
  experiment design as a topology limit, not published as a verdict.
- CRDs are `v1alpha1`. No compatibility guarantee across minor versions.

## [0.2.1] — 2026-06-14

`LD_LIBRARY_PATH` fix for GPU pods on managed clusters. Chart bumped to
0.2.1; the crate version was left at 0.1.0.

## [0.2.0] — 2026-06-13

Real vLLM serving on managed GPU clusters. Single-service scope: no fleet
CRD, no placement strategies, no energy or cache signals.

## [0.1.0] — 2026-06-12

Helm chart and ArgoCD GitOps with Image Updater on semver release tags.
Cold start as a first-class lifecycle signal for a single vLLM service.
