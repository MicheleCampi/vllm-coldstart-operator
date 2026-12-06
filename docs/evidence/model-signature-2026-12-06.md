# Signed model weights, verified before vLLM loads them (ADR-0033): evidence

Protocol: `hack/model-signature/README.md`, in commit 80b34e9 (the PR's
first commit) before any run; amendment 1 dated there (logging only).
Earlier runs on the PR stopped in `prepare` on test-harness defects before
any case ran: a read-only copy from the model cache, then the S3 store not
starting (`-ip=0.0.0.0` panics; its volume port 8080 was the operator's
metrics port on the same host). No case result was produced or discarded.

## Run 47666247305 (2026-12-06, commit 0b554ca)

Runner: AMD EPYC 7763, AVX2 only, 4 vCPU, 15 GiB. kind 1.36.4; vLLM CPU
v0.34.0; Qwen2.5-0.5B-Instruct at `7ae5576` (7 files, 0.99 GB). Signed by the
job itself, keyless:
`https://github.com/MicheleCampi/vllm-coldstart-operator/.github/workflows/model-signature.yml@refs/pull/108/merge`,
public Sigstore (Fulcio, Rekor). OMS CLI 1.1.1 image by digest, AWS CLI
2.43.3 by digest, SeaweedFS 4.56 as the store.

### Serving reps (S = `modelSignature`, U = the same files streamed from S3 unsigned)

| rep | arm | ready s | fetch s | verify s | HTTP | restarts |
|---|---|---|---|---|---|---|
| 1 | S | 196 | 2 | 2 | 200 | 0 |
| 2 | U | 212 | - | - | 200 | 0 |
| 3 | S | 209 | 4 | 2 | 200 | 0 |
| 4 | U | 211 | - | - | 200 | 0 |
| 5 | S | 209 | 2 | 2 | 200 | 0 |
| 6 | U | 210 | - | - | 200 | 0 |

### Refusal cases (`model-verify` exit; `inference` container never started in any refused case)

| case | expected | exit | inference started | error reported by `model_signing` |
|---|---|---|---|---|
| N1 unsigned | refused | 1 | no | `No such file or directory: '/model/model.sig'` |
| N2 one bit flipped in `model.safetensors` | refused | 1 | no | not captured (amendment 1: the log read was the retry's) |
| N3 `chat_template` changed | refused | 1 | no | `Hash mismatch for 'tokenizer_config.json'` |
| N4 `extra.py` added | refused | 1 | no | `Extra files found in model 'model': extra.py` |
| N5 `tokenizer.json` removed | refused | 1 | no | `Missing files in model 'model': tokenizer.json` |
| N6 another signer expected | refused | 1 | no | `Certificate's SANs do not match ...models-stage.yml@refs/heads/main; actual SANs: {...model-signature.yml@refs/pull/108/merge}` |
| N8 Sigstore unreachable (control: policy enforced) | refused | 1 | no | `Failed to refresh TUF metadata` |
| N7 replay under another prefix | admitted | 0 | yes | `Verification succeeded` |

### Verdicts, by the rules written before the run

- **H1 holds:** 3 of 3 signed reps Ready, completion HTTP 200, 0 restarts.
- **H2 holds:** 7 of 7 refusal cases stopped before vLLM started (N8
  counted: its control pod could not reach Sigstore's TUF CDN under the same
  NetworkPolicy).
- **H3 holds:** `verify_s` 2 s in every signed rep (about 1 GB hashed);
  `fetch_s` 2-4 s from the store on the runner.
- **H4 holds:** median time to Ready signed minus unsigned: -2 s (S 196,
  209, 209 s; U 210, 211, 212 s). The copy and the check cost less than the
  noise of a vLLM start on this CPU, where the start (about 200 s) is model
  compilation and warmup, not weights.
- **H5 holds (known limit confirmed):** a validly signed set copied under
  another prefix verifies. The location a service names must stay a reviewed
  change (Git, and in eks-llm-inference-platform a Kyverno rule on the
  location).
- **H6:** unit test `without_a_signature_the_pod_is_unchanged` passes (job
  `fmt + clippy + test + build`); the `compatibility` workflow's upgrade check
  from 0.22.0 passed on the same commit.

## What this does not show

- One CPU model and one model of 0.99 GB on a store on the same host. The
  fetch from S3 in a region, and models of tens of GB, are not measured: the
  copy scales with size and node disk (ADR-0033, out of scope).
- The OMS warning `Key 22f4caec... failed to verify root`, printed on every
  run, signing included, comes from the 1.1.1 image's TUF client while it
  updates Sigstore's trust root (cause not traced here); the update still
  succeeds: verification passed with the right signer and failed with any
  other. To recheck at the next `model_signing` release.
