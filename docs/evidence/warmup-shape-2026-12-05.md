# Warmup with the shape of real traffic (ADR-0031): evidence

Protocol: `hack/warmup-shape/README.md`, committed in 28d865d before any
run; amendment 1 dated there. Shape: streaming `/v1/completions`, 1087
prompt tokens (1024 words, measured by vLLM), 128 output tokens.

## Run 1 (47567615077, 2026-12-05): incomplete, published as measured

Both jobs ran on AMD EPYC 7763 runners (AVX2 only, 4 vCPU, 15 GiB) and were
stopped by the 75 min job timeout after 4 of 6 reps. The protocol's rules
apply to a complete run (amendment 1): these numbers are not a verdict.

| job | rep | arm | ready s | first TTFT s | steady TTFT s | ratio | prompt tokens | non-200 | restarts |
|---|---|---|---|---|---|---|---|---|---|
| ABABAB | 1 | A | 181 | 168.947 | 77.641 | 2.18 | 1087 | 0 | 0 |
| ABABAB | 2 | B | 466 | 77.536 | 77.539 | 1.0 | 1087 | 0 | 0 |
| ABABAB | 3 | A | 184 | 169.103 | 77.563 | 2.18 | 1087 | 0 | 0 |
| ABABAB | 4 | B | 466 | 77.586 | 77.573 | 1.0 | 1087 | 0 | 0 |
| BABABA | 1 | B | 480 | 77.786 | 77.901 | 1.0 | 1087 | 0 | 0 |
| BABABA | 2 | A | 193 | 173.603 | 78.189 | 2.22 | 1087 | 0 | 0 |
| BABABA | 3 | B | 467 | 77.869 | 77.835 | 1.0 | 1087 | 0 | 0 |
| BABABA | 4 | A | 188 | 178.447 | 78.088 | 2.29 | 1087 | 0 | 0 |

What run 1 shows, to be confirmed by run 2:

- **Without the field (arm A, the v0.20.0 probe)** the first request of the
  shape waited 169-178 s for its first token against 78 s for the next five:
  2.2-2.3 x, in 4 of 4 reps. Its end to end time was 276-300 s against 93 s.
  The 16-token probe leaves a long prefill cold.
- **With `warmupRequests` (arm B)** the first request was 1.00 x the next
  five in 4 of 4 reps: Ready meant warm for that shape.
- **The price:** time to Ready grew from 181-193 s to 466-480 s (+283 s,
  medians per job), about the end to end time arm A's first client paid.
  The cost moved from the first user to the pod's start, it did not vanish.
  Against the protocol's 60 s this would refute H3 on these runners.
- **The probe's deadline:** the first warmup request needed ~275 s, more
  than the probe's 110 s; the attempt timed out, the probe retried, the
  server kept what it had warmed and the retry passed (~93 s). As
  designed (ADR-0031, fact 2), but a shape whose warm request takes more
  than 110 s would never pass: the limit is in the CRD's description.
- 0 non-200 in 48 requests, 0 restarts.
- Steady TTFT of 78 s for 1087 tokens is the AVX2-only CPU path of vLLM
  CPU v0.34.0 (CHANGELOG 0.17.0: AMD runners are 10-20 x slower than Intel
  AMX ones); absolute seconds do not transfer to Intel or GPU.

## Run 1b (47570888490): unplanned, published as measured

Started by the push of e99e054 (ADR text and version only): the workflow's
`pull_request` path filter matches the whole PR, so every push started a
run. Same protocol as run 1. Job ABABAB got an Intel Xeon 6975P-C runner
(AMX) and finished 6 reps; job BABABA got an AMD EPYC 7763 and was stopped
by the 75 min timeout after 4. Not a verdict (amendment 1).

Intel, ABABAB:

| job | rep | arm | ready s | first TTFT s | steady TTFT s | ratio | prompt tokens | non-200 | restarts |
|---|---|---|---|---|---|---|---|---|---|
| ABABAB | 1 | A | 53 | 2.081 | 1.144 | 1.82 | 1087 | 0 | 0 |
| ABABAB | 2 | B | 62 | 1.282 | 1.134 | 1.13 | 1087 | 0 | 0 |
| ABABAB | 3 | A | 53 | 2.035 | 1.082 | 1.88 | 1087 | 0 | 0 |
| ABABAB | 4 | B | 61 | 1.169 | 1.1 | 1.06 | 1087 | 0 | 0 |
| ABABAB | 5 | A | 52 | 1.904 | 0.932 | 2.04 | 1087 | 0 | 0 |
| ABABAB | 6 | B | 55 | 1.006 | 0.905 | 1.11 | 1087 | 0 | 0 |

AMD, BABABA:

