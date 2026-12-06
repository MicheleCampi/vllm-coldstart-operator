# A chart others can install: protocol (ADR-0032)

Written on 2026-12-06, before any run of this experiment. Results go to
`docs/evidence/distribution-<date>.md` and `docs/COMPATIBILITY.md`; changes
to this protocol after the first run are dated amendments at the end, never
edits.

## Question

Until v0.21.0 the chart is installed from a git checkout (`helm install
./chart`), the only user is the author's own platforms (eks and gke pin a
git tag through Argo CD), and the versions it works with are the ones those
platforms happen to run. Can someone else adopt the operator the way they
adopt any other one: pull a signed chart from an OCI registry, check who
built it, follow a quickstart that ends with a model answering, and know in
advance which Kubernetes and vLLM versions were tested?

## What ships (fixed here)

- **Chart in an OCI registry:** `oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator`,
  pushed by `release-image.yml` on a release tag, after the image, with
  Helm 4.3.2. The packaged chart pins the operator image by the digest the
  same run built (`image.digest`), so the chart and the image cannot drift.
- **Signed and attested:** cosign keyless signature (GitHub OIDC, Fulcio,
  Rekor) stored as the `sha256-<digest>.sig` tag, and SLSA build provenance
  (`actions/attest-build-provenance`, the same action as the image) pushed
  to the registry. The release job verifies both before it finishes.
- **Artifact Hub:** `artifacthub.io/*` annotations in `Chart.yaml`, a
  chart README, a values schema, and `artifacthub-repo.yml` pushed with
  oras under the `artifacthub.io` tag once the repository is registered.
- **Quickstart:** `docs/QUICKSTART.md`, one bash block between markers. CI
  extracts that block and runs it as written, so the page and the test are
  the same text. On a pull request the chart and the operator image are
  the ones the job builds (a local registry and `kind load`); on a release
  tag and weekly, the published chart, unchanged.
- **Compatibility matrix:** `compat.yml`, Kubernetes x Helm on the
  control plane, and vLLM versions on real serving.

## Setup (fixed here)

- GitHub-hosted `ubuntu-24.04` runners, kind v0.33.0. The runner's CPU
  model and ISA are recorded with every timing (AMX on Intel, AVX2 only on
  AMD EPYC: CHANGELOG 0.17.0, ADR-0031).
- **Quickstart model:** `deploy/examples/qwen-0-5b-cpu.yaml` unchanged:
  vLLM CPU v0.34.0 by digest, Qwen2.5-0.5B-Instruct, cpu 1, memory 6Gi,
  `warmupStrategy: Eager`. The kind node pulls the image from Docker Hub
  and vLLM downloads the model from Hugging Face inside the pod, as a new
  user's would: no mirror, no cache, no `kind load` of the vLLM image.
- **Quickstart time:** wall clock from the first command of the block
  (`kind create cluster`) to the HTTP 200 of the first completion, split
  into cluster, chart install, time to Ready, first request. One rep is one
  fresh runner. Protocol run: `workflow_dispatch` with 3 reps.
- **Kubernetes:** the four node images kind v0.33.0 publishes, by digest:
  1.34.11, 1.35.8, 1.36.4, 1.37.0. **Helm:** 4.3.2 (current) and 3.22.x
  (last Helm 3 line, security fixes ended 2026-11-11, still the most
  installed client). 8 cells, one run each.
- **Control-plane check per cell:** chart packaged from the commit under
  test, installed with `--wait`; CRDs Established; operator pod Ready; the
  CRD validation rules answer on that API server (cpuPolicy CEL rule,
  serviceAccountName, warmupRequests bounds, server-side dry run, as the
  e2e job); the example `VllmService` Ready; delete garbage-collects its
  Deployment; `helm uninstall` leaves no operator pod.
- **Upgrade check:** on 1.36.4 with Helm 4.3.2, install the v0.21.0 chart
  (git tag) with a placeholder `VllmService`, apply the new CRDs, `helm
  upgrade` to the commit under test; the child Deployment keeps its UID and
  generation (no pod rolls) and the service stays Ready.
- **vLLM:** CPU images v0.32.0, v0.33.0, v0.34.0 (the current release and
  the two before it, `-x86_64` tags by digest), on 1.36.4, operator
  installed from the chart, same model at revision `7ae5576`, offline from
  the Actions cache (the GHCR mirror of the first-request job, so Docker
  Hub limits cannot fail a version), `warmupRequests: [{promptTokens: 256,
  maxTokens: 32}]`. Per version: time to Ready, then the first request
  after Ready ("Kubernetes is", 32 tokens) and a second one.

## Hypotheses (pass/fail rules fixed here)

- **H1 (quickstart, control plane, every PR):** the quickstart's first
  half (cluster, chart, operator Ready) takes at most 120 s on every run.
- **H2 (quickstart, first token in 5 minutes):** in the protocol run, the
  whole block, from `kind create cluster` to the first completion answered
  200, takes at most 300 s in each of the 3 reps. Refuted: the quickstart
  page states the measured time per CPU type, not "5 minutes", and the
  slowest part is named.
- **H3 (Kubernetes x Helm):** all 8 cells pass every control-plane check;
  the upgrade check passes. A failing cell is published as unsupported, with
  the error, and `kubeVersion` in `Chart.yaml` excludes it.
