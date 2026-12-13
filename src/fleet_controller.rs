//! Fleet controller: reconciles `FleetService` into a set of owned
//! `VllmService` objects, one per replica, each pinned to a node chosen by
//! the pure placement planner.
//!
//! Design (ADR-0003 / ADR-0004):
//! - The controller owns *policy*: it reads `NodeState` objects (warmth,
//!   utilisation, load), converts them to the pure `NodeCandidate` input, and
//!   calls `plan_initial_placements` to choose one node per slot.
//! - The default scheduler owns *mechanism*: each owned `VllmService` carries
//!   `node_name`, which `build_deployment` translates into a
//!   `kubernetes.io/hostname` nodeSelector. The scheduler still does resource
//!   fit, admission and taint/toleration before binding.
//!
//! Node changes are observed two ways: every reconcile lists `NodeState`
//! fresh and plans from that snapshot, and a `.watches(NodeState)` mapper
//! (ADR-0005 dec.4) wakes the fleet reactively on a preemption notice instead
//! of waiting for the requeue interval.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;
use k8s_openapi::api::core::v1::Node;
use kube::{
    api::{Api, DeleteParams, ListParams, ObjectMeta, Patch, PatchParams},
    runtime::{
        controller::{Action, Controller},
        reflector::ObjectRef,
        watcher,
    },
    Client, Resource, ResourceExt,
};
use serde_json::json;
use tracing::{info, warn};

use vllm_coldstart_operator::fleet_placement::{
    derive_warmth, has_capacity_for, matches_node_pool, select_replacement_node, warmer,
    NodeCandidate,
};
use vllm_coldstart_operator::fleet_planning::plan_initial_placements;
use vllm_coldstart_operator::fleet_types::{
    fleet_phase_for, fleet_selector, placement_phase_for, surplus_hysteresis, FleetService,
    FleetServiceStatus, NodeState, PlacementDecisionInputs, PlacementStatus, PlacementStrategy,
    FLEET_LABEL,
};
use vllm_coldstart_operator::metrics::Metrics;
use vllm_coldstart_operator::reconcile_timeout::{bounded, RECONCILE_TIMEOUT};
use vllm_coldstart_operator::{VllmService, VllmServiceSpec};

/// Field manager for server-side apply of owned VllmService objects. Distinct
/// from the VllmService reconciler's manager so the two do not contend on
/// shared object fields: the fleet owns the child spec, the VllmService
/// reconciler owns the child status.
const FLEET_MANAGER: &str = "fleet-controller";

/// Requeue cadence. Matches the VllmService reconciler's steady-state requeue
/// so fleet-level and service-level loops observe on the same clock.
const REQUEUE: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum FleetError {
    #[error("Kube API error: {0}")]
    Kube(#[from] kube::Error),
    #[error("FleetService is missing its namespace")]
    MissingNamespace,
    #[error("reconcile did not finish within {0:?}")]
    Timeout(Duration),
}

impl FleetError {
    fn metric_label(&self) -> &'static str {
        match self {
            FleetError::Kube(_) => "kube",
            FleetError::MissingNamespace => "missing_namespace",
            FleetError::Timeout(_) => "timeout",
        }
    }
}

pub struct FleetContext {
    pub client: Client,
    pub metrics: Metrics,
}

/// Convert a cluster `NodeState` into the pure `NodeCandidate` the planner
/// consumes. The node name comes from metadata; the three placement signals
/// come from `.status`, which is `Option` on a CustomResource — a node that
/// has never been reported yet has no status and is skipped by the caller.
/// ADR-0008 D2: `now` is passed in rather than read here, and read once per
/// reconcile by the caller. Two candidates built moments apart from the same
/// instant then carry comparable ages, and the comparator stays a pure function
/// of its inputs.
fn age_secs(observed_at: Option<&String>, now: Timestamp) -> Option<i64> {
    let t = observed_at?;
    // An unparseable timestamp yields None, which under a configured horizon
    // ranks as never observed. Silently treating it as fresh would let a
    // malformed status outrank a correctly reported stale one.
    let parsed: Timestamp = t.parse().ok()?;
    Some(now.duration_since(parsed).as_secs())
}

/// ADR-0008 D1: what the planner ranked on for the node it chose, recorded as
/// the comparator saw it. The horizon is applied here for the same reason it is
/// applied in the comparator: a signal the reporter published but D2 expired did
/// not inform the decision, so reporting it would describe an input the planner
/// never had.
fn decision_inputs(
    candidates: &[NodeCandidate],
    node: &str,
    strategy: &PlacementStrategy,
    horizon_secs: Option<i64>,
) -> Option<PlacementDecisionInputs> {
    let c = candidates.iter().find(|c| c.name == node)?;
    let fresh = |v: Option<f32>, age: Option<i64>| -> Option<f32> {
        match (horizon_secs, age) {
            (None, _) => v,
            (Some(_), None) => None,
            (Some(h), Some(a)) if a >= 0 && a <= h => v,
            _ => None,
        }
    };
    Some(PlacementDecisionInputs {
        strategy: format!("{strategy:?}"),
        warmth: Some(format!("{:?}", c.warmth)),
        tokens_per_joule: fresh(c.tokens_per_joule, c.tokens_per_joule_age_secs),
        kv_cache_hit_rate: fresh(c.kv_cache_hit_rate, c.kv_cache_hit_rate_age_secs),
        gpu_utilization: c.gpu_utilization,
        active_service_count: c.active_service_count,
    })
}

fn node_state_to_candidate(ns: &NodeState, now: Timestamp) -> Option<NodeCandidate> {
    let status = ns.status.as_ref()?;
    Some(NodeCandidate {
        name: ns.name_any(),
        own_replicas: 0,
        warmth: status.warmth.clone(),
        gpu_utilization: status.gpu_utilization,
        active_service_count: status.active_service_count,
        kv_cache_hit_rate: status.kv_cache_hit_rate,
        kv_cache_hit_rate_age_secs: age_secs(status.kv_cache_hit_rate_observed_at.as_ref(), now),
        tokens_per_joule: status.tokens_per_joule,
        tokens_per_joule_age_secs: age_secs(status.tokens_per_joule_observed_at.as_ref(), now),
    })
}

