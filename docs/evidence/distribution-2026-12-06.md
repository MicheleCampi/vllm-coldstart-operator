# A chart others can install: evidence (ADR-0032), 2026-12-06

Protocol: `hack/distribution/README.md`, committed in 32a090e before any
run, with three dated amendments. Every run of the pull request is listed
here, the ones before an amendment included. All runs on GitHub-hosted
`ubuntu-24.04` runners, kind v0.33.0; cost 0.

## Runs

| Commit | What changed | quickstart | compatibility | Release image (chart job) |
|---|---|---|---|---|
| 44b1a59 | first CI | 47634339675 (1 rep) | 47634339677 | 47634339606 |
| d7f2491 | amendment 1: quickstart 3 reps on the PR, Helm 3.22.1 | 47636019761 | 47636019698 | 47636019679 |
| db22d94 | amendment 2: vLLM row warms the measured shape too | 47638243693 | 47638243838 | 47638243861 |
| 5b4b5a0 | amendment 3: shaped warmup samples like clients (fix) | **47639871057** | **47639871070** | 47639871082 |

5b4b5a0 is the last commit of the pull request that changes what the
quickstart and the matrix run (the quickstart block, the chart, the
operator, the scripts); later commits change prose only. Its runs are the
protocol's runs (amendment 1); a later rerun of the same block is not
counted in the verdicts.

## H1 and H2: the quickstart (`docs/QUICKSTART.md`, run as written)

Built mode: the chart and the operator image built by the job, the vLLM CPU
image pulled by the kind node from Docker Hub and the model downloaded from
Hugging Face inside the pod, as for a new user. Seconds from the first
command of the block.

| Run | CPU | cluster | control plane (H1) | VllmService Ready | first completion (H2) |
|---|---|---|---|---|---|
| 44b1a59 | Intel Xeon 6975P-C (AMX) | 20.1 | 48.6 | 138.1 | 141.9 |
| d7f2491 | Intel Xeon 6975P-C (AMX) | 20.8 | 48.2 | 137.9 | 141.6 |
| d7f2491 | AMD EPYC 9V74 (AVX-512) | 22.1 | 49.5 | 162.7 | 165.9 |
| d7f2491 | Intel Xeon 6975P-C (AMX) | 20.8 | 50.3 | 139.4 | 143.1 |
| db22d94 | Intel Xeon 6975P-C (AMX) | 21.5 | 49.0 | 135.0 | 138.6 |
| db22d94 | Intel Xeon 6975P-C (AMX) | 19.2 | 47.6 | 131.7 | 135.3 |
| db22d94 | AMD EPYC 9V45 (AVX-512) | 21.7 | 50.3 | 142.8 | 145.0 |
| **5b4b5a0** | AMD EPYC 7763 (AVX2 only) | 20.0 | 47.2 | 285.4 | **290.5** |
| **5b4b5a0** | Intel Xeon 8370C (AVX-512) | 19.1 | 46.4 | 149.5 | **153.4** |
| **5b4b5a0** | AMD EPYC 9V45 (AVX-512) | 20.3 | 49.7 | 148.6 | **150.8** |

- **H1 holds:** control plane (cluster, chart, operator Ready) 46.4-50.3 s
  on all 10 runs, limit 120 s.
- **H2 holds:** first completion 150.8-290.5 s in the protocol run, limit
  300 s; 135.3-290.5 s over all 10. The margin depends on the CPU: on an
  AVX2-only CPU the pod took 285 s to Ready, 9.5 s under the limit. The
  quickstart page says so.
- The slowest part is from `kubectl apply` to Ready (image pull, model
  download, vLLM start, warmup): 84-113 s on AVX-512 CPUs, 62-68 % of the
  total; 238 s, 82 %, on the AVX2-only CPU.

## H3: Kubernetes x Helm, and the upgrade

Each cell: chart installed with `--wait`; 3 CRDs Established; operator
rolled out; the CRD rules answered by that API server (CEL `cpuPolicy`,
`serviceAccountName`, `warmupRequests` bounds, server-side dry run); example
`VllmService` Ready; child garbage-collected after delete; `helm uninstall`
leaves no operator pod.

