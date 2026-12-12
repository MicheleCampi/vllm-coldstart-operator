# Security policy

## Reporting a vulnerability

Please report security issues privately, through GitHub's
[private vulnerability reporting](https://github.com/MicheleCampi/vllm-coldstart-operator/security/advisories/new)
for this repository, not in a public issue or pull request.

Include what is affected (the operator image, the Helm chart, the CRDs or the generated workloads), the version or commit, how to reproduce
it, and the impact you see. One maintainer reads these reports:

- acknowledgement within 3 working days (CET);
- a first assessment, with severity and next steps, within 10 working days;
- a fix or mitigation released as soon as it is ready, with a GitHub
  security advisory that credits the reporter unless they prefer otherwise.

Please allow up to 90 days before public disclosure, or less once a fix is
released.

## Supported versions

Only the latest release receives fixes (0.26.x on 2026-12-12). Releases are signed with cosign (keyless) and carry SLSA provenance; verify them as `docs/QUICKSTART.md` shows before installing.

## How this repository is kept

- Every third-party action and image is pinned by commit SHA or digest;
  Renovate proposes updates, a maintainer reviews and merges them.
- The [OpenSSF Scorecard](https://scorecard.dev/viewer/?uri=github.com/MicheleCampi/vllm-coldstart-operator)
  of this repository is published on every push to `main` and weekly.

