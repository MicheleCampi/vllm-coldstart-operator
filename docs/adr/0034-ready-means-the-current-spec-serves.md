# ADR-0034: Ready means the current spec serves, not only that a replica is ready

Status: Accepted; unit-tested; end to end in model-promotion-bridge's e2e on
kind (its hypothesis H3 now expects the promotion to read not Ready while the
previous revision serves)
Date: 2026-12-07

## Context

Until 0.23.0 a VllmService's phase came from one number, the Deployment's
ready replicas (`phase_for`): Ready when ready replicas reach `spec.replicas`.
The Deployment rolls out a new spec with `maxSurge 1, maxUnavailable 0`, so
while the new pod starts the old one keeps serving, which is what we want.
But the phase cannot tell the two apart.

model-promotion-bridge's e2e on kind found it (its finding F1, 2026-12-07): a
promotion pointed the VllmService at weights changed after signing; the new
pod stopped in `model-verify` (ADR-0033) and stayed in `Init:Error`, the
previous revision kept serving, and the VllmService read `Ready`, "1/1
replicas ready and warm". The bridge, which mirrors that phase, read Ready
too. Someone reading either would believe the new revision was in production.

## Decision

1. **Ready also needs the rollout of the current spec to be complete**, as
   `kubectl rollout status` decides it: the Deployment controller observed
   the current template, every desired replica runs it and is available, and
   no pod of an older template is left (`Rollout::complete`).
2. **New phase `Updating`**: replicas are ready but the rollout is not
   complete. The message says how many replicas run the current spec, and
   adds "rollout stuck (ProgressDeadlineExceeded)" when the Deployment says
   so (default deadline, 600 s). With no ready replica the phase stays
   Pending or Warming as before.
3. **Status carries `observedGeneration`, `readyReplicas`,
   `updatedReplicas`.** `observedGeneration` is the VllmService generation the
   status was computed for: a client that just changed the spec reads Ready
   as "my spec serves" only once it reaches its generation. This is the
   convention of Deployments and of most controllers.
4. **FleetService keeps counting an Updating child as ready**: the fleet
   counts serving capacity, and an Updating child serves. Warmth (ADR-0011)
   reads Updating as Warm for the same reason. Only the VllmService's own
   phase got stricter.

## Consequences

- `kubectl wait --for=jsonpath='{.status.phase}'=Ready` after a spec change
  now waits for the change itself, not for any ready pod.
- A rollout that cannot finish is visible on the resource, without reading
  pods.
- Clients that treated "Ready" as "something serves" should accept Updating
  too; in this repository only the fleet did, and it does.
- New optional status fields: apply the new CRDs. Services do not roll (the
  Deployment template is unchanged).

## Alternatives not taken

- Keep Ready and add a condition `RolloutComplete`: the standard shape for
  new controllers (conditions over phases), but every reader here (fleet,
  bridge, runbooks, quickstart) reads the phase; a phase that lies is the
  defect, so the phase is what changes. Conditions remain a later step.
- Set `progressDeadlineSeconds` per service: cold starts on GPU take minutes
  and vary by model; the default stays, and the message reports it.