- **H4 (vLLM):** for each of the three versions the pod reaches Ready
  within 900 s, and the first request after Ready answers 200 within 8 s
  (the objective of the first-request job). A failing version is listed as
  not supported, with the cause.
- **H5 (supply chain):** after the release tag, `cosign verify` with the
  identity `https://github.com/MicheleCampi/vllm-coldstart-operator/.github/workflows/release-image.yml@refs/tags/v<version>`
  and issuer `https://token.actions.githubusercontent.com` passes on the
  chart digest, `gh attestation verify oci://...` passes, and both fail on
  a chart digest that was not built by the workflow (negative control: the
  same chart re-pushed by hand to a local registry).
- **H6 (Artifact Hub):** after the repository is registered and the
  metadata pushed, the package page shows the chart as Signed, the publisher
  as Verified, the CRDs and the values schema, and no missing-field
  warnings. Checked by hand on the page and reported as seen.

## Limits (said before)

- kind on one runner is not a managed cluster: EKS 1.37 and GKE 1.36 run
  the operator in production paths, but the matrix speaks for upstream
  Kubernetes only.
- One model, CPU only. The vLLM matrix tests the operator's contract with
  the server (arguments, probe, health, OpenAI API), not GPU kernels or
  CUDA graphs.
- The quickstart's time depends on Docker Hub and Hugging Face from a
  GitHub runner; a user behind a slower link pays more for the image
  and the model (their sizes are recorded in the run).
- Helm does not upgrade CRDs (`crds/`): the upgrade path stays "apply the
  release's CRDs first", tested, not removed.

## Amendment 1 (2026-12-06 10:05 UTC, after the first CI run, before the protocol run)

GitHub runs `workflow_dispatch` only for workflows already on the default
branch, and `quickstart.yml` is new in this pull request, so the protocol
run cannot be dispatched before the merge. Change: on a pull request the
quickstart job runs 3 reps (3 fresh runners) in built mode; the protocol
run for H1 and H2 is the pull request run of the commit that is merged. The
1-rep run of 44b1a59 (control plane 48.6 s, first completion 141.9 s, Intel
Xeon 6975P-C) is published as measured. Helm 3: 3.22.2, announced for
2026-11-11, is not on get.helm.sh, so the Helm 3 column is 3.22.1, pinned
from get.helm.sh's own checksum. Hypotheses and thresholds are unchanged.

## Amendment 2 (2026-12-06 10:30 UTC, after the protocol run, before run 2 of the vLLM row)

Protocol run d7f2491 (published as measured in
`docs/evidence/distribution-2026-12-06.md`): H1, H2 and H3 hold. H4 is
refuted as written: all three versions are Ready with 0 restarts and answer
200, but v0.33.0 and v0.34.0 ran on AMD EPYC 7763 (AVX2 only) and their
first request after Ready took 12.8 and 13.0 s against 8 s. The version is
not the cause: v0.34.0 took 7.2 s on an Intel runner in the first CI run
(44b1a59). A cause found in the data, not pre-registered: the row set
`warmupRequests` to one long shape (256 words, 32 tokens), and
`warmupRequests` replaces the default probe request (ADR-0031), so the
short request measured ("Kubernetes is", 32 tokens) was not warmed; its
first run took 2.1x (Intel) to 3.1x (AMD) the second. The CI job `first
request after Ready on vLLM CPU`, default probe, same AMD CPU, same run:
3.99 s.

Change for run 2 of the vLLM row only: `warmupRequests` lists the short
shape too (`promptTokens: 2, maxTokens: 32`). H4 unchanged. New, fixed
before run 2: **H4b** the first request after Ready takes at most 1.5x the
second, on each of the three versions. The verdict of the protocol run
stands; run 2 is reported next to it, never in its place.

## Amendment 3 (2026-12-06 10:50 UTC, after run 2 of the vLLM row, before run 3)

Run 2 (db22d94): **H4b refuted.** With the short shape warmed too, the
first request after Ready still took 2.06x (v0.34.0, Intel 6973P-C), 2.38x
(v0.32.0, Intel 8370C) and 3.03x (v0.33.0, AMD EPYC 7763) the second; all
Ready, 200, 0 restarts. So the shape was not the cause. Reading the probe
(`WARMUP_SHAPED_SCRIPT`, src/main.rs): the requests of `warmupRequests`
are sent with `temperature: 0`, greedy. The default probe, the clients of
this row and of the first-request job, and real clients sample with the
server's defaults (for Qwen2.5 the model's generation config: temperature
0.7, top-k 20, repetition penalty 1.1). The ADR-0031 experiment measured
greedy clients (`hack/warmup-shape/measure.py`, temperature 0), so it could
not see a cold sampling path. The CI job with the default probe on the same
AMD CPU: first request 3.99 s.

Change for run 3: the shaped warmup sets no sampling parameter (it samples
with the server's defaults, as clients do; unit test); the vLLM row is
otherwise run 2's. Fixed before run 3: **H4c** the first request after Ready
takes at most 1.5x the second on each of the three versions. If H4c is
refuted, the defect stays open and is said in the CHANGELOG and ADR-0031.
