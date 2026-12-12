# ADR-0036: Non-root serving, for namespaces that enforce Pod Security restricted

Status: Accepted; unit-tested; end to end on kind in CI (workflow
`compatibility`, job "Pod Security restricted", protocol
`hack/distribution/pod-security-check.sh`, H1 and H2)
Date: 2026-12-12

## Context

The Pod Security Standards are the built-in admission check of Kubernetes,
set per namespace with a label. `restricted` is the level a hardened cluster
enforces on workload namespaces (the CIS benchmark and most platform
baselines ask for it); the author's EKS and GKE platforms only warn and
audit at `restricted` on team namespaces, because the served pods could not
pass it.

Since its threat model (T5), the operator gives every container no
privilege escalation, no capabilities and the runtime-default seccomp
profile. What `restricted` adds and the operator did not set is
`runAsNonRoot: true`: the image is the user's, and `vllm/vllm-openai` runs
as root. Setting a user id is not enough on its own. The engine writes under
its home (Hugging Face cache, vLLM and torch caches), and the image's home is
`/root`; and torch calls `getpass.getuser()`, which fails for a user id with
no entry in the image's `/etc/passwd` unless `USER` or `LOGNAME` is set.

A pod refused at admission was also hard to see: the ReplicaSet reports
`FailedCreate` in the namespace's events, while the VllmService said only
that no replica was ready, and from 0.25.0 that the rollout was stuck.

## Decision

1. **`spec.runAsUser`** (optional, at least 1). When set, the operator makes
   the pod pass `restricted`:
   - pod `securityContext`: `runAsNonRoot: true`, `runAsUser`, `runAsGroup`
     and `fsGroup` all that id, seccomp `RuntimeDefault`;
   - every container, init containers of a signed model included:
     `runAsNonRoot: true` next to the T5 settings;
   - a writable home, an emptyDir at `/home/vllm`, mounted in every
     container, with `HOME`, `USER=vllm` and `LOGNAME=vllm`; `spec.env`
     cannot override those three then;
   - `modelCacheHostPath` is mounted under that home. It stays a hostPath
     volume, which `restricted` refuses whatever the user: a service that
     wants `restricted` loads its weights from the Hub or from a signed
     `s3://` copy (ADR-0033), both on emptyDirs.
   Unset, nothing changes: same pod as 0.25.0, admitted at `baseline`.
2. **The refusal reads on the service.** When the Deployment reports
   `ReplicaFailure` (pods could not be created: Pod Security, a quota), its
   message is appended to the status message: "...; pods not created: pods
   "..." is forbidden: violates PodSecurity "restricted:latest": ...". With
   ADR-0035 a refused rollout ends `Stalled=True` with that reason, so
   `kubectl get vllmservice` and any kstatus reader show why.

## Alternatives not taken

- **Always run as a fixed non-root user.** Breaks every image that needs
  root, and changes the pod of every existing service on upgrade (a roll of
  every model). Opt-in keeps 0.25.0 services as they are.
- **A `podSecurityContext` passthrough.** Gives full control but leaves the
  home, the environment and the cache path to each user, which is where a
  non-root vLLM actually fails. A user id is the one decision; the rest
  follows from it.
- **A namespace-level default in the operator.** The namespace label already
  says what is enforced; the operator does not read it, so the behaviour of
  a service does not depend on where it is applied.

## Consequences

- Hardened clusters can enforce `restricted` on model namespaces; the
  operator's own namespace already passed it (chart: non-root, read-only
  root filesystem, no capabilities), which the CI job now checks too.
- Not proven end to end here: the signed-model init containers under
  `runAsUser` (unit-tested; their `aws` and `model_signing` write only to
  the home and the model volume), and GPU images, which run as root in the
  same way and take the same settings.