| Kubernetes (kind node image) | Helm 4.3.2 | Helm 3.22.1 |
|---|---|---|
| 1.34.11 | pass | pass |
| 1.35.8 | pass | pass |
| 1.36.4 | pass | pass |
| 1.37.0 | pass | pass |

Same result in the runs of d7f2491, db22d94 and 5b4b5a0 (in 44b1a59 the
Helm 3 column failed at install: 3.22.2, announced for 2026-11-11, is not on
get.helm.sh; 3.22.1 pinned from d7f2491). Upgrade from v0.21.0 (chart from the git tag, image from
GHCR) to the commit under test, on 1.36.4 with Helm 4.3.2, in every run:
CRDs applied first, operator 0.21.0 -> 0.22.0, the example service's child
Deployment keeps its UID and generation 1 and its pod keeps its UID, Ready.
**H3 holds.**

## H4: vLLM versions (real serving, operator from the chart)

Qwen2.5-0.5B-Instruct at revision 7ae5576, offline, cpu 1, memory 6Gi,
eager, on kind 1.36.4. "first" is the first request after Ready ("Kubernetes
is", 32 tokens, the server's default sampling), "second" the same request
again. Seconds.

| Run | vLLM CPU | CPU | Ready | first | second | first/second |
|---|---|---|---|---|---|---|
| 44b1a59 | v0.32.0 | Intel 6975P-C | 196 | 5.46 | 2.58 | 2.12 |
| 44b1a59 | v0.33.0 | AMD EPYC 7763 | 409 | not measured (script error on AVX2, fixed) | | |
| 44b1a59 | v0.34.0 | Intel 8573C | 76 | 7.21 | 3.24 | 2.23 |
| d7f2491 | v0.32.0 | Intel 6975P-C | 181 | 5.45 | 2.61 | 2.09 |
| d7f2491 | v0.33.0 | AMD EPYC 7763 | 440 | **12.78** | 4.09 | 3.12 |
| d7f2491 | v0.34.0 | AMD EPYC 7763 | 439 | **13.04** | 4.58 | 2.85 |
| db22d94 | v0.32.0 | Intel 8370C | 242 | 6.90 | 2.90 | 2.38 |
| db22d94 | v0.33.0 | AMD EPYC 7763 | 425 | **12.04** | 3.97 | 3.03 |
| db22d94 | v0.34.0 | Intel 6973P-C | 76 | 6.35 | 3.09 | 2.06 |
| **5b4b5a0** | v0.32.0 | Intel 6975P-C | 196 | 2.61 | 2.58 | **1.01** |
| **5b4b5a0** | v0.33.0 | Intel 6975P-C | 61 | 2.52 | 2.46 | **1.02** |
| **5b4b5a0** | v0.34.0 | AMD EPYC 7763 | 454 | 3.94 | 3.94 | **1.00** |

All three versions reached Ready with 0 restarts and answered 200 in every
run.

- **H4 (protocol run d7f2491): refuted as written.** v0.33.0 and v0.34.0, on
  the AVX2-only runner, missed the 8 s objective (12.8 and 13.0 s). Not the
  version: the same v0.34.0 took 7.2 s on Intel in 44b1a59.
- **H4b (amendment 2, run db22d94): refuted.** Warming the measured short
  shape too did not remove the gap (2.06-3.03x).
- **Cause, found in the code after H4b:** the warmup of `warmupRequests`
  (ADR-0031, v0.21.0) sent its requests with `temperature: 0`; clients sample
  with the server's defaults (Qwen2.5's generation config: temperature 0.7,
  top-k 20, repetition penalty 1.1), so the sampling path stayed cold until
  the first client. The default probe samples, which is why the CI job
  `first request after Ready on vLLM CPU` (no `warmupRequests`) took 3.99 s
  on the same AMD CPU in the run of d7f2491. The ADR-0031 experiment measured
  greedy clients (`hack/warmup-shape/measure.py`), so it could not see this.
