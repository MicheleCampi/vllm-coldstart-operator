# ADR-0031: A warmup with the shape of real traffic

Status: Accepted; unit-tested; CRD bounds checked by the API server in CI;
measured on kind (`docs/evidence/warmup-shape-2026-12-05.md`, protocol
committed before the first run): H2 and H4 hold, H1 and H3 refuted as
written
Date: 2026-12-05

## Context

"Ready means warm" is the operator's promise (ADR-0002): a pod is Ready
only when a client's first request no longer pays the server's one-time
costs. Since v0.16.0 a startup probe sends a completion before readiness is
checked; since v0.17.0 it sends a one-sentence prompt with 16 tokens, so
decode runs too (vLLM CPU v0.34.0 pays a first-use cost in decode as well
as prefill). The CI job `first request after Ready on vLLM CPU` checks it
with a request of the same kind ("Kubernetes is", 32 tokens).

Real traffic does not look like that. The Azure LLM inference trace that
eks-llm-inference-platform replays (`experiments/trace-replay`, conv file)
has a median context of 1020 tokens and a median output of 129, and its
clients stream. On the vLLM CPU image in eager mode one-time costs follow
the work's shape (the 1-token probe of v0.16.0 left decode cold, found only
when v0.34.0 moved the cost). Whether a long prefill still pays one after
the 16-token probe was not known. Live A-030 also had to warm its own probe
by hand (eks-llm-inference-platform #124), though that cause was the
network policy agent, not vLLM.

## Facts that constrain the design

1. A pod's readiness is gated by the startup probe: Kubernetes runs
   readiness only after the startup probe has passed once.
2. The probe is an exec of `python3` in the vLLM image, with a 120 s
   timeout per attempt; a failed attempt is retried and the server keeps
   whatever it warmed.
3. Changing the probe command changes the pod template, and every pod
   rolls.
4. Only the platform knows its traffic: prompt and output lengths, API
   (completions or chat), streaming.
5. A request longer than `--max-model-len` is refused by the server, and a
   probe that always fails keeps the pod out of the Service until the
   1 h startup budget restarts it.

## Decision

1. **`spec.warmupRequests`**, optional, at most 4: each entry gives the API
   (`Completions`, the default, or `ChatCompletions`), `promptTokens`
   (1-131072), `maxTokens` (1-8192) and `stream`. The probe sends them in
   order, each asking for exactly `maxTokens` (`min_tokens`, `ignore_eos`)
   so decode runs every step, all within one 110 s deadline inside the
   probe's 120 s.
2. **The prompt is built in the pod**, from a fixed word list, `promptTokens`
   words long; the spec is passed to the script as JSON. A 100k-token
   prompt does not grow the pod template or the object in etcd. Words are
   not tokens: the length is about one token per word on common
   tokenizers, and the experiment records the measured `prompt_tokens`.
3. **Unset keeps the v0.20.0 probe byte for byte** (unit test against the
   literal v0.20.0 script), so an upgrade rolls no pod: a change in
   behaviour is something a platform asks for, never a side effect of an
   upgrade.
4. **The API server checks the bounds** (CRD schema: item count, lengths,
   API enum), so a spec that cannot be a request is refused at apply time.
   The context window is not checked: it lives in `extraArgs` and the
   model's config; a request that does not fit shows as a pod that never
   becomes Ready, with the probe's error in its events.
5. **Measured before it is claimed**: first-request TTFT with and without
   the field on kind, hypotheses written before the first run.

## Consequences

- A platform declares its traffic shape once per service; the first client
  after Ready is served like the hundredth, for that shape.
- Time to Ready grows by the duration of the warmup requests; the
  experiment publishes that price (H3).
- Fleet children keep the built-in request until a fleet asks for a shape.
- The probe runs inside the serving container: requests count in vLLM's
  own metrics (`vllm:request_success_total`, TTFT histograms) as before.
- Not decided here: deriving the shape from observed traffic (the
  operator's metrics already see it), and a warmup for GPU and CUDA graphs,
  which this experiment does not measure.

## Evidence

`docs/evidence/warmup-shape-2026-12-05.md`, run 2 (47574907270, one Intel
Xeon 6975P-C and one AMD EPYC 7763 runner, 6 reps per arm), shape 1087
prompt tokens streamed, 128 output tokens:

- Without the field the first request waited 1.98-2.37 x the steady time
  to first token (Intel 1.82-1.85 s against 0.91-0.93 s; AMD 173-185 s
  against 78 s). H1 (>= 2.0 in 5 of 6) is refuted as written: three Intel
  reps were at 1.98-2.00.
- With the field it was 1.00-1.12 x in 6 of 6 reps (H2 holds).
- Time to Ready: +8 s on Intel, +290 s on AMD (H3, <= 60 s, refuted on
  AMD): the cold cost moves from the first client to the pod's start.
- 0 errors in 72 requests, 0 restarts (H4 holds). Runs 1 and 1b
  (incomplete, published) agree.

So the option is worth setting where a pod joins a service already
serving (rolling update, scale-out, node replacement), and is not a cut in
waiting for a scale from zero, where the client waits for Ready anyway.

## Postscript 2026-12-06: the warmup was greedy, clients sample

The compatibility matrix of ADR-0032 found that a first request after Ready
still took 2.1-3.1x the second with `warmupRequests` set, even when the
list included that request's shape. The warmup sent its requests with
`temperature: 0`; clients, and the default probe, sample with the server's
defaults (for Qwen2.5: temperature 0.7, top-k 20, repetition penalty 1.1),
so the sampling path stayed cold. This experiment measured greedy clients
(`hack/warmup-shape/measure.py`), so its results hold for greedy clients
and could not show it. From 0.22.0 the warmup sets no sampling parameter:
first/second 1.00-1.02 on vLLM v0.32.0-v0.34.0
(`docs/evidence/distribution-2026-12-06.md`). The evidence above is not
changed.
