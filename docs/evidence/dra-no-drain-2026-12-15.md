# Evidence: no drain for a pod evicted from a faulty device (0.28.0), 2026-12-15

Pull request #116, head `82a689e` (with #117 merged), workflow `compatibility` run
[49642351005](https://github.com/MicheleCampi/vllm-coldstart-operator/actions/runs/49642351005),
GitHub-hosted `ubuntu-24.04` runner (AMD EPYC 9V74, AVX-512), kind v0.33.0,
Kubernetes v1.37.0, DRA example driver v0.5.0 with two simulated GPUs. All
40 checks of the pull request green. Protocol: `hack/distribution/dra-check.sh`
(ADR-0037 H1-H4, ADR-0038 H5 with amendment 1).

## Result

| | 0.27.0 (run 49092144763) | 0.28.0 (this run) |
|---|---|---|
| H5: evicted pod gone after the taint | 117 s (110 s pre-stop drain) | **23 s, holds** (threshold 30 s) |
| Replacement Ready and 200 after the taint | 120 s | 73 s |
| H1 claim, H2 fault, H3 no healthy device, H4 repair | hold | **hold** (H4 71 s) |

Result line: `{"vllm": "v0.35.0", "h1": true, "h1_ready_s": 70, "h2": true, "evict_s": 0, "gone_s": 23, "recover_s": 73, "h3": true, "evict_3_s": 77, "says_s": 0, "h4": true, "repair_s": 71, "h5": true}`

## On the tag (run 49650017127, `v0.28.0`, Intel Xeon 6975P-C)

**H5 refuted on this run: gone after 37 s**, above the 30 s threshold. H1-H4
held, and the replacement was Ready with 200 66 s after the taint. The
threshold stays as written: across the three runs of the final code, H5 held
twice (23 s, 23 s) and failed once (37 s). Against 117 s the drain is gone,
but the 30 s bound is not met reliably. Between the drain's 15 s floor and the
pod's removal, the time is vLLM CPU's own exit after SIGTERM plus the kubelet,
and it varies by runner. Not tuned after the fact. The next step is to measure
that exit time separately before any change to the floor or the threshold.

## The runs before it

- Run 1 (`6cc8fe8`, only the shortened deletion): **H5 refuted**, gone after
  118 s. The operator re-deleted the pod with a 5 s grace within a second of
  the taint (logged), but the Kubernetes 1.37 kubelet does not interrupt a
  pre-stop hook that is already running when the grace period shrinks. Only
  Kubernetes' main branch does. H1-H4 held.
- Amendment 1 (ADR-0038): on replicas with `deviceClassName`, the pre-stop
  hook drains until vLLM has nothing running or waiting, after at least 15 s
  and at most 110 s. Run 2 (`aa7f2a4`) applied it to every replica, and the
  "upgrade from the previous release" job failed because every service rolled.
  Run 3 (`59f7bd1`) scoped it to DRA replicas: H1-H5 hold, gone in 23 s.
- The signed-weights job failed on run 3 on H1 (S reps restarted once). The
  same restart showed on `main` (run 49624746117, U rep 6). The cause was in
  the test: a force delete left the old container running beside the next rep.
  #117 waits for it (0 restarts in 6 reps).

## Not proven here

- A real GPU. On GKE L4 the same drain took 110 s of a 204 s repair (gke
  live A-033, finding F11). The next paid live measures it there.
- Kubelets that interrupt the hook (the shortened deletion is kept for them).
