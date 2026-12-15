# vllm-coldstart-operator

[![ci](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/workflows/ci.yml/badge.svg)](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/workflows/ci.yml) [![release-image](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/workflows/release-image.yml/badge.svg)](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/workflows/release-image.yml) [![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/MicheleCampi/vllm-coldstart-operator/badge)](https://scorecard.dev/viewer/?uri=github.com/MicheleCampi/vllm-coldstart-operator)

A Kubernetes operator, written in Rust with [kube-rs](https://kube.rs/), that manages vLLM inference workloads and treats **cold start as a first-class signal** — first for single-service lifecycle, now as the basis for **GPU fleet orchestration under spot preemption**, validated with measured data on real GPUs.

Kubernetes decides a pod is ready when its process is up. For an LLM inference server that is the wrong moment: the process is alive, but it still has to load weights and warm up before it can serve a token. This operator models that gap explicitly, and uses it to make placement and rescheduling decisions: a warm node with the model in cache is a fundamentally better reschedule target than a cold one, and the difference is measured in minutes of service degradation.

The operator is the operational half of a pair of tools:

- [vllm-coldstart-probe](https://github.com/MicheleCampi/vllm-coldstart-probe) — an eBPF profiler that traces vLLM's syscalls and libcuda calls during cold start (it does not see the weight reads).
- **vllm-coldstart-operator** (this repo) — **acts** on that knowledge inside a cluster.

**Results at a glance**

- **Preemption without cascade** (3x A10, 3 reps): 0 errors on the unaffected
  service; replacement Ready in 57 s; max service gap 2.3 s
  ([details](#measured-results-preemption-without-cascade)).
- **Autoscaling that counts warming replicas** (kind, 4 pairs): peak 4 replicas
  against 27-28, 5.85x less allocation held, every request served in both arms
  ([details](#measured-results-autoscaling-that-counts-warming-replicas)).
- **Efficiency-aware placement, a negative result** (3x A10, 8 reps): +2.05%
  tokens/joule, 95% CI [-2.5%, +6.6%], below the +3% threshold fixed before the
  run ([details](#measured-results-efficiency-aware-placement-a-negative-result)).

## Measured results: preemption without cascade

The headline claim — a spot preemption on one node does not cascade to the rest of the fleet, and recovery is bounded — was validated on a real 3-node GPU fleet (3x NVIDIA A10, Lambda, k3s v1.36.2+k3s1, vLLM v0.23.0 digest-pinned, Qwen2.5-7B-Instruct) under closed-loop load, 3 repetitions:

| Metric | rep1 | rep2 | rep3 |
|---|---|---|---|
| Errors on unaffected service (all windows) | **0** | **0** | **0** |
| Replacement pod Ready (warm spare, model cached) | 57s | 57s | 57s |
| Old pod killed (after replacement Ready) | T+58s | T+59s | T+59s |
| Max service gap on moved service | 2.3s | 2.27s | 2.28s |
| Failed requests on moved service (per event) | 4 | 4 | 6 |

The recovery sequence is **make-before-break**: on a preemption notice the operator surges a replacement onto the warmest surviving node, waits for it to become Ready (weights load from a local `modelCacheHostPath` cache, not the HF CDN — that is the difference between 57s and several minutes), and only then drains the preempted node. Decision latency from notice to reschedule action is sub-2s.

Full evidence — per-request JSONL, operator logs, Kubernetes events, resource snapshots, provenance (driver, digests, model snapshot hash) — is committed under [`hack/gpu-session/runs/2026-07-04/`](hack/gpu-session/runs/2026-07-04/), including per-rep `timeline.png` plots.

**Disclosed boundary:** the preemption *notice* was injected via a `NodeState` status patch; detecting the cloud provider's real notice (e.g. the metadata endpoint) is out of scope for this validation. What is measured is everything downstream of the notice: decision, surge, drain, and service continuity.

Method note: the entire preemption mechanic was first validated on a zero-cost kind rehearsal harness ([`hack/rehearsal/`](hack/rehearsal/)); the GPU session then reproduced it on real hardware, three Lambda A10 instances at $1.29/h each ([provenance](hack/gpu-session/runs/2026-07-04/PROVENANCE-session.txt)).

## Measured results: autoscaling that counts warming replicas

A replica that is warming is capacity that has been paid for and has not
arrived yet. An autoscaler that reads only ready replicas cannot see it, so it
re-requests the same capacity on every tick for the whole warm-up.

`FleetService` publishes `status.warmingReplicas` alongside `status.replicas`
and exposes the `scale` subresource, so the consumer of that number does the
subtracting ([ADR-0009](docs/adr/0009-replicas-follow-demand.md)). To
find out whether publishing it changes anything, two arms of one instrumented
consumer were run against the same workload: one counting ready replicas
only, one counting ready plus warming.

Four pairs on kind, 3 workers, a 60 s synthetic warm-up, demand stepping x4
at t=120 s, each pair replaying one frozen trace whose hash was checked
identical in both arms, order alternated NW/WN
([evidence](hack/adr0009-d5-experiment/runs), [design and
results](hack/adr0009-d5-experiment/DESIGN.md)):

| | ready-only | ready + warming |
|---|---|---|
| peak replicas | 27, 28, 28, 28 | 4, 4, 4, 4 |
| replica-seconds held | 12,364 | 2,113 |
| requests served per replica-second | 0.330 | 1.931 |
| requests served / failed | 4080 / 0 | 4080 / 0 |

Peak allocation falls 85.6% (bootstrap 95% CI [85.3%, 85.7%]) and held
allocation falls 5.85x, with 10,252 replica-seconds per run that no request
used. The replica-second ratio is the smaller figure and the one to quote:
peak flatters the result, since the ready-only arm also spends the pre-step
part of each run at low counts. Both arms served every request with no
failures, so the excess buys nothing.

Two limits stated with the number. The confidence interval is narrow because
the warming-aware arm sits at exactly 4 in every rep, so it describes the
reproducibility of the mechanism more than the uncertainty of the effect. And
the effect is quoted at the consumer's 5 s tick: the ready-only peak is a
function of how many ticks fit inside a warm-up window, falling to 22, 16 and
13 at 10, 15 and 20 s ticks. The mechanism is the claim; the percentage is
the claim at one tick and one warm-up time.

The consumer is instrumentation, not a product — not an HPA, not a KEDA
scaler, and its capacity model is a constant. What is measured is the value
of the information the operator publishes, not the quality of any particular
autoscaler.

## Measured results: efficiency-aware placement, a negative result

`EfficiencyAware` ranks nodes by tokens/joule and KV-cache hit-rate inside
warmth classes ([ADR-0007](docs/adr/0007-efficiency-aware-closed-loop-placement.md)).
On 3x A10, 8 reps: **10.384 tokens/joule against WarmthFirst's 10.175, +2.05%,
95% CI [-2.5%, +6.6%], below the +3% threshold fixed before the run.** The full
account, phases A to C with their evidence, is in
[docs/efficiency-aware-placement.md](docs/efficiency-aware-placement.md).

## What it does

The operator manages two custom resources.

### `VllmService` — cold-start-aware single service

```yaml
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: qwen-7b
spec:
  model: "Qwen/Qwen2.5-7B-Instruct"
  replicas: 1
  warmupStrategy: Eager   # Eager | Graph
```

For each `VllmService`, the controller reconciles an owned Deployment via idempotent server-side apply (owner references make deletion garbage-collect everything), maps `warmupStrategy` to real vLLM configuration (`Eager` = faster cold start for scale-to-zero; `Graph` = CUDA graphs on, faster per-token decode but not always more throughput, see [BENCHMARKS](docs/BENCHMARKS.md) — the operational lever behind the probe's finding that CUDA graphs make cold start ~3x slower), and derives a cold-start-aware phase written to `/status`: `Pending` -> `Warming` (process up, not yet able to serve) -> `Ready` (warm and serving).

"Warm" is checked by a startup probe that sends a real completion before the pod can be Ready. By default it is one short request (16 tokens). `warmupRequests` gives it the shape of the service's traffic, so the first client after Ready is served like the next ones for that shape (ADR-0031; on kind the first 1087-token request went from about 2 x the steady time to first token to 1.0-1.1 x, at +8 s of time to Ready on an Intel AMX runner and +290 s on an AMD AVX2 one):

```yaml
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: qwen-0-5b-cpu
spec:
  model: Qwen/Qwen2.5-0.5B-Instruct
  gpu: 0
  cpu: "1"
  memory: 6Gi
  warmupRequests:
    - promptTokens: 1024   # the traffic's median prompt
      maxTokens: 128
      stream: true
```

A VllmService reads `Ready` only once its current spec serves (ADR-0034): while a new spec rolls out and the previous one still serves, the phase is `Updating`, with "rollout stuck (ProgressDeadlineExceeded)" when the Deployment gives up; `status.observedGeneration` says which spec the status describes. Next to the phase, `status.conditions` carries the standard `Ready`, `Reconciling` and `Stalled` (ADR-0035), so `kubectl wait --for=condition=Ready`, Flux or kpt read the service's health without knowing its phases; `spec.progressDeadlineSeconds` sets how soon a stuck rollout reads `Stalled`.

With `spec.runAsUser` the served pod runs as that user, never root, with a writable home for the engine's caches, so it is admitted where the namespace enforces the Pod Security Standard `restricted` (ADR-0036); a pod refused at admission reads on the service itself (`Stalled`, with the refusal in the message). CI proves both on kind, with the operator's own namespace enforcing `restricted` too.

With `spec.deviceClassName` the replica's GPUs come from Dynamic Resource Allocation (ADR-0037): the operator owns a ResourceClaimTemplate of that DeviceClass (`gpu.nvidia.com` for the NVIDIA DRA driver) and the server consumes its pod's claim instead of the `nvidia.com/gpu` limit. A GPU tainted as faulty (`DeviceTaintRule`, `NoExecute`) evicts only the pods that use it, and their replacements are allocated a healthy GPU. A pod the scheduler cannot place reads on the service (`pods unschedulable: ...`). CI proves claim, fault, no healthy device and repair on kind 1.37 with the Kubernetes DRA example driver.

Weights can be required to carry a signature (ADR-0033). With `modelSignature`, the pod copies the `s3://` location, checks the copy with [OpenSSF Model Signing](https://github.com/sigstore/model-transparency) against the expected signer (Sigstore keyless), and vLLM serves the verified copy, read only; a missing signature, another signer or any changed, added or removed file stops the pod before vLLM starts:

```yaml
apiVersion: inference.michelecampi.dev/v1alpha1
kind: VllmService
metadata:
  name: qwen-0-5b-cpu
spec:
  model: s3://models/qwen--qwen2.5-0.5b-instruct/7ae557604adf67be50417f59c2c2f167def9a775
  gpu: 0
  cpu: "1"
  memory: 6Gi
  modelSignature:
    # the workflow that staged and signed the weights
    identity: https://github.com/MicheleCampi/eks-llm-inference-platform/.github/workflows/models-stage.yml@refs/heads/main
    sizeLimit: 3Gi
```

### `FleetService` — multi-node orchestration under preemption

```yaml
apiVersion: inference.michelecampi.dev/v1alpha1
kind: FleetService
metadata:
  name: gpufleet
spec:
  model: Qwen/Qwen2.5-7B-Instruct
  replicas: 2
  hysteresis:
    maxConcurrentReschedules: 1
  template:
    image: vllm/vllm-openai@sha256:...   # digest-pinned
    gpu: 1
    healthPath: /health
    runtimeClassName: nvidia
    modelCacheHostPath: /opt/hf-cache    # weights from local disk on reschedule
    extraArgs: ["--max-model-len", "4096", "--gpu-memory-utilization", "0.90"]
```

The fleet controller places child `VllmService`s across nodes using **warmth-first placement** (the candidates are the Nodes `nodePool.selector` admits when it is set, otherwise the nodes with a `NodeState`; a node's warmth for the fleet's model is derived from the `VllmService`s the cluster runs there, and a `NodeState` can raise it; the reporter DaemonSet writes the measured signals into `NodeState`, and the preemption notice is set by hand wherever it is set in this repo; see ADR-0011), reacts to preemption notices with the surge-first sequence measured above, caps concurrent reschedules (`hysteresis`) to prevent thundering herds, and falls back to `drain-and-hold` when no healthy target exists. Reconciliation reads its own child resources as the source of truth, which eliminates oscillation from stale external state.

## Architecture

```
src/lib.rs                 VllmService CRD, phase_for() lifecycle logic
src/main.rs                VllmService controller: reconcile, Deployment apply, status
src/fleet_types.rs         FleetService / NodeState CRDs, per-node phase machine
src/fleet_controller.rs    fleet reconcile: placement, preemption pass, surge/drain
src/fleet_placement.rs     warmth-first node selection (pure, unit-tested)
src/fleet_planning.rs      greedy initial placement planner (pure, unit-tested)
src/metrics.rs             Prometheus metrics
src/bin/crdgen.rs          emits CRD YAML
deploy/                    generated CRDs, examples
hack/rehearsal/            zero-cost kind harness: loadgen, analyze.py, run scripts
hack/gpu-session/          Lambda GPU session: bootstrap scripts, manifest, runs/
```

Built on kube-rs 5.x, k8s-openapi 0.29 (Kubernetes 1.36 API, the version of the EKS platform and of the kind node in CI), Rust edition 2021, built and tested with Rust 1.100 only: `rust-toolchain.toml` pins it, and CI checks that the workflows, the Dockerfile builder and `rust-version` in `Cargo.toml` agree with it. The fleet controller `.owns()` its children and `.watches()` `NodeState` resources namespace-wide with a reactive mapper, so both spec changes and node condition changes retrigger reconciliation. Design decisions are documented as ADRs in the repo.

## Install a release

From `v0.22.0` the chart is published to an OCI registry, signed and
attested by the release workflow that builds the image it pins by digest
(ADR-0032):

```bash
helm install vcso oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator \
  --version 0.28.0 --namespace vllm-system --create-namespace --wait
```

It installs the operator and its three CRDs, and no workload. The
[quickstart](docs/QUICKSTART.md) goes from an empty laptop to a completion
served by vLLM on CPU through the operator; CI runs its commands as written
([`quickstart.yml`](.github/workflows/quickstart.yml)). How to verify the
signature and the provenance of the chart and the image is in the same page.
The Kubernetes, Helm and vLLM versions tested together, and the upgrade from
the previous release, are in [COMPATIBILITY.md](docs/COMPATIBILITY.md)
([`compat.yml`](.github/workflows/compat.yml), on every chart change and
weekly).

To upgrade, apply the release's CRDs before `helm upgrade`, since Helm does
not update them; each release's steps are under "Upgrading" in
[CHANGELOG.md](CHANGELOG.md). Releases before `v0.22.0` are installed from
the `chart/` directory of their git tag.

For GPU serving, apply [`deploy/examples/qwen-7b.yaml`](deploy/examples/qwen-7b.yaml)
on a cluster with NVIDIA GPUs and the device plugin.

## Try it locally

Requires Docker, [kind](https://kind.sigs.k8s.io/), `kubectl`, and a Rust toolchain.

```bash
# 1. Create a local cluster
kind create cluster --name operator-dev

# 2. Install the CRDs
cargo run --bin crdgen > deploy/crd.yaml
kubectl apply -f deploy/crd.yaml

# 3. Run the operator (talks to the cluster via your kubeconfig)
cargo run --bin vllm-coldstart-operator

# 4. In another shell, create a VllmService and watch the lifecycle
kubectl apply -f deploy/examples/ci-placeholder.yaml
kubectl get vllmservice ci-placeholder -o jsonpath='{.status.phase}: {.status.message}'
# Pending -> ... -> Ready (a pause container: no GPU, no health endpoint;
# deploy/examples/qwen-7b.yaml needs a GPU node and stays Pending on kind)

# 5. Delete it and watch the Deployment garbage-collect
kubectl delete vllmservice ci-placeholder
kubectl get deployment ci-placeholder   # NotFound
```

The full preemption rehearsal (A/B/C topology, load, notice injection, analysis) runs on kind at zero cost: see [`hack/rehearsal/`](hack/rehearsal/).

## What is real and what is simulated

This section stays honest about boundaries, because the value is in what is actually exercised.

**Real and measured:** the control plane end-to-end (reconcile, server-side apply, GC, status machines), the fleet orchestration under preemption (measured on 3x A10 above), real vLLM serving with GPU scheduling (`runtimeClassName`, digest-pinned image, model cache on hostPath) — validated both on this fleet and on GKE with GPU node pools in a separate GitOps deployment. It also covers the per-node signal chain feeding `NodeState.status`: NVML energy and utilization plus vLLM prefix-cache scrape, joined into `tokensPerJoule` on the same reporting round, exercised in vivo on 3x A10 across 8 reps ([evidence](hack/gpu-session/adr0007-ea-experiment/runs/20260723T175747)).

**A measured bound, tested rather than published:** the cost campaign on this workload derived a packing bound — how many trajectories a replica could host if generating segments never contended. That is an upper bound under declared non-interference, so ADR-0010 tested it against a running engine instead of exporting it as a capacity figure, with the falsification criterion fixed nine days before the node was booted. Six arms on 1xA10: observed running count 1.2434 against a predicted 1.2639 at N=2, `BOUND SUPPORTED` unanimously ([evidence](hack/adr0010-evidence)). The anchor arm was a gate rather than a warm-up and cleared it first, at 0.61 against an exclusion threshold of 0.90. The raw series then narrowed the claim — the count is almost never 1, sitting at 2 for 62% of samples and at 0 for the rest — 1.2434 is 2 x 0.62, not a smoothed overlap — so the trajectories march in lockstep and share their idle time rather than interleaving it. The prediction holds; the mechanism behind it is not the one the design assumed, and the interleaving case remains unmeasured.

**Covered in CI, not just in a session:** the `e2e` job on kind exercises both CRDs — `VllmService` end to end, and `FleetService` through placement, child ownership, the hostname pin the planner chose, the scale subresource ADR-0009 introduces, the node pool selector, the warmth derived from what the cluster runs, the status message of a fleet with no candidate, and garbage collection. It also restarts the operator over a live child and asserts the child survives with the same UID *and* the same metadata generation: recreation would cycle every replica on every upgrade, and a generation bump on an unchanged spec would mean each restart is a rollout. Another job, on a kind cluster with two workers, places a replica on one, signals a preemption notice there, and asserts that the replica moves to the other, a node Cold for its model, and that the child's Deployment carries the `maxSurge: 1` / `maxUnavailable: 0` strategy the move relies on. A third job serves a `VllmService` from the llm-d inference simulator and drives load through the Service the operator creates, asserting that every request is answered; it says nothing about latency. A fourth needs no cluster: it validates `deploy/examples` and the manifests in this README against the CRDs. No GPU in any of them.

**Driven by a real autoscaler, within a stated perimeter:** ADR-0009 exposes the `scale` subresource so an external autoscaler can drive the fleet, and nothing had tried one until [KEDA did](deploy/examples/keda). It drives this fleet **to and from zero** — queue idle, children drained in about twenty seconds; queue non-empty, fleet back under ten — because those transitions are written straight to the subresource by KEDA's scale executor (`scaleClient.Scales(ns).Update`), no HPA involved. It also scales the fleet **from 1 to N**, and that path is the HPA's: since ADR-0014 the scale subresource carries a selector (`.status.selector`, `inference.michelecampi.dev/fleet=<name>`), and each child adds that label to its pods' template only, so the Deployment's immutable selector stays what it was, byte for byte. The `scale-out` CI job replays the ADR-0012 load at a tenth of its rows through the fleet's Service, with a KEDA trigger on the fleet's running plus waiting requests averaged over a minute and a cap of three replicas, and records how the fleet grows and what the SLOs saw ([ADR-0014](docs/adr/0014-a-fleet-selector-for-scaling-from-one-to-n.md)). It proves the control loop, not serving capacity: a replica there is the simulator, Ready seconds after the decision, which a vLLM engine on a GPU is not; scale-down is not measured; and the Service balances per connection, which on one run concentrated requests on one replica while the others had free slots. Scale-to-zero is the case this operator exists for: in eager mode, the operator's default, constructing the vLLM engine for a 7B model on an A10 with a cold page cache took 11.7 to 19.0 s ([vllm-coldstart-probe](https://github.com/MicheleCampi/vllm-coldstart-probe/blob/main/analysis/CAPTURES.md)), before the replica serves a request. The `keda` CI job repeats the round trip on every push, with KEDA 2.21.0 pinned: an idle queue takes the fleet to zero children, and a waiting request brings it back to one Ready replica.

**Simulated:** the preemption *notice* (status patch, as disclosed above). It is an input boundary: everything downstream of it is real. In the `sim-load` and `scale-out` CI jobs the engine is simulated too: the llm-d inference simulator, with latencies set in its image, stands in for vLLM, so those jobs prove the serving path through the operator's Service, and in `scale-out` the loop that scales it, not engine performance. Node warmth is not written by any component either: since ADR-0011 the planner derives it from the `VllmService`s the cluster runs, and a `NodeState` warmth set by hand can raise it. The level-3 session, before that, set every worker `Warm` on purpose, so that only the efficiency signals could decide (`hack/gpu-session/adr0007-ea-experiment/run_experiment.sh`). GPU utilization is what the level-3 session took from the reporter DaemonSet reading real hardware; earlier runs seeded it by hand, and that seeding survives only in the kind rehearsals under `hack/`, where it is deterministic by design. The CI jobs on kind run the reporter instead, with its synthetic source (`REPORTER_SYNTHETIC=1`), so the value reaches the `NodeState` through the reporter's own write path.

## Testing & CI

- **Unit tests** (138: 83 lib, 8 reporter, 42 operator binary, plus 5 property tests) on the pure decision logic: lifecycle derivation, warmth-first placement, planning, per-node phase machine, hysteresis behavior.
| CI job | What it asserts |
|---|---|
| lint, test, build | `fmt --check`, `clippy -D warnings`, the unit tests above, release build |
| kind lifecycle | CRDs installed, operator running, a `VllmService` through its full lifecycle, with bounded polling |
| chart | the image built in the job, installed with chart defaults; the example `VllmService` Ready on that image |
| preemption | two workers; a preemption notice moves a replica to the survivor (ADR-0005, ADR-0011 D2) |
| load replay | a production trace through the llm-d simulator: L4 SLOs asserted at 2.5%, reported at 10% (ADR-0012, ADR-0024) |
| manifests | `kubeconform -strict` on `deploy/examples` and every `yaml` block of this README, with a self-test |
| faults under load | faults injected under load on a multi-node kind cluster |
| KEDA 1 to N | KEDA scales a fleet from 1 to N replicas under load ([ADR-0014](docs/adr/0014-a-fleet-selector-for-scaling-from-one-to-n.md)) |
| KEDA to zero | KEDA scales a fleet to zero and back |
| KEDA HTTP add-on | KEDA wakes a fleet from zero through the HTTP add-on |

<details><summary>The first five jobs in full</summary>

- **End-to-end CI** ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) on every push: `fmt --check` + `clippy -D warnings` + tests + release build, plus an ephemeral kind cluster that installs the CRDs, runs the operator, applies a `VllmService`, and asserts the full lifecycle with bounded polling (convergence, not timing luck). A separate job builds the operator image, loads it into its own kind cluster, installs the chart with its defaults, waits for the example `VllmService` to be Ready, and checks that the operator pod runs the image built in that job rather than a published one with the same tag. Another runs on a kind cluster with two workers and asserts that a preemption notice moves a replica to the surviving worker (ADR-0005, ADR-0011 D2). A fourth serves a `VllmService` from the llm-d inference simulator (`hack/rehearsal/Dockerfile.sim`, base image pinned by digest) and replays, open-loop and through the operator's Service, seeded samples of the busiest five minutes of a public production trace (`hack/loadgen/loadgen.py --profile`, ADR-0012) twice: 2.5%, within the capacity measured for one replica, where it asserts the L4's service level objectives in `hack/loadgen/slo-l4-qwen7b-bf16.json` on the simulator calibrated to one L4 (time to first token at most 1 s, 2 s above 2048 prompt tokens, and time per output token at most 100 ms for 95% of requests, 99.5% served; ADR-0013, ADR-0020, ADR-0022, ADR-0024), and 10%, which overloads the replica on purpose: the calibrated simulator holds those objectives there and one L4 does not (ADR-0024), so they are reported, not asserted. Both runs fail if the replayed sequence is not the pinned one, if any request is not answered with 200 or is served a token count other than the profile's, if the load generator falls behind its schedule, or if its mean latencies disagree with those the simulator measures. A fifth runs `hack/validate-manifests.sh`, which needs no cluster and runs the same locally: `kubeconform -strict` (pinned by SHA-256 in the lock of [inference-platform-ci](https://github.com/MicheleCampi/inference-platform-ci), fetched at the tag and commit in `hack/platform-ci.env`) checks `deploy/examples` and every `yaml` block of this README against schemas generated from `deploy/crd.yaml`, skipping KEDA's `ScaledObject`, and a self-test requires an unknown field in each kind to be rejected.

</details>

## Roadmap

- Disaggregation-aware orchestration on the Gateway API Inference Extension contract (one InferencePool v1 + `llm-d.ai/role` labels). Roles are owned by the LWS `DisaggregatedSet` and observed here through the labels its controller puts on pods; this operator adds per-role warmth (decode `CacheWarm` from `vllm:prefix_cache_*`), placement by warmth within the set's topology constraints, and make-before-break recovery. Design in [ADR-0006](docs/adr/0006-disaggregation-aware-orchestration.md) (2026-07-11); its 2026-09-19 postscript supersedes D1, under which `FleetService` would have owned the roles. Not implemented.
- Real preemption-notice detection (cloud metadata endpoint) behind the same `NodeState` interface.
- Validate on a GPU cluster that a `VllmService`'s Warming->Ready transition tracks the cold start measured in [BENCHMARKS](docs/BENCHMARKS.md), for both `Eager` and `Graph`.
- Capstone write-up linking probe, operator, and the measured preemption data.

## License

Apache-2.0
