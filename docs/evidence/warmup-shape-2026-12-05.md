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

## Run 2

Pending (job timeout 150 min, same protocol).