/// One candidate per node. NodeState is namespaced, so two with the same name
/// can coexist (the reporter writes in its own namespace; a manifest can create
/// one in another), and both used to become candidates for the same node.
/// Among those with a status, the one in the lexicographically first namespace
/// lends its signals, a choice that does not depend on the order the API server
/// lists them in. A preemption notice counts from any of them: `preempted` is
/// built from every NodeState.
fn candidates_by_node(states: &[NodeState], now: Timestamp) -> BTreeMap<String, NodeCandidate> {
    let mut sorted: Vec<&NodeState> = states.iter().collect();
    sorted.sort_by_key(|ns| (ns.name_any(), ns.namespace()));
    let mut out = BTreeMap::new();
    for ns in sorted {
        if let Some(c) = node_state_to_candidate(ns, now) {
            out.entry(c.name.clone()).or_insert(c);
        }
    }
    out
}

/// ADR-0011 D3: a Node the selector admits that has no NodeState with a
/// status. Every measured signal is absent rather than zero, and warmth is
/// Cold until D1 folds in what the cluster runs.
fn bare_candidate(name: String) -> NodeCandidate {
    NodeCandidate {
        name,
        own_replicas: 0,
        warmth: Default::default(),
        gpu_utilization: None,
        active_service_count: None,
        kv_cache_hit_rate: None,
        kv_cache_hit_rate_age_secs: None,
        tokens_per_joule: None,
        tokens_per_joule_age_secs: None,
    }
}

/// ADR-0011 D3: the candidates when a node pool selector is set. The Nodes it
/// admits, without those marked unschedulable (`spec.unschedulable`, what
/// `kubectl cordon` sets); each takes the signals of the NodeState of its name
/// when there is one, and is a bare candidate otherwise. Taints are left to
/// the scheduler: the operator cannot know the tolerations the final Pod gets.
fn selector_candidates(
    nodes: &[Node],
    selector: &BTreeMap<String, String>,
    mut by_node: BTreeMap<String, NodeCandidate>,
) -> Vec<NodeCandidate> {
    nodes
        .iter()
        .filter(|n| matches_node_pool(n.metadata.labels.as_ref(), selector))
        .filter(|n| {
            !n.spec
                .as_ref()
                .and_then(|s| s.unschedulable)
                .unwrap_or(false)
        })
        .map(|n| {
            let node = n.name_any();
            by_node
                .remove(&node)
                .unwrap_or_else(|| bare_candidate(node))
        })
        .collect()
}

/// Number of this fleet's own placements currently pinned to each node.
/// The controller knows where it has already placed; that knowledge must not
/// depend on an external reporter refreshing NodeState.activeServiceCount in
/// time. Rehearsal finding (item 4): with a stale reporter the replacement
/// co-located two placements on one node while a free warm spare existed.
fn own_placements_per_node(current: &BTreeMap<usize, String>) -> BTreeMap<String, i32> {
    let mut counts = BTreeMap::new();
    for node in current.values() {
        *counts.entry(node.clone()).or_insert(0) += 1;
    }
    counts
}

/// Build an owned VllmService for one placement: the fleet's model/template
/// plus the chosen node, pinned via node_name (ADR-0004). Name is
/// deterministic (`<fleet>-<index>`) so re-reconciles apply the same object
/// rather than creating duplicates.
fn build_owned_vllm_service(
    fleet: &FleetService,
    index: usize,
    node_name: &str,
) -> Result<VllmService, FleetError> {
    let fleet_name = fleet.name_any();
    let ns = fleet.namespace().ok_or(FleetError::MissingNamespace)?;
    let child_name = format!("{fleet_name}-{index}");

    let t = &fleet.spec.template;
    let spec = VllmServiceSpec {
        model: fleet.spec.model.clone(),
        replicas: 1,
        warmup_strategy: Default::default(),
        // ADR-0031: fleet children keep the built-in warmup request.
        warmup_requests: Vec::new(),
        image: t.image.clone(),
        gpu: t.gpu,
        health_path: t.health_path.clone(),
        runtime_class_name: t.runtime_class_name.clone(),
        extra_args: t.extra_args.clone(),
        cpu: t.cpu.clone(),
        // ADR-0029: fleets keep shared cores until a fleet asks otherwise.
        cpu_policy: Default::default(),
        memory: t.memory.clone(),
        model_cache_host_path: t.model_cache_host_path.clone(),
        api_key_secret_ref: t.api_key_secret_ref.clone(),
        // ADR-0030: fleet children keep the namespace's default account.
        service_account_name: None,
        // ADR-0033: fleet children load weights as before (fleets serve Hub ids).
        model_signature: None,
        // D-0145: the fleet's declared objective and budget reach every
        // replica; unset, the platform-wide objective (ADR-0013) applies.
        objective: fleet.spec.objective.clone(),
        budget: fleet.spec.budget.clone(),
        node_name: Some(node_name.to_string()),
        // Fleet replicas are GPU replicas: no engine env passthrough yet.
        env: Vec::new(),
        // Pinned to a node by node_name: a zone constraint would not apply.
        zone_spread: vllm_coldstart_operator::ZoneSpread::Disabled,
        // ADR-0035: fleet children keep the Deployment default (600 s).
        progress_deadline_seconds: None,
        run_as_user: None,
        device_class_name: None,
    };

    let mut labels = BTreeMap::new();
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        FLEET_MANAGER.to_string(),
    );
    labels.insert(FLEET_LABEL.to_string(), fleet_name);

    Ok(VllmService {
        metadata: ObjectMeta {
            name: Some(child_name),
            namespace: Some(ns),
            labels: Some(labels),
            owner_references: Some(vec![fleet.controller_owner_ref(&()).unwrap()]),
            ..Default::default()
        },
        spec,
        status: None,
    })
}