- **H4c (amendment 3, run 5b4b5a0, fix: the shaped warmup sets no sampling
  parameter): holds.** first/second 1.00-1.02 on all three versions; on the
  AVX2-only CPU the first request went from 13.0 s to 3.9 s. H4's 8 s
  objective is met on all three in this run.

## H5: supply chain

Dry run on every pull request run (`hack/distribution/publish-chart.sh`,
local registry, no Rekor upload): passed each time, negative controls
included.

**Release run 47646577874 (tag v0.22.0, commit 39b7541): H5 holds.**

- Tag, `Cargo.toml` and chart agree on 0.22.0.
- The packaged chart renders the operator image by the digest that run
  built, `sha256:6dc1757bf048b9665868cbcdddb63dd0717594555f65a845baa4d05480713783`.
- Pushed `ghcr.io/michelecampi/charts/vllm-coldstart-operator:0.22.0@sha256:6eeb27f48dac2f35528729813e9ba38c31ef8968905610f2d9eef7a9c95b1b50`.
- `cosign verify` passes with the identity
  `^https://github\.com/MicheleCampi/vllm-coldstart-operator/\.github/workflows/release-image\.yml@refs/tags/v0\.22\.0$`
  and the GitHub Actions issuer; the signature is the tag
  `sha256-6eeb27f4....sig` in the chart's repository.
- Negative controls: another identity refused; the same chart re-pushed by
  hand to a local registry refused.
- `gh attestation verify` passes on the chart; the published chart's
  `image.digest` equals the image digest of the run, and that image's own
  provenance verifies.
- The GHCR package was public from the first push (anonymous pull, HTTP
  200): no manual visibility change was needed.
- The quickstart in published mode (run 47646577756, the page unchanged,
  chart from ghcr.io): first completion in 172.6 s (control plane 54.2 s),
  AMD EPYC 9V74.

## H6: Artifact Hub

Repository registered by the owner on 2026-12-06 (ID
`177bb0f8-3a13-47b1-bb29-cd4acd433a32`, kind Helm charts, URL
`oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator`).
Metadata pushed by the `artifacthub metadata` workflow (run 47651851260,
12:54Z): `artifacthub-repo.yml` under the tag `artifacthub.io`,
`sha256:6a485f89ea106046565d97523a17aff491e5bbdf0e43a43fa698310de5c28ae9`.

**Seen at 13:30Z (owner's control panel, and the public API
`/api/v1/packages/helm/vllm-coldstart-operator/vllm-coldstart-operator`):
H6 holds; one gap found.**

- Last processing and last security scan: both green, no processing error.
- Version 0.22.0, app version 0.22.0, not prerelease.
- Signed: `signed: true`, signatures `cosign`.
- Verified publisher: `true` (the badge shows on the repository).
- CRDs: VllmService, FleetService, NodeState, with the `qwen-0-5b-cpu`
  example.
- Values schema: `has_values_schema: true`.
- Operator, capabilities Basic Install, license Apache-2.0, category AI /
  Machine learning, the four links, README, three change entries.
- Image: `ghcr.io/michelecampi/vllm-coldstart-operator:0.22.0@sha256:6dc1757b...`
  (the digest the release run built). Security report: 0 findings at every
  severity.
- **Gap: no maintainers on the page.** `Chart.yaml` lists one maintainer
  with a name and a URL, but Artifact Hub's Helm tracker keeps a maintainer
  only if it has an email (`internal/tracker/source/helm/helm.go`,
  `if entry.Email != ""`). Artifact Hub raises no warning for it, so H6
  holds as written; the field is still missing for a reader. Fix in the
  next chart release: an `email` on the maintainer.

## Limits

- kind on a GitHub runner is not a managed cluster. The CPU of the runner
  is drawn by GitHub and varies inside a run; every number above carries it.
- One model, CPU only, eager mode; no GPU and no CUDA graphs.
- The first/second ratio is one pair of requests per run, not a
  distribution.
- The upgrade test uses the placeholder service, which is not a serving pod:
  services with `warmupRequests` roll once on the upgrade to 0.22.0 (new
  probe command), as the CHANGELOG says.
