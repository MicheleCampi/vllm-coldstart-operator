# Warmup with the shape of real traffic: protocol (ADR-0031)

Written on 2026-12-05, before any run of this experiment. Results go to
`docs/evidence/warmup-shape-<date>.md`; changes to this protocol after the
first run are dated amendments at the end, never edits.

## Question

Since v0.17.0 the startup probe sends one fixed request before a serving pod
can be Ready: a 7-word prompt, 16 tokens, non-streaming `/v1/completions`.
The CI job `first request after Ready on vLLM CPU` checks the first request
after Ready with a prompt of the same kind ("Kubernetes is", 32 tokens).
Real traffic is longer. The Azure LLM inference trace that
eks-llm-inference-platform replays (`experiments/trace-replay`, conv file)
has a median context of 1020 tokens and a median output of 129 tokens, and
its clients stream. Does the first request with that shape still pay a
one-time cost after Ready, and does a warmup with that shape
(`spec.warmupRequests`, ADR-0031) remove it?

## Setup (fixed here)

- kind on a GitHub-hosted `ubuntu-24.04` runner; job `warmup shape` in
  `.github/workflows/ci.yml`, matrix of 2 jobs (order AB and BA).
- vLLM CPU image and model as the job `first request after Ready on vLLM
  CPU`: `vllm-openai-cpu:v0.34.0` by digest, Qwen2.5-0.5B-Instruct at
  revision `7ae5576`, offline, `warmupStrategy: Eager`, cpu 1, memory 6Gi,
  `--max-model-len 2048`, `VLLM_CPU_KVCACHE_SPACE=1`.
- The operator is the build of the PR under test, run on the runner.
- **Shape of a request** (the "real" request): streaming `/v1/completions`,
  prompt of 1024 words from a fixed list (`measure.py`, reported prompt
  tokens recorded from `usage`), `max_tokens` 128 with `min_tokens` 128 and
  `ignore_eos`, temperature 0. Each prompt starts with its own number, so
  no two prompts share a first cache block (prefix caching plays no part).
- **Arm A (before):** no `warmupRequests`. The pod gets the v0.20.0 probe,
  byte for byte (unit test `the_default_warmup_is_unchanged`).
- **Arm B (after):** `warmupRequests: [{promptTokens: 1024, maxTokens: 128,
  stream: true}]`.
- **One rep:** apply the VllmService, wait for phase Ready (time to Ready
  from apply), send 6 requests of the shape one after another through a
  port-forward to the Service, record TTFT (first streamed token) and end to
  end time of each, delete the service, wait for the pod to be gone.
- 3 reps per arm per job, alternating: job 1 A B A B A B, job 2 B A B A B A.
  6 reps per arm in all. The runner's CPU model and ISA are recorded with
  every number; on two different CPUs the jobs are read apart.
- **Metrics per rep:** `first` = TTFT of request 1; `steady` = median TTFT
  of requests 2-6; `ratio` = first / steady; `ready_s` = time to Ready.

## Hypotheses (pass/fail rules fixed here)

- **H1 (the gap exists, arm A):** ratio >= 2.0 in at least 5 of 6 arm A
  reps. Refuted: the v0.20.0 probe already makes Ready warm for this shape;
  the option ships as a guard for other shapes, said as such.
- **H2 (the fix, arm B):** ratio <= 1.5 in at least 5 of 6 arm B reps.
- **H3 (declared cost):** median `ready_s` of arm B minus median `ready_s` of
  arm A, per job, is at most 60 s. The difference is published either way:
  it is the price of the option.
- **H4 (nothing breaks):** 0 non-200 responses in all 72 requests, 0 pod
  restarts; without the field the Deployment is the v0.20.0 one (unit test),
  so an upgrade rolls no pod.

## Limits (said before)

- One model (0.5B), one CPU core, eager mode, vLLM CPU v0.34.0; GPU and
  CUDA graphs are not measured here. Absolute seconds depend on the runner
  CPU (AMX on Intel, AVX2 only on AMD: CHANGELOG 0.17.0).
- One shape, the trace median. A request much longer than the warmup may
  still pay a first-use cost; not tested.
- The prompt length is in words; tokens per word depend on the tokenizer,
  so the reported `prompt_tokens` is the measured value.

## Amendment 1 (2026-12-05 22:10 UTC, after run 1, before run 2)

Run 1 (47567615077) was stopped by the job's 75 min timeout after 4 of 6
reps in each job: both runners were AMD EPYC 7763 (AVX2 only), where one
request of the shape takes ~93 s and an arm B rep ~10 min. Its 8 + 8 reps
are published as measured (`docs/evidence/warmup-shape-2026-12-05.md`); the
pass/fail rules are applied to a complete run only. Change: job timeout
150 min; `report.py` says "incomplete" below 6 reps per arm instead of
applying the rule. Hypotheses, thresholds, shape and order are unchanged.
Run 2 is the protocol's run.

## Amendment 2 (2026-12-06, after run 2)

Every push to the PR started a run (the `pull_request` path filter matches
the whole PR diff): run 1b (47570888490) started that way and is published.
The workflow now runs only on demand (`workflow_dispatch`, from `main`).
No change to the protocol.
