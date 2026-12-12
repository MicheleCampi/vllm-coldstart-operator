# ADR-0035: Standard conditions next to the phase

Status: Accepted; unit-tested; end to end on kind in CI (job `e2e`, step
"Standard conditions follow a stuck rollout and its recovery")
Date: 2026-12-12

## Context

ADR-0034 made the phase honest (Ready only once the current spec serves, new
phase `Updating`) and left conditions "a later step": every reader in this
repository read the phase. Two things make that later step now.

- **Readers outside this repository.** A VllmService is read by tools that
  know nothing of its phases: `kubectl wait --for=condition=Ready`, Flux and
  kpt health checks (the kstatus library), Argo CD health scripts, the
  model-promotion-bridge controller. The Kubernetes API conventions ask for
  `status.conditions` in the shape of `metav1.Condition` for exactly this
  reason; a phase is a string only this operator can interpret.
- **A message that misled.** In 0.24.0 an `Updating` service whose new pod
  never started said "1/1 replicas ready; 1/1 on the current spec": the
  second number is the Deployment's `updatedReplicas`, pods *created* on the
  current spec, started or not. Next to "1/1 ready" it read as if the new
  spec served (model-promotion-bridge e2e, 2026-12-07). And "rollout stuck"
  appeared only after the Deployment's 600 s default, which no service could
  change, so a stuck promotion could not be tested in a reasonable time.

## Decision

1. **`status.conditions`, a list-map keyed by `type`, in the shape of
   `metav1.Condition`** (`type`, `status`, `reason`, `message`,
   `lastTransitionTime`, `observedGeneration`). Three types, those kstatus
   reads, so generic tooling needs no knowledge of this operator:
   - `Ready`: True with reason `Serving` exactly when the phase is Ready.
     False otherwise, with reason `NoReplicaReady`, `Warming`, `RollingOut`
     or `RolloutStuck`.
   - `Reconciling` ("abnormal-true"): True while the service moves towards
     its spec (Pending, Warming, Updating) and nothing is stuck.
   - `Stalled` ("abnormal-true"): True with reason `ProgressDeadlineExceeded`
     when the Deployment says the rollout made no progress within its
     deadline. Then `Reconciling` is False: waiting will not fix it.
   All three are always written, so `--for=condition=Stalled=False` has
   something to read. `lastTransitionTime` moves only when a condition's
   status changes; `observedGeneration` is the VllmService generation.
2. **The phase stays** (printer column, fleet, warmth, runbooks), computed as
   in ADR-0034; the conditions are derived from the same inputs, so they
   cannot disagree with it.
3. **The rollout message says what the Deployment knows**, in the order of
   `kubectl rollout status`: the controller has not seen the new spec; N of
   M new replicas created; N replicas of the previous spec still running;
   N of M updated replicas available. The Deployment does not say which of
   its ready replicas are old and which are new, so the message no longer
   suggests it.
4. **`spec.progressDeadlineSeconds`** (optional, 30-86400, API server
   enforced) passes to the Deployment. Unset keeps 600 s and does not roll
   any service. Raise it for models whose cold start is long; lower it
   where a stuck promotion must surface sooner, as in CI (30 s).

## Consequences

- `kubectl wait --for=condition=Ready vllmservice/x` works, and the
  quickstart uses it. Flux, kpt and Config Sync read the service's health
  without a custom check; Argo CD needs a three-line health script that
  reads `Ready` and `Stalled` (none ships today).
- model-promotion-bridge can read `Ready` and its reason instead of the
  phase string (its next release).
- A stuck rollout is now provable end to end in CI in about a minute, with
  the previous spec still serving through it.
- New optional spec and status fields: apply the new CRDs. Services do not
  roll (the Deployment template is unchanged).

## Alternatives not taken

- **`Available` and `Progressing` like a Deployment.** Familiar names, but
  `Progressing=True` with reason `NewReplicaSetAvailable` when nothing moves
  is a Deployment idiom that generic tools do not interpret; kstatus does
  not read them on custom resources.
- **Drop the phase.** Clean, but breaks every reader that exists for no gain
  to a new one; the phase becomes a convenience over the conditions.
- **Count ready pods of the current template** by listing ReplicaSets or
  pods: an exact message, at the price of read access to ReplicaSets or
  pods cluster wide and one more list per reconcile. The conditions carry
  the decision; the message only needs to be true.
- **Conditions on FleetService too.** Same idea, other readers; a later
  step, kept out to keep this change one decision.
