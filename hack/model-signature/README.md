# Signed model weights, verified before vLLM loads them: protocol (ADR-0033)

Written on 2026-12-06, before any run of this experiment. Results go to
`docs/evidence/model-signature-<date>.md`; changes to this protocol after
the first run are dated amendments at the end, never edits.

## Question

Since v0.20.0 a platform can serve weights from its own S3 bucket
(eks-llm-inference-platform, live A-030: Run:ai Model Streamer, 4.3-5.2 s per
load). The images on the way are verified at admission (operator SLSA
provenance, Kyverno); the weights are not: whoever can write the bucket, or
the prefix a service names, chooses what the model computes. With
`spec.modelSignature` (ADR-0033) the pod copies the location, checks the copy
with OpenSSF Model Signing (OMS, `model_signing` 1.1.1, Sigstore keyless)
against an expected signer, and serves the copy only if it verifies. Does a
signed model still serve, is every tampered or unsigned variant stopped before
vLLM starts, and what does the check cost at start?

## Setup (fixed here)

- kind on a GitHub-hosted `ubuntu-24.04` runner, workflow `model signature`
  (`.github/workflows/model-signature.yml`), one job.
- vLLM CPU image `vllm-openai-cpu:v0.34.0` by digest, Qwen2.5-0.5B-Instruct at
  revision `7ae5576` (the files of the Actions model cache the other vLLM
  jobs use, copied out of the cache's symlinks into a flat directory),
  `warmupStrategy: Eager`, cpu 1, memory 6Gi, `--load-format runai_streamer`,
  `--max-model-len 2048`, `--dtype bfloat16`, `VLLM_CPU_KVCACHE_SPACE=1`,
  `HF_HUB_OFFLINE=1`.
- The operator is the build of the PR under test, run on the runner.
- **Store:** SeaweedFS 4.56 (by digest, the S3 server
  eks-llm-inference-platform's `weights-s3` test uses: it serves byte ranges,
  which the streamer needs) on the runner's host network; pods reach it
  through the kind network's gateway. Bucket `models`, one prefix per case.
- **Signer:** this job, keyless: `model_signing sign sigstore
  --use_ambient_credentials` in the verifier image the operator pins, with the
  job's GitHub OIDC token, against the public Sigstore (Fulcio, Rekor). The
  expected identity is `https://github.com/$GITHUB_WORKFLOW_REF`, issuer
  GitHub Actions. Signed once, on the flat directory, before any upload.
- **Arm S (signed):** `modelSignature: {identity: <job>, sizeLimit: 3Gi}`,
  model `s3://models/good`.
- **Arm U (unsigned baseline):** the same files streamed straight from
  `s3://models/good` with no `modelSignature`, as v0.20.0-v0.22.0 serve
  them.
- **One serving rep:** apply the VllmService, wait for phase Ready, one
  completion through a port-forward, record, delete, wait for the pod to go.
  3 reps per arm, alternating S U S U S U.
- **Refusal cases (no vLLM start expected):** each applies a VllmService with
  `modelSignature` and waits up to 5 min for the `model-verify` init container
  to terminate.
  - N1 unsigned: `s3://models/unsigned`, the files without `model.sig`.
  - N2 weights changed: one byte of `model.safetensors` flipped (offset in
    the middle of the file).
  - N3 config changed: `tokenizer_config.json` with a different
    `chat_template` (changes the model's behaviour without touching a weight).
  - N4 file added: the signed files plus `extra.py`.
  - N5 file removed: the signed files without `tokenizer.json`.
  - N6 another signer: `s3://models/good`, expected identity the staging
    workflow of eks-llm-inference-platform (`models-stage.yml@refs/heads/main`).
  - N8 Sigstore unreachable: `s3://models/good`, right signer, the pod's
    egress limited by a NetworkPolicy to DNS and the store (kindnet enforces
    NetworkPolicy since kind v0.24; a control pod with the same policy must
    fail to reach `https://tuf-repo-cdn.sigstore.dev`, or N8 is reported "not
    measured").
  - N7 replay (expected ADMITTED, a known limit): `s3://models/replay`, the
    signed files and `model.sig` of `good` copied to another prefix. Recorded
    until `model-verify` succeeds, then deleted.
- **Metrics:** per serving rep `ready_s` (VllmService created to pod Ready),
  `fetch_s` and `verify_s` (start to finish of each init container, from the
  pod status, 1 s resolution), the completion's HTTP code, restarts. Per
  refusal case: `model-verify` exit code, its last log line, whether the
  `inference` container ever started (`state.running`, `state.terminated` or
  `restartCount` > 0 on it).

## Hypotheses (pass/fail rules fixed here)

- **H1 (a signed model serves):** all 3 arm S reps reach Ready and answer the
  completion with HTTP 200, 0 restarts.
- **H2 (refusal before load):** in each of N1-N6 and N8, `model-verify`
  terminates with a non-zero exit and the `inference` container never starts.
  7 of 7; one admitted case refutes H2. N8 counts only if its control shows
  the policy enforced.
- **H3 (cost of the check):** `verify_s` <= 30 s in every arm S rep (about
  1 GB hashed on the runner's CPU).
- **H4 (cost at start):** median `ready_s` of arm S minus median `ready_s` of
  arm U is at most 60 s. Published either way: the price of the option.
- **H5 (the known limit holds):** N7 is admitted (`model-verify` exits 0). A
  signature binds the files and the signer, not the location or the
  revision: a validly signed older set copied under another name verifies.
  ADR-0033 states it; if N7 is refused, the ADR is wrong about OMS and is
  corrected.
- **H6 (no roll):** without `modelSignature` the pod template is unchanged
  (unit test `without_a_signature_the_pod_is_unchanged`), so services that do
  not set it do not roll on upgrade (the `compatibility` workflow's upgrade
  check from 0.22.0 runs on the release).

## Amendments

1. 2026-12-06, after run 47666247305 (all hypotheses held). In case N2 the
   recorded log lines were those of the kubelet's retry of `model-verify`,
   still running, not of the attempt that exited 1: the verdict reads the
   exit code, which was right, but the error line was missing.
   `run.sh` now reads the previous attempt's log first. Logging only: no
   setup, case or rule changes.