| job | rep | arm | ready s | first TTFT s | steady TTFT s | ratio | prompt tokens | non-200 | restarts |
|---|---|---|---|---|---|---|---|---|---|
| BABABA | 1 | B | 470 | 77.669 | 77.66 | 1.0 | 1087 | 0 | 0 |
| BABABA | 2 | A | 188 | 169.94 | 77.791 | 2.18 | 1087 | 0 | 0 |
| BABABA | 3 | B | 473 | 77.793 | 77.735 | 1.0 | 1087 | 0 | 0 |
| BABABA | 4 | A | 189 | 170.945 | 77.964 | 2.19 | 1087 | 0 | 0 |

## Run 2 (47574907270): the protocol's run

Job ABABAB on AMD EPYC 7763 (AVX2 only), job BABABA on Intel Xeon 6975P-C
(AMX, AVX-512), 4 vCPU and 15 GiB each; 6 reps per job, 6 per arm.

| job | rep | arm | ready s | first TTFT s | steady TTFT s | ratio | prompt tokens | non-200 | restarts |
|---|---|---|---|---|---|---|---|---|---|
| ABABAB | 1 | A | 193 | 173.232 | 77.763 | 2.23 | 1087 | 0 | 0 |
| ABABAB | 2 | B | 495 | 78.101 | 78.056 | 1.0 | 1087 | 0 | 0 |
| ABABAB | 3 | A | 193 | 177.157 | 77.813 | 2.28 | 1087 | 0 | 0 |
| ABABAB | 4 | B | 483 | 78.013 | 77.991 | 1.0 | 1087 | 0 | 0 |
| ABABAB | 5 | A | 190 | 184.514 | 77.848 | 2.37 | 1087 | 0 | 0 |
| ABABAB | 6 | B | 479 | 77.643 | 77.689 | 1.0 | 1087 | 0 | 0 |
| BABABA | 1 | B | 61 | 0.97 | 0.898 | 1.08 | 1087 | 0 | 0 |
| BABABA | 2 | A | 47 | 1.833 | 0.917 | 2.0 | 1087 | 0 | 0 |
| BABABA | 3 | B | 55 | 0.987 | 0.88 | 1.12 | 1087 | 0 | 0 |
| BABABA | 4 | A | 47 | 1.846 | 0.932 | 1.98 | 1087 | 0 | 0 |
| BABABA | 5 | B | 55 | 0.973 | 0.875 | 1.11 | 1087 | 0 | 0 |
| BABABA | 6 | A | 48 | 1.817 | 0.914 | 1.99 | 1087 | 0 | 0 |

Verdicts, by the rules as written:

- **H1 refuted** (4 of 6 arm A reps at ratio >= 2.0, rule >= 5). The gap is
  there on both CPUs, but on Intel it sits on the threshold: 1.98, 1.99,
  2.00 (first token 1.82-1.85 s against 0.91-0.93 s). On AMD it is
  2.23-2.37 (173-185 s against 78 s). The threshold was ours; it stays.
- **H2 holds** (6 of 6 arm B reps at ratio <= 1.5: 1.00 on AMD, 1.08-1.12
  on Intel). With `warmupRequests` set to the traffic's shape the first
  request is served like the next five.
- **H3 refuted** (per job: Intel +8 s, holds; AMD +290 s, 193 -> 483 s).
  The warmup moves the first client's cold cost into the pod's start;
  where that cost is large, Ready comes minutes later.
- **H4 holds**: 0 non-200 or empty answers in 72 requests, 0 restarts;
  without the field the probe is v0.20.0's byte for byte (unit test).

## Reading

- The 16-token probe of v0.17.0 left a long prefill cold on vLLM CPU
  v0.34.0 eager: the first 1087-token request paid 2x the steady TTFT on
  every CPU in every run (15 of 15 arm A reps at 1.82-2.37 across runs 1,
  1b, 2). A warmup with the request's shape removed it in 15 of 15 arm B
  reps (1.00-1.13).
- The price is time to Ready: +8 s on Intel AMX, +283-290 s on AMD AVX2.
  The option suits pods that join a service already serving (rolling
  update, scale-out, node replacement): Ready later costs nothing a client
  sees, the first client served is warm. For a scale from zero, where the
  client is already waiting for Ready, it moves the wait, it does not cut
  it.
- On AMD the first warmup request (~275 s end to end) exceeded the probe's
  110 s deadline; the probe retried and the server kept its warm state, as
  designed. A shape whose warm request alone takes over 110 s would never
  pass: stated in the field's description and in ADR-0031.
- Absolute seconds are vLLM CPU v0.34.0, Qwen2.5-0.5B, one shape; GPU and
  CUDA graphs are not measured.
