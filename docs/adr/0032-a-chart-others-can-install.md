# ADR-0032: A chart others can install

Status: Accepted; protocol `hack/distribution/README.md` committed before
the first run, three amendments; H1, H2, H3, H4c hold, H4 and H4b refuted
(`docs/evidence/distribution-2026-12-06.md`); H5 holds on the release run,
H6 holds on Artifact Hub (maintainers not shown: no email)
Date: 2026-12-06

## Context

Every release since v0.4.0 carries a chart whose default image is the
operator built from the same commit, and the release workflow signs the
image's build provenance (SLSA Build L2). The chart itself is not
published: users install it from a git checkout, the two platforms that run
the operator (eks-llm-inference-platform, gke-llm-inference-platform) point
Argo CD at a git tag, and nothing says which Kubernetes or vLLM versions it
works with beyond the ones those platforms run. Someone evaluating the
operator has no signed artifact to pin, no listing to find it in, and no
short path from zero to a model answering.

## Facts that constrain the design

1. Helm 3.8+ and Helm 4 install charts from OCI registries
   (`oci://`); Argo CD and Flux pull them too. GHCR already hosts the
   operator image, anonymously pullable.
2. A chart pushed to an OCI registry has a digest, so it can be signed and
   attested like an image, with the same keyless identity (the release
   workflow at a tag).
3. Artifact Hub indexes OCI chart repositories, reads `artifacthub.io/*`
   annotations from `Chart.yaml`, and reads the repository's ownership
   metadata from an OCI artifact under the `artifacthub.io` tag. It marks a
   chart Signed when it finds a cosign signature in the registry.
4. Helm never upgrades the CRDs in `crds/`.
5. Helm 3 reached its end of security fixes on 2026-11-11; Helm 4.3 is
   current, and many users still run Helm 3.
6. The chart installs an example `VllmService` by default
   (`example.enabled: true`). Both platforms set it to `false`.

## Decision

D1. **The chart is published to `oci://ghcr.io/michelecampi/charts/vllm-coldstart-operator`**
on every release tag, by `release-image.yml`, after the image and only if
the image was pushed. The packaged chart sets `image.digest` to the digest
that run built, so installing the chart by version installs exactly that
image.

D2. **Signed and attested with the image's identity.** cosign keyless
signature (legacy `.sig` tag) and SLSA build provenance on the chart digest;
the release job runs `cosign verify` and `gh attestation verify` on what it
pushed and fails if either fails.

Not the default: cosign v3 stores new signatures as Sigstore bundles
through the OCI referrers API. The `.sig` tag is kept because Artifact Hub,
Kyverno's `verifyImages` and Flux all read it; the provenance attestation
already uses the referrers form. Move to the bundle form when Artifact Hub
reports a referrers-only signature as Signed.

D3. **Artifact Hub metadata in the chart:** license, links, CRDs and a CRD
example, the operator image, the category, and the changes of the release,
plus a chart README and `values.schema.json`. The ownership file
`artifacthub-repo.yml` is pushed by a dispatch-only job once the repository
is registered (the registration itself is done by the owner in the Artifact
Hub UI).

D4. **The example `VllmService` is off by default** (`example.enabled:
false`). A chart pulled by strangers installs the operator and its CRDs,
nothing that runs a workload; the quickstart applies its model explicitly.
Both platforms already set it off, so neither changes.

D5. **The quickstart is a test.** `docs/QUICKSTART.md` holds one bash
block; CI extracts and runs it verbatim (pull request: chart and image
built by the job; tag and weekly: the published chart).

D6. **A tested compatibility matrix** in `compat.yml`, published in
`docs/COMPATIBILITY.md`: the control plane on every Kubernetes minor kind
ships a node image for, with Helm 4 and Helm 3; real serving on the
current vLLM CPU release and the two before it; an upgrade from the
previous operator release. `kubeVersion` in `Chart.yaml` says the lowest
tested minor. The matrix runs on pull requests that touch the chart or the
CRDs, on release tags, and weekly.

## Consequences

- Version 0.22.0: a new value (`image.digest`) and a changed default
  (`example.enabled`). A user who relied on the example sets it back on.
- The matrix found a defect of 0.21.0: the warmup of `warmupRequests` was
  greedy, clients sample, and the first sampled request after Ready paid
  2-3x. Fixed in 0.22.0 (postscript of ADR-0031). Testing the operator the
  way a stranger would use it is what found it.
- The GHCR chart package is created private, like any new package of a
  personal account: the owner makes it public once, after the first push.
- Artifact Hub listing needs one manual registration; until then the chart
  is installable and verifiable, just not listed.
- Weekly runs of the matrix and the quickstart cost GitHub-hosted minutes
  only (public repository, no paid resources).