/// Nodes marked unschedulable (`spec.unschedulable`, what `kubectl cordon`
/// sets). Their placements move as a preempted node's do (ADR-0017).
fn cordoned_nodes(nodes: &[Node]) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|n| {
            n.spec
                .as_ref()
                .and_then(|s| s.unschedulable)
                .unwrap_or(false)
        })
        .filter_map(|n| n.metadata.name.clone())
        .collect()
}

pub async fn reconcile(
    fleet: Arc<FleetService>,
    ctx: Arc<FleetContext>,
) -> Result<Action, FleetError> {
    // An API call the server never answers would hold this reconcile for
    // the client's read timeout; bound it, so that it fails and is
    // requeued by error_policy (ADR-0016).
    bounded(reconcile_inner(fleet, ctx), RECONCILE_TIMEOUT)
        .await
        .unwrap_or(Err(FleetError::Timeout(RECONCILE_TIMEOUT)))
}

async fn reconcile_inner(
    fleet: Arc<FleetService>,
    ctx: Arc<FleetContext>,
) -> Result<Action, FleetError> {
    let name = fleet.name_any();
    let _measurer = ctx.metrics.count_and_measure();
    let ns = fleet.namespace().ok_or(FleetError::MissingNamespace)?;
    info!(
        "reconciling FleetService '{}' in '{}': model={} replicas={}",
        name, ns, fleet.spec.model, fleet.spec.replicas
    );

    // ADR-0018: a strategy this version does not implement is not degraded
    // to another one. Nothing is planned or moved, the children already
    // placed keep running, and the status says why, written like the
    // ADR-0011 D4 message below; the other fleets reconcile as usual.
    if !fleet.spec.placement.strategy.is_supported() {
        warn!(
            "FleetService '{}': placement.strategy is not supported by this \
             version, nothing is placed or moved",
            name
        );
        let mut status = json!({
            "message": "placement.strategy is not supported: Spread and BinPack were \
                        removed (ADR-0018); set WarmthFirst or EfficiencyAware",
            "selector": fleet_selector(&name),
        });
        if fleet.status.as_ref().is_none_or(|s| s.phase.is_empty()) {
            status["phase"] = json!(fleet_phase_for(fleet.spec.replicas, 0, false));
            status["desiredReplicas"] = json!(fleet.spec.replicas);
        }
        let fleets: Api<FleetService> = Api::namespaced(ctx.client.clone(), &ns);
        fleets
            .patch_status(
                &name,
                &PatchParams::default(),
                &Patch::Merge(&json!({ "status": status })),
            )
            .await?;
        return Ok(Action::requeue(REQUEUE));
    }

    // 1. Snapshot the fleet-visible node states and convert to pure candidates.
    let node_states: Api<NodeState> = Api::all(ctx.client.clone());
    let states = node_states.list(&Default::default()).await?;
    // ADR-0008 D2: one clock read per reconcile, shared by every candidate.
    // Reading it per candidate would give two nodes different notions of "now"
    // within the same decision, which is a difference the ordering could see.
    let now = Timestamp::now();
    let gpu_request = fleet.spec.template.gpu;
    let selector = &fleet.spec.node_pool.selector;
    // Nodes are read once per reconcile: for ADR-0008 D3 capacity when the
    // fleet requests GPUs, for the node pool selector when one is set, and
    // always for cordons (ADR-0017). On a read failure each filter applies
    // its own rule below, and no node counts as cordoned: an API hiccup must
    // not start moves.
    let nodes: Option<Vec<Node>> = {
        let api: Api<Node> = Api::all(ctx.client.clone());
        match api.list(&Default::default()).await {
            Ok(list) => Some(list.items),
            Err(e) => {
                if gpu_request > 0 {
                    // Keeping every node is deliberate: turning a read failure into
                    // "no node has capacity" would take the fleet down over an API
                    // hiccup, a worse outcome than the Pending pod D3 prevents.
                    warn!(
                        "FleetService '{}': could not read node capacity ({e}); \
                         placing without the D3 filter this reconcile",
                        name
                    );
                }
                if !selector.is_empty() {
                    warn!(
                        "FleetService '{}': could not read node labels ({e}); \
                         the node pool selector admits no node this reconcile",
                        name
                    );
                }
                warn!(
                    "FleetService '{}': could not read node cordons ({e}); \
                     no node counts as cordoned this reconcile",
                    name
                );
                None
            }
        }
    };
    // ADR-0008 D3: allocatable GPUs per node, read once. A node that cannot run
    // the pod is not a candidate — placing there yields a Pending pod and no
    // error at all, which is the silent failure D3 exists to prevent.
    let allocatable: BTreeMap<String, Option<i64>> = match (&nodes, gpu_request > 0) {
        (Some(list), true) => list
            .iter()
            .map(|n| {
                // "No nvidia.com/gpu key" and "could not read this node"
                // are different facts and must not collapse onto the same
                // value. A node that publishes an allocatable map without
                // the key is stating it has no GPUs — that is zero, not
                // unknown. Only a node with no allocatable map at all is
                // unknown, and unknown is what keeps a node in the set.
                let gpus = match n.status.as_ref().and_then(|s| s.allocatable.as_ref()) {
                    None => None,
                    Some(a) => match a.get("nvidia.com/gpu") {
                        None => Some(0),
                        Some(q) => q.0.parse::<i64>().ok(),
                    },
                };
                (n.name_any(), gpus)
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    // ADR-0011 D3: with a node pool selector the candidates are the Nodes it
    // admits, minus those marked unschedulable; with none, the NodeStates that
    // have a status, as before. If the Nodes could not be read the selector
    // admits none, since matches_node_pool never admits a node it cannot see.
    let cordoned = cordoned_nodes(nodes.as_deref().unwrap_or_default());
    let by_node = candidates_by_node(&states.items, now);
    let candidates: Vec<NodeCandidate> = if selector.is_empty() {
        by_node
            .into_values()
            .filter(|c| !cordoned.contains(c.name.as_str()))
            .collect()
    } else {
        selector_candidates(nodes.as_deref().unwrap_or_default(), selector, by_node)
    };

    // Nodes that signalled a spot preemption notice. With the cordoned nodes
    // they make up `displaced`, the only trigger for a reschedule (ADR-0005
    // dec.1, amended by ADR-0017): warmth changes and node disappearance
    // deliberately do not move placements.
    let preempted: BTreeSet<String> = states
        .iter()
        .filter(|ns| {
            ns.status
                .as_ref()
                .map(|s| s.spot.preemption_notice_detected)
                .unwrap_or(false)
        })
        .map(|ns| ns.name_any())
        .collect();
    // ADR-0017: a cordon is deliberate and one-way like a preemption notice,
    // so it displaces placements under the same cap and drain-and-hold.
    let displaced: BTreeSet<String> = preempted.union(&cordoned).cloned().collect();

    // D-0145: scale-up from zero, opt-in. A failure is logged, not fatal:
    // the fleet still reports why it is Placing.
    if fleet.spec.node_pool.provision_on_empty {
        let r = if candidates.is_empty() {
            let owner = fleet.controller_owner_ref(&()).unwrap();
            let pod = crate::provision::placeholder_pod(&name, &ns, owner, selector);
            crate::provision::ensure(ctx.client.clone(), &ns, &pod).await
        } else {
            crate::provision::remove(ctx.client.clone(), &ns, &name).await
        };
        if let Err(e) = r {
            warn!("FleetService '{}': provision placeholder: {}", name, e);
        }
    }
    if candidates.is_empty() {
        let reason = if selector.is_empty() {
            warn!(
                "FleetService '{}': no reported NodeState objects, nothing to place",
                name
            );
            "no candidate node: no NodeState has a status, and nodePool.selector is empty"
                .to_string()
        } else {
            warn!(
                "FleetService '{}': node pool selector {:?} admits none of the \
                 schedulable Nodes, nothing to place",
                name, selector
            );
            "no candidate node: nodePool.selector admits none of the schedulable Nodes".to_string()
        };
        // ADR-0011 D4: say why in the status. Only the message, plus a first
        // phase and desired count for a fleet that has none yet: children a
        // fleet already placed may still be running, and a full status write
        // here would report them gone.
        // The selector depends on the fleet's name alone, so it is written here
        // too: the scale subresource has one from the first write (ADR-0014).
        let mut status = json!({ "message": reason, "selector": fleet_selector(&name) });
        if fleet.status.as_ref().is_none_or(|s| s.phase.is_empty()) {
            status["phase"] = json!(fleet_phase_for(fleet.spec.replicas, 0, false));
            status["desiredReplicas"] = json!(fleet.spec.replicas);
        }
        let fleets: Api<FleetService> = Api::namespaced(ctx.client.clone(), &ns);
        fleets
            .patch_status(
                &name,
                &PatchParams::default(),
                &Patch::Merge(&json!({ "status": status })),
            )
            .await?;
        return Ok(Action::requeue(REQUEUE));
    }

    // 2. Read the current placements from the owned VllmService children,
    //    not from status: the children are the source of truth (ADR: a
    //    controller trusts its owned objects, status is a derived report).
    //    Map slot index -> currently pinned node, so stable placements are
    //    preserved verbatim across reconciles and do not oscillate when node
    //    warmth changes.
    let services: Api<VllmService> = Api::namespaced(ctx.client.clone(), &ns);
    let lp = ListParams::default().labels(&fleet_selector(&name));
    let existing = services.list(&lp).await?;
    let mut current: BTreeMap<usize, String> = BTreeMap::new();
    // Observed readiness of each existing child, keyed by child name. A
    // placement is Ready only when its owned VllmService reports Ready (that
    // phase already folds in Deployment readiness + warmup).
    let mut child_ready: BTreeMap<String, bool> = BTreeMap::new();
    for child in &existing.items {
        // Child name is "<fleet>-<index>"; recover the slot index from the
        // suffix. Ignore any child that does not parse (not fleet-owned in
        // the expected shape).
        let child_name = child.name_any();
        let ready = child
            .status
            .as_ref()
            // Updating (ADR-0034) is what 0.23.0 reported as Ready: the
            // child serves on its previous spec while a new one rolls out.
            // The fleet counts serving capacity, so it keeps reading it as
            // ready; only a VllmService's own phase got stricter.
            .map(|s| s.phase == "Ready" || s.phase == "Updating")
            .unwrap_or(false);
        child_ready.insert(child_name.clone(), ready);
        if let Some(idx) = child_name
            .rsplit_once('-')
            .and_then(|(_, i)| i.parse::<usize>().ok())
        {
            if let Some(node) = &child.spec.node_name {
                current.insert(idx, node.clone());
            }
        }
    }

    // Previous per-placement phase from our own last status write. The fleet is
    // the sole writer of the placement lifecycle phase, so phases must be
    // advanced from here rather than reset to Pending every reconcile — else
    // the stateful phase (and the reschedule accounting the next pass builds on
    // it) would never persist across loops.
    let prev_phase: BTreeMap<String, String> = fleet
        .status
        .as_ref()
        .map(|s| {
            s.placements
                .iter()
                .map(|p| (p.vllm_service_ref.clone(), p.phase.clone()))
                .collect()
        })
        .unwrap_or_default();

    // ADR-0009 D4: the surplus counter is carried in our own last status for
    // the same reason the phase is — the fleet is its sole writer, and a
    // counter reset every reconcile would never reach the threshold.
    // ADR-0008 D1: what informed each existing placement, carried forward. A
    // placement made in an earlier reconcile keeps the inputs that produced it;
    // recomputing them here would report the node's state now, which answers a
    // different question and would quietly rewrite the record of a decision.
    let prev_decided: BTreeMap<String, PlacementDecisionInputs> = fleet
        .status
        .as_ref()
        .map(|s| {
            s.placements
                .iter()
                .filter_map(|p| {
                    p.decided_on
                        .clone()
                        .map(|d| (p.vllm_service_ref.clone(), d))
                })
                .collect()
        })
        .unwrap_or_default();

    let prev_surplus: BTreeMap<String, i32> = fleet
        .status
        .as_ref()
        .map(|s| {
            s.placements
                .iter()
                .map(|p| (p.vllm_service_ref.clone(), p.surplus_reconciles))
                .collect()
        })
        .unwrap_or_default();

    // ADR-0011 D1, as amended by its postscript: warmth for this fleet's
    // model, derived from the VllmServices of that model the cluster runs,
    // other than this fleet's own children (same namespace, same fleet label
    // the children are listed by above). A failed read leaves NodeState warmth
    // alone, which is how the planner ranked before D1.
    let all_services: Api<VllmService> = Api::all(ctx.client.clone());
    let derived_warmth = match all_services.list(&Default::default()).await {
        Ok(list) => derive_warmth(list.items.iter().filter_map(|s| {
            if s.spec.model != fleet.spec.model {
                return None;
            }
            let node = s.spec.node_name.as_deref()?;
            let own = s.namespace().as_deref() == Some(ns.as_str())
                && s.labels().get(FLEET_LABEL).map(String::as_str) == Some(name.as_str());
            Some((node, s.status.as_ref().map(|st| st.phase.as_str()), own))
        })),
        Err(e) => {
            warn!(
                "FleetService '{}': could not list VllmServices ({e}); \
                 ranking on NodeState warmth only this reconcile",
                name
            );
            BTreeMap::new()
        }
    };

    // Self-awareness: fold this fleet's own placements into the candidates'
    // load signal. Both fresh planning and replacement selection must see the
    // capacity the fleet itself has already consumed, even when the NodeState
    // reporter lags (on kind it is static). The tie-break order of the pure
    // seam (count before utilization) then does the right thing unchanged.
    let own_counts = own_placements_per_node(&current);
    let candidates: Vec<NodeCandidate> = candidates
        .into_iter()
        .map(|mut c| {
            // Fleet's own bookkeeping folded into the observed signal.
            // None + own 0 stays None (no fabricated measurement); any real
            // own load promotes, because it is knowledge the controller has
            // regardless of the reporter.
            let own = own_counts.get(c.name.as_str()).copied().unwrap_or(0);
            c.own_replicas = own;
            if own > 0 {
                c.active_service_count = Some(c.active_service_count.unwrap_or(0) + own);
            }
            // ADR-0011 D1: the warmer of the NodeState value and the derived one,
            // so a value set by hand can raise a node and never lower it.
            if let Some(w) = derived_warmth.get(c.name.as_str()) {
                c.warmth = warmer(c.warmth.clone(), w.clone());
            }
            c
        })
        .collect();

    // 3. Decide the node for each slot: preserve an existing pin, plan a
    //    fresh node only for slots that have no child yet. Planning for the
    //    missing slots still spreads load across candidates.
    let desired = fleet.spec.replicas.max(0) as usize;

    // Preemption pass (ADR-0005): a slot whose current pin sits on a preempted
    // node must move. The concurrency cap bounds the blast radius — count moves
    // already in flight (Draining/Rescheduling on a *healthy* node, i.e. already
    // consuming survivor capacity) and only start new moves up to the cap. A
    // Draining placement still on its preempted node is a drain-and-hold, not a
    // move in flight, so it does not consume the cap.
    let cap = fleet.spec.hysteresis.max_concurrent_reschedules.max(0) as usize;
    let in_flight_moves = fleet
        .status
        .as_ref()
        .map(|st| {
            st.placements
                .iter()
                .filter(|p| {
                    matches!(p.phase.as_str(), "Draining" | "Rescheduling")
                        && !displaced.contains(p.node_ref.as_str())
                })
                .count()
        })
        .unwrap_or(0);
    let mut budget = cap.saturating_sub(in_flight_moves);

    // Slots forced to Draining because their pin is preempted, plus the healthy
    // replacement chosen for them within budget. A slot with no replacement
    // (cap exhausted, or select_replacement_node returns None because no
    // eligible survivor is left) stays pinned and drains-and-holds (ADR-0005
    // dec.3). Eligible means passing the filters below; warmth only orders the
    // survivors (ADR-0011 D2).
    // Replacement targets must exclude *every* preempted node, not just the one
    // being replaced: in a multi-node reclaim another preempted node is itself
    // draining and is not a safe destination. select_replacement_node already
    // drops the single node passed to it; filtering the whole preempted set
    // here closes the multi-node case.

    let healthy_candidates: Vec<NodeCandidate> = candidates
        .iter()
        .filter(|c| !displaced.contains(c.name.as_str()))
        .filter(|c| has_capacity_for(allocatable.get(&c.name).copied().flatten(), gpu_request))
        .cloned()
        .collect();

    let mut preempted_slots: BTreeSet<usize> = BTreeSet::new();
    let mut moved: BTreeMap<usize, String> = BTreeMap::new();
    for (i, node) in &current {
        if displaced.contains(node.as_str()) {
            preempted_slots.insert(*i);
            if budget == 0 {
                info!(
                    "FleetService '{}': '{}' preempted or cordoned — cap exhausted, slot {} drains and holds",
                    name, node, i
                );
                continue;
            }
            match select_replacement_node(
                &healthy_candidates,
                node.as_str(),
                &fleet.spec.placement.strategy,
                fleet.spec.placement.signal_max_age_seconds,
            ) {
                Some(target) => {
                    info!(
                        "FleetService '{}': '{}' preempted or cordoned — rescheduling slot {} to '{}'",
                        name, node, i, target
                    );
                    moved.insert(*i, target);
                    budget -= 1;
                }
                None => {
                    info!(
                        "FleetService '{}': '{}' preempted or cordoned — no healthy replacement for slot {}, drain-and-hold",
                        name, node, i
                    );
                }
            }
        }
    }

    let missing: Vec<usize> = (0..desired).filter(|i| !current.contains_key(i)).collect();
    // Fresh slots must not land on a preempted node either — it would need
    // rescheduling on the very next pass (same exclusion rationale as
    // replacement, ADR-0005).
    let fresh = plan_initial_placements(
        missing.len() as i32,
        &healthy_candidates,
        &fleet.spec.placement.strategy,
        fleet.spec.placement.signal_max_age_seconds,
    );
    let mut fresh_iter = fresh.into_iter();
    let mut slot_nodes: Vec<(usize, String)> = Vec::with_capacity(desired);
    for i in 0..desired {
        let node = match moved.get(&i) {
            // Preempted slot with a healthy replacement: pin moves to the target.
            Some(target) => target.clone(),
            None => match current.get(&i) {
                Some(existing_node) => existing_node.clone(),
                None => match fresh_iter.next() {
                    Some(n) => n,
                    None => continue, // no candidate available for this slot
                },
            },
        };
        slot_nodes.push((i, node));
    }

    // 4. Apply one owned VllmService per slot (server-side apply, distinct
    //    field manager). Deterministic child names => idempotent; preserved
    //    slots reapply the same node_name, so SSA is a no-op for them.
    let pp = PatchParams::apply(FLEET_MANAGER).force();
    let mut placements: Vec<PlacementStatus> = Vec::with_capacity(slot_nodes.len());
    for (index, node_name) in &slot_nodes {
        let child = build_owned_vllm_service(&fleet, *index, node_name)?;
        let child_name = child.name_any();
        services
            .patch(&child_name, &pp, &Patch::Apply(&child))
            .await?;
        // Advance the placement phase from its previous value via the pure
        // logic, rather than resetting to Pending. A slot flagged preempted
        // above forces Draining regardless of readiness (ADR-0005).
        let current_phase = prev_phase
            .get(&child_name)
            .map(String::as_str)
            .unwrap_or("Pending");
        let node_ready = child_ready.get(&child_name).copied().unwrap_or(false);
        let preemption = preempted_slots.contains(index);
        let phase = placement_phase_for(current_phase, node_ready, preemption);
        // Computed before the struct takes ownership of child_name. Existing
        // placements keep the inputs that produced them; only a slot decided in
        // this reconcile gets fresh ones.
        let decided = prev_decided.get(&child_name).cloned().or_else(|| {
            decision_inputs(
                &candidates,
                node_name,
                &fleet.spec.placement.strategy,
                fleet.spec.placement.signal_max_age_seconds,
            )
        });
        placements.push(PlacementStatus {
            vllm_service_ref: child_name,
            node_ref: node_name.clone(),
            phase: phase.to_string(),
            last_transition_time: String::new(),
            stable_since: String::new(),
            // In range by construction: this loop runs over 0..desired.
            surplus_reconciles: 0,
            decided_on: decided,
        });
    }

    // 4b. Scale-down (ADR-0009 D4). Slots beyond `desired` are surplus: the
    //     apply loop above never touches them, so without this pass they
    //     outlive the scale-down and `status.replicas` — the scale
    //     subresource's status path — would report `desired` instead of what
    //     is actually running, which is exactly the over-count D1 exists to
    //     prevent. Removal waits for `stable_reconciles_required` because
    //     deleting a replica is instant and recreating it costs a cold start;
    //     a surplus placement still waiting stays in `placements` and keeps
    //     being counted, since it is still serving.
    let dp = DeleteParams::default();
    for (index, node_name) in &current {
        if *index < desired {
            continue;
        }
        let child_name = format!("{name}-{index}");
        let prev = prev_surplus.get(&child_name).copied().unwrap_or(0);
        let (surplus_reconciles, remove) =
            surplus_hysteresis(prev, true, fleet.spec.hysteresis.stable_reconciles_required);
        if !remove {
            info!(
                "FleetService '{}': slot {} is surplus ({} of {} reconciles), holding",
                name, index, surplus_reconciles, fleet.spec.hysteresis.stable_reconciles_required
            );
            let current_phase = prev_phase
                .get(&child_name)
                .map(String::as_str)
                .unwrap_or("Pending");
            let node_ready = child_ready.get(&child_name).copied().unwrap_or(false);
            let phase = placement_phase_for(current_phase, node_ready, false);
            let decided = prev_decided.get(&child_name).cloned();
            placements.push(PlacementStatus {
                vllm_service_ref: child_name,
                node_ref: node_name.clone(),
                phase: phase.to_string(),
                last_transition_time: String::new(),
                stable_since: String::new(),
                surplus_reconciles,
                // Carry-forward only: this slot was decided in an earlier
                // reconcile and is on its way out, so there is no new decision
                // to record.
                decided_on: decided,
            });
            continue;
        }
        info!(
            "FleetService '{}': slot {} surplus for {} reconciles, removing '{}'",
            name, index, surplus_reconciles, child_name
        );
        // A child already gone is the desired end state, not an error: the
        // reconcile must stay idempotent across a retry that lost its ack.
        match services.delete(&child_name, &dp).await {
            Ok(_) => {}
            Err(kube::Error::Api(status)) if status.code == 404 => {
                info!(
                    "FleetService '{}': surplus child '{}' already gone",
                    name, child_name
                );
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Two passes append to `placements` (in-range slots, then surplus slots
    // still inside the hysteresis window), so sort by slot index to keep the
    // status readable in `kubectl get -o yaml` and stable across reconciles.
    // Sorting by name would order slot 10 before slot 2.
    fn slot_index_of(p: &PlacementStatus) -> usize {
        p.vllm_service_ref
            .rsplit_once('-')
            .and_then(|(_, i)| i.parse::<usize>().ok())
            .unwrap_or(usize::MAX)
    }
    placements.sort_by_key(slot_index_of);

    // 5. Write fleet status on the /status subresource.
    let fleets: Api<FleetService> = Api::namespaced(ctx.client.clone(), &ns);
    let placed = placements.len() as i32;
    // Active reschedules = moves in flight on healthy nodes (what the cap reads
    // next reconcile). Drain-and-hold placements are Draining but still pinned
    // to a preempted node, so they are excluded — otherwise a mass reclaim
    // would spike the counter and deadlock the cap against its own forced
    // Draining.
    let active_reschedules = placements
        .iter()
        .filter(|p| {
            matches!(p.phase.as_str(), "Draining" | "Rescheduling")
                && !displaced.contains(p.node_ref.as_str())
        })
        .count() as i32;
    // Honest status: ready counts placements whose lifecycle phase is Ready
    // (that phase already folds in child Deployment readiness + warmup). A
    // drain-and-hold is a Draining placement still pinned to a preempted node
    // (cap exhausted or no healthy target): it drives the fleet phase to
    // Degraded so the deliberate degradation of ADR-0005 dec.3 is visible in
    // `kubectl get`, not hidden behind a perpetual Placing.
    let ready_replicas = placements.iter().filter(|p| p.phase == "Ready").count() as i32;
    // ADR-0009 D1/D3: three counts, not one. `replicas` is every live
    // placement (the scale subresource's status path); `warming` is the
    // subset being brought up. See the ADR postscript for why Draining and
    // Rescheduling are excluded.
    let replicas = placements.len() as i32;
    let warming_replicas = placements
        .iter()
        .filter(|p| matches!(p.phase.as_str(), "Pending" | "Warming"))
        .count() as i32;
    let drain_and_hold = placements
        .iter()
        .any(|p| p.phase == "Draining" && displaced.contains(p.node_ref.as_str()));
    let fleet_phase = fleet_phase_for(fleet.spec.replicas, ready_replicas, drain_and_hold);
    let status_patch = json!({
        "status": FleetServiceStatus {
            phase: fleet_phase.to_string(),
            ready_replicas,
            desired_replicas: fleet.spec.replicas,
            replicas,
            warming_replicas,
            active_reschedules,
            placements,
            message: String::new(),
            selector: fleet_selector(&name),
        }
    });
    fleets
        .patch_status(&name, &PatchParams::default(), &Patch::Merge(&status_patch))
        .await?;

    info!(
        "FleetService '{}': {} slots placed ({} preserved, {} newly planned) across {} candidates",
        name,
        placed,
        current.len().min(desired),
        missing.len(),
        candidates.len()
    );
    Ok(Action::requeue(REQUEUE))
}

pub fn error_policy(fleet: Arc<FleetService>, err: &FleetError, ctx: Arc<FleetContext>) -> Action {
    let name = fleet.name_any();
    ctx.metrics.set_failure(&name, err.metric_label());
    warn!("FleetService '{}' reconcile failed: {:?}", name, err);
    Action::requeue(Duration::from_secs(10))
}

/// Build and run the fleet controller stream. Returned as a future so `main`
/// can drive it concurrently with the VllmService controller via `join!`.
pub async fn run(client: Client, metrics: Metrics) {
    let fleets: Api<FleetService> = Api::all(client.clone());
    let services: Api<VllmService> = Api::all(client.clone());
    let node_states: Api<NodeState> = Api::all(client.clone());
    let context = Arc::new(FleetContext {
        client: client.clone(),
        metrics,
    });
    info!("starting fleet controller");

    let controller = Controller::new(fleets, watcher::Config::default());
    // Reader over the controller's own FleetService cache, captured before the
    // builder chain consumes the controller. The NodeState mapper reads it
    // synchronously to fan a node event out to fleets (ADR-0005 dec.4).
    let fleet_reader = controller.store();

    controller
        .owns(services, watcher::Config::default())
        .watches(
            node_states,
            watcher::Config::default(),
            move |node: NodeState| {
                // Namespace-wide fan-out: a NodeState change wakes every
                // FleetService in the node's namespace, not only those pinned
                // to it. The reconcile is idempotent and cheap, so a reverse
                // node->fleet index is a premature optimisation (ADR-0005
                // dec.4). Reads the in-memory cache, no API call.
                let node_ns = node.namespace();
                fleet_reader
                    .state()
                    .into_iter()
                    .filter(move |fs| fs.namespace() == node_ns)
                    .map(|fs| ObjectRef::from_obj(fs.as_ref()))
                    .collect::<Vec<_>>()
            },
        )
        .run(reconcile, error_policy, context)
        .for_each(|res| async move {
            match res {
                Ok((obj, _action)) => info!("reconciled FleetService {}", obj.name),
                Err(e) => warn!("fleet reconcile loop error: {:?}", e),
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_defines_candidates_from_nodes() {
        use k8s_openapi::api::core::v1::NodeSpec;
        use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
        // ADR-0011 D3. Labels and spec.unschedulable are what the scheduler
        // and `kubectl cordon` act on; a NodeState with no Node of its name
        // is not a candidate once a selector is set.
        let node = |name: &str, pool: &str, cordoned: bool| Node {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                labels: Some([("pool".to_string(), pool.to_string())].into()),
                ..Default::default()
            },
            spec: Some(NodeSpec {
                unschedulable: Some(cordoned),
                ..Default::default()
            }),
            ..Default::default()
        };
        let nodes = vec![
            node("with-state", "gpu", false),
            node("bare", "gpu", false),
            node("cordoned", "gpu", true),
            node("other-pool", "cpu", false),
        ];
        let selector: BTreeMap<String, String> = [("pool".to_string(), "gpu".to_string())].into();
        let mut by_node = BTreeMap::new();
        by_node.insert(
            "with-state".to_string(),
            NodeCandidate {
                gpu_utilization: Some(0.4),
                ..bare_candidate("with-state".to_string())
            },
        );
        by_node.insert(
            "not-a-node".to_string(),
            bare_candidate("not-a-node".to_string()),
        );
        let c = selector_candidates(&nodes, &selector, by_node);
        let names: Vec<&str> = c.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["with-state", "bare"]);
        assert_eq!(c[0].gpu_utilization, Some(0.4));
        assert_eq!(c[1].gpu_utilization, None);
        assert_eq!(c[1].active_service_count, None);
    }

    #[test]
    fn one_candidate_per_node_when_node_states_share_a_name() {
        use vllm_coldstart_operator::fleet_types::{NodeStateSpec, NodeStateStatus, Warmth};
        // NodeState is namespaced: the reporter's and a hand-made one can both
        // exist for one node. In either list order one candidate results, from
        // the lexicographically first namespace that has a status.
        let mk = |ns: &str, warmth: Option<Warmth>| {
            let mut s = NodeState::new("node-a", NodeStateSpec::default());
            s.metadata.namespace = Some(ns.to_string());
            s.status = warmth.map(|w| NodeStateStatus {
                warmth: w,
                ..Default::default()
            });
            s
        };
        for states in [
            vec![
                mk("zeta", Some(Warmth::Cold)),
                mk("alpha", Some(Warmth::Warm)),
            ],
            vec![
                mk("alpha", Some(Warmth::Warm)),
                mk("zeta", Some(Warmth::Cold)),
            ],
        ] {
            let c = candidates_by_node(&states, Timestamp::now());
            assert_eq!(c.len(), 1);
            assert_eq!(c["node-a"].warmth, Warmth::Warm);
        }
        // "aaa" sorts first but has no status, so the candidate is "zeta".
        let c = candidates_by_node(
            &[mk("aaa", None), mk("zeta", Some(Warmth::Cold))],
            Timestamp::now(),
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c["node-a"].warmth, Warmth::Cold);
    }

    fn cand(name: &str, tpj: Option<f32>, age: Option<i64>) -> NodeCandidate {
        NodeCandidate {
            name: name.to_string(),
            own_replicas: 0,
            warmth: vllm_coldstart_operator::fleet_types::Warmth::Warm,
            gpu_utilization: Some(42.0),
            active_service_count: Some(1),
            kv_cache_hit_rate: Some(0.5),
            kv_cache_hit_rate_age_secs: age,
            tokens_per_joule: tpj,
            tokens_per_joule_age_secs: age,
        }
    }

    #[test]
    fn decision_inputs_record_what_the_planner_ranked_on() {
        let candidates = vec![cand("node-a", Some(9.5), Some(10))];
        let d = decision_inputs(
            &candidates,
            "node-a",
            &PlacementStrategy::EfficiencyAware,
            Some(600),
        )
        .expect("candidate exists");
        assert_eq!(d.tokens_per_joule, Some(9.5));
        assert_eq!(d.gpu_utilization, Some(42.0));
        assert!(d.strategy.contains("EfficiencyAware"));
    }

    #[test]
    fn decision_inputs_report_an_expired_signal_as_absent() {
        // ADR-0008 D1 + D2: the value exists on NodeState but did not inform
        // the decision, so recording it would describe an input the planner
        // never had.
        let candidates = vec![cand("node-a", Some(9.5), Some(3600))];
        let d = decision_inputs(
            &candidates,
            "node-a",
            &PlacementStrategy::EfficiencyAware,
            Some(60),
        )
        .unwrap();
        assert_eq!(d.tokens_per_joule, None);
        assert_eq!(d.kv_cache_hit_rate, None);
        // NVML signals carry no horizon and survive.
        assert_eq!(d.gpu_utilization, Some(42.0));
    }

    #[test]
    fn decision_inputs_none_for_an_unknown_node() {
        let candidates = vec![cand("node-a", Some(1.0), Some(0))];
        assert!(decision_inputs(
            &candidates,
            "node-gone",
            &PlacementStrategy::WarmthFirst,
            None
        )
        .is_none());
    }

    #[test]
    fn cordoned_nodes_are_those_marked_unschedulable() {
        let n = |name: &str, unschedulable: Option<bool>| Node {
            metadata: k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta {
                name: Some(name.to_string()),
                ..Default::default()
            },
            spec: Some(k8s_openapi::api::core::v1::NodeSpec {
                unschedulable,
                ..Default::default()
            }),
            ..Default::default()
        };
        let got = cordoned_nodes(&[n("a", Some(true)), n("b", Some(false)), n("c", None)]);
        assert_eq!(got, BTreeSet::from(["a".to_string()]));
    }

    #[test]
    fn own_placements_counted_per_node() {
        let mut current = BTreeMap::new();
        current.insert(0, "node-a".to_string());
        current.insert(1, "node-a".to_string());
        current.insert(2, "node-b".to_string());
        let counts = own_placements_per_node(&current);
        assert_eq!(counts.get("node-a"), Some(&2));
        assert_eq!(counts.get("node-b"), Some(&1));
        assert_eq!(counts.get("node-c"), None);
    }

    #[test]
    fn owned_child_carries_template_image_and_pinned_node() {
        // API contract: the fleet's template image reaches the child spec
        // verbatim — no silent fallback to default_image(), which moves
        // with operator releases.
        let fleet: FleetService = serde_json::from_value(json!({
            "metadata": {
                "name": "rehearsal",
                "namespace": "default",
                "uid": "00000000-0000-0000-0000-000000000002"
            },
            "spec": {
                "model": "facebook/opt-125m",
                "replicas": 2,
                "template": {"image": "llmd-sim-rehearsal:v0.8.2", "gpu": 0}
            }
        }))
        .expect("valid fixture");
        let child = build_owned_vllm_service(&fleet, 0, "fleet-test-worker").expect("child");
        assert_eq!(child.spec.image, "llmd-sim-rehearsal:v0.8.2");
        assert_eq!(child.spec.node_name.as_deref(), Some("fleet-test-worker"));
        assert_eq!(child.metadata.name.as_deref(), Some("rehearsal-0"));
    }
}
