# ADR-0033: Model weights run only if their signature verifies, on the bytes vLLM loads

Status: Accepted; unit-tested; CRD rule checked by the API server in CI
(e2e job); measured on kind against a protocol written before the first run
(`hack/model-signature/README.md`): H1-H6 hold
(`docs/evidence/model-signature-2026-12-06.md`: 7 of 7 tampered, unsigned,
wrong-signer and offline cases refused before vLLM started; signed model
served 3 of 3; check 2 s, time to Ready unchanged within noise)
Date: 2026-12-06

## Context

The platform verifies what it runs at the image level: the operator image
is admitted only with SLSA provenance from its release workflow (Kyverno,
eks-llm-inference-platform step 8b), the chart is signed and attested
(ADR-0032). The weights are not verified anywhere. Since v0.20.0 (ADR-0030)
eks-llm-inference-platform serves them from its own S3 bucket, staged at a
pinned Hugging Face revision by a workflow and streamed by vLLM (Run:ai
Model Streamer, 4.3-5.2 s per load in live A-030). Whoever can write that
bucket, or change the location a service names, chooses what the model
computes, with every image check still green. For a regulated user (a
payments company is the target the platform is built for) "which weights
answered this request, and who produced them" has to have an answer that a
check enforces, not a naming convention.

## Facts that constrain the design

1. **The standard format exists.** OpenSSF Model Signing (OMS), the
   `model_signing` library and CLI of `sigstore/model-transparency`, signs a
   model directory: a Sigstore bundle (`model.sig`) holding an in-toto
   statement with the SHA-256 of every file. Keyless signing binds the
   signature to an OIDC identity (here: a GitHub Actions workflow at a ref)
   through Fulcio, and logs it in Rekor. Release 1.1.1 (2025-10-10) is the
   latest on PyPI and as an image (`ghcr.io/sigstore/model-transparency-cli`,
   built and attested by its release workflow).
2. **Verification needs the files on a local path.** OMS hashes a
   directory; it does not read S3. vLLM, on the other hand, reads S3
   directly. Verifying the bucket and then letting vLLM read the bucket again
   leaves a window in which the objects can change (time of check against
   time of use).
3. **Sigstore's Model Validation Operator** (`sigstore/model-validation-operator`
   v1.0.1) injects a verifying init container through a mutating webhook into
   pods that carry a label, for a model already on a volume of the pod. Its
   README calls it a proof of concept; it needs cert-manager for the webhook,
   and it cannot fetch from S3. The pods here are built by this operator,
   whose pod template is the contract (the Deployment selector is immutable,
   ADR-0014): a second controller mutating them is a second owner of the
   same pod shape.
4. **Fixes not yet released.** `model_signing` main carries security fixes
   after 1.1.1 (path traversal with `ignore_unsigned_files`, symlink
   handling, a certificate without code-signing usage accepted, empty files
   left out of shard manifests). None applies to the way this ADR uses it:
   the copy is written by `aws s3 cp` (regular files only, no symlinks), the
   verification does not ignore unsigned files, the default file
   serialization is used, and the identity is a Fulcio certificate. They are
   reasons to move to the next release as soon as it exists (Renovate, with
   a manual approval).
5. An init container that fails keeps the pod's other containers from
   starting; the kubelet retries it with back-off.

## Decision

1. **`spec.modelSignature`**, optional: `identity` (the signing
   certificate's identity, compared exactly), `issuer` (default GitHub
   Actions), `sizeLimit` (room for the copy). The CRD accepts it only with an
   `s3://` model.
2. **Copy, then verify, then serve the copy.** Two init containers, in
   order, on an `emptyDir` volume (node disk, bounded by `sizeLimit`):
   `model-fetch` (AWS CLI v2, which takes EKS Pod Identity and IRSA
   credentials) copies the location, weights and `model.sig`;
   `model-verify` (Sigstore's OMS CLI image) runs `model_signing verify
   sigstore` against the expected identity and issuer, with the volume
   mounted read only. vLLM then serves `/model`, read only, under the
   model's own name (`--served-model-name <model>`, before `extraArgs`).
   The bytes vLLM loads are the bytes that were verified: there is no
   window between check and use.
3. **Fail closed.** A missing signature, another signer, any file changed,
   added or removed since signing, or a Sigstore that cannot be reached
   (the trust root is fetched at verification) stops the pod before vLLM
   starts. There is no bypass flag.
4. **Images are operator constants**, pinned by tag and digest, moved by
   Renovate (the verifier only with a manual approval), listed in the
   chart's Artifact Hub image list (checked in CI against the source).
5. **Unset keeps today's pod**, byte for byte: nothing rolls on upgrade.

## Not standard, said here

- The verification happens in the workload's own pod, built by its
  operator, not by an admission webhook (fact 3). KServe's storage
  initializer follows the same shape (an init container that fetches the
  model before the server starts); the check added to it is the OMS CLI
  unchanged.
- Loading from a local copy gives up streaming straight from S3. For a
  model of about 1 GB the copy and the check cost seconds (measured in the
  protocol); for tens of GB they cost node disk and minutes. See below.

## Out of scope (what this does not prove)

- **Where the weights came from before staging.** The signature says "the
  staging workflow at this ref produced these files"; it does not say the
  model's authors produced them. Hugging Face publishes no publisher
  signature for this model. The staging workflow can compare the files with
  the Hub's own SHA-256 of the revision it names; that binds the files to
  the Hub revision, not to its authors.
- **Replay.** A signature binds files and signer, not a name or a
  revision: a validly signed older set copied under another location
  verifies (protocol case N7, expected admitted). The location a service
  names stays a reviewed change in Git, and the staging layout
  (`<model>/<revision sha>/`) is write-once by convention, not by S3 Object
  Lock.
- **Large models.** No streaming verification: the full copy must fit the
  node's disk and the time to Ready grows with the size. A later step can
  verify object by object against the signed digests while streaming.
- **Other sources.** Hugging Face Hub ids, `gs://`, PVCs and OCI model
  artifacts are not supported by this field. The fleet controller's
  children do not set it.
- **Continuous re-verification.** The copy is read only and lives as long
  as the pod; nothing re-checks it during the pod's life.
- **Sigstore availability.** Verification needs Sigstore's TUF trust root
  at pod start; an outage of the public Sigstore stops cold starts (fail
  closed). A private trust root (`--trust_config`) or a mirrored root is a
  later decision.
- **Admission.** Kyverno cannot hash weights in S3. A cluster can still
  require, by policy, that VllmServices set `modelSignature`; that belongs
  to the platform, not to the operator.

## Consequences

- A platform signs at staging (`model_signing sign sigstore` in the staging
  workflow, keyless) and names that workflow as `identity`.
- Model pods need egress to the store and to Sigstore's TUF CDN at start.
- The verify container is the image of an upstream project, verified by
  the platform as any other image (the platform's admission policy can
  require its SLSA provenance, published by Sigstore's release workflow).
