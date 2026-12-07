use crate::fleet_types::{PlacementStrategy, Warmth};
use std::cmp::Ordering;

/// A node eligible for placement, already filtered by the caller: no
/// NodeState of its name reports a preemption notice, it can run the GPUs
/// the fleet requests (`has_capacity_for`, ADR-0008 D3), and, when the fleet
/// sets a node pool selector, it is a Node the selector admits
/// (`matches_node_pool`) that is not marked unschedulable (ADR-0011 D3).
/// Without a selector it is a node with a NodeState; with one it may have
/// none, and then every measured signal is absent. Its warmth already
/// includes what the cluster runs on it (ADR-0011 D1). No spot-fraction cap
/// is applied: `spotPolicy` is reserved. The ranking functions in this module only order
/// nodes already known to be eligible; they hold no cluster-wide context
/// (total spot count, node pool membership) on purpose, so they stay pure
/// functions testable without a cluster.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeCandidate {
    pub name: String,
    /// ADR-0018: replicas of the fleet being placed that are already pinned
    /// to this node. The controller's own bookkeeping, so always known. It
    /// ranks first in every strategy, lower wins: a fleet spreads across
    /// nodes before warmth or load is read, and shares a node only when no
    /// other eligible node is left.
    pub own_replicas: i32,
    pub warmth: Warmth,
    /// Raw observed GPU utilization; lower is better. None = signal not
    /// available (fail-open): ranks below any observed value, so an
    /// unmeasured node can no longer masquerade as idle (the old
    /// serde-default 0.0 bias).
    pub gpu_utilization: Option<f32>,
    /// Active service count as observed by the reporter; lower is better,
    /// same absence semantics.
    pub active_service_count: Option<i32>,
    /// ADR-0007: raw observed KV-cache hit-rate in [0,1]. None = signal not
    /// available; ranks below any valid observed value within a warmth class.
    pub kv_cache_hit_rate: Option<f32>,
    /// ADR-0008 D2: age of that observation in seconds at the evaluation
    /// instant, or None when the reporter published no timestamp. Seconds
    /// rather than an RFC3339 string, and an age rather than an instant,
    /// because time must enter the comparator as *data*: a clock read inside
    /// the ordering would make it non-deterministic and destroy the property
    /// tests, which are the strongest guarantee this comparator has. The caller
    /// resolves "now" once, before ranking.
    pub kv_cache_hit_rate_age_secs: Option<i64>,
    /// ADR-0007: raw observed tokens-per-joule (>= 0). Same absence semantics.
    pub tokens_per_joule: Option<f32>,
    /// ADR-0008 D2: age of that observation. Same reasoning.
    pub tokens_per_joule_age_secs: Option<i64>,
}

/// ADR-0008 D3: capacity is a precondition, not a tie-breaker. A node with no
/// allocatable GPU cannot run a pod that requests one — placing there produces
/// a Pending pod and no error, which is a silent failure in production and a
/// run that dies quietly while appearing to proceed in an experiment.
///
/// A filter rather than a signal, which is why it does not conflict with
/// ADR-0007 D3's rejection of efficiency *floors*: that rejection was about
/// filters that shrink the candidate set until they force a cold start. A node
/// that cannot run the pod at all was never a viable option, so excluding it
/// removes nothing.
///
/// Scope is whole-GPU requests, which is what `template.gpu` expresses.
/// Fractional GPUs, time-slicing and MPS are out of scope here and everywhere
/// else in this ADR.
///
/// `allocatable` of None means the caller could not read the node's capacity.
/// Such a node is kept: refusing to place on every node whose capacity is
/// unknown would turn a read failure into a fleet-wide outage, which is a worse
/// failure than the one this filter prevents.
pub fn has_capacity_for(allocatable_gpus: Option<i64>, requested_gpus: i32) -> bool {
    if requested_gpus <= 0 {
        return true;
    }
    match allocatable_gpus {
        None => true,
        Some(a) => a >= requested_gpus as i64,
    }
}

/// Node pool selector (`FleetServiceSpec::node_pool.selector`), with the
/// semantics of a Pod's nodeSelector: a node is eligible only if it carries
/// each listed label with the listed value. Labels the selector does not name
/// do not matter, and an empty selector admits every node.
///
/// `node_labels` of None means the caller could not read the node. Unlike
/// `has_capacity_for`, such a node is not admitted while a selector is set. A
/// selector states where the fleet is allowed to run; admitting a node whose
/// labels are unknown can place a replica where it was excluded, an error that
/// runs silently and persists. Refusing costs one deferred placement, which the
/// next reconcile retries. Capacity makes the opposite choice because its error
/// is a Pending pod, which runs nowhere.
pub fn matches_node_pool(
    node_labels: Option<&std::collections::BTreeMap<String, String>>,
    selector: &std::collections::BTreeMap<String, String>,
) -> bool {
    if selector.is_empty() {
        return true;
    }
    match node_labels {
        None => false,
        Some(labels) => selector.iter().all(|(k, v)| labels.get(k) == Some(v)),
    }
}

/// ADR-0008 D2: a signal older than the horizon ranks exactly as one never
/// observed. Applied here, in the validity filter, rather than in the
/// comparator — so the equivalence holds by construction and cannot drift as a
/// convention someone remembers to honour.
///
/// `horizon_secs` of None disables the horizon entirely, which is what a fleet
/// with no configured policy gets: today's behaviour, unchanged.
fn fresh_hit_rate(c: &NodeCandidate, horizon_secs: Option<i64>) -> Option<f32> {
    valid_hit_rate(c.kv_cache_hit_rate)
        .filter(|_| within_horizon(c.kv_cache_hit_rate_age_secs, horizon_secs))
}

fn fresh_tokens_per_joule(c: &NodeCandidate, horizon_secs: Option<i64>) -> Option<f32> {
    valid_tokens_per_joule(c.tokens_per_joule)
        .filter(|_| within_horizon(c.tokens_per_joule_age_secs, horizon_secs))
}

fn within_horizon(age_secs: Option<i64>, horizon_secs: Option<i64>) -> bool {
    match (horizon_secs, age_secs) {
        (None, _) => true,
        // A horizon is configured and the reporter published no timestamp: the
        // observation cannot be shown to be fresh, so it is not treated as such.
        (Some(_), None) => false,
        (Some(h), Some(a)) => a >= 0 && a <= h,
    }
}

fn warmth_rank(w: &Warmth) -> u8 {
    match w {
        Warmth::Warm => 2,
        Warmth::Warming => 1,
        Warmth::Cold => 0,
    }
}

/// The warmer of two warmth values, on the scale the comparator ranks by
/// (`warmth_rank`), so that combining warmth sources cannot drift from the
/// ranking.
pub fn warmer(a: Warmth, b: Warmth) -> Warmth {
    if warmth_rank(&b) > warmth_rank(&a) {
        b
    } else {
        a
    }
}

/// ADR-0011 D1, as amended by its postscript: each node's warmth for one
/// model, derived from the VllmServices that run that model on it. One entry
/// per such service: the node it is pinned to, its `status.phase` (None
/// before the operator first writes one), and whether it is one of the
/// fleet's own children. `Ready` reads `Warm`, `Warming` reads `Warming`,
/// anything else reads `Cold`, and a node with several takes the warmest.
/// The fleet's own children are skipped: they already enter the ranking as
/// load, and counting them as warmth would pull every new replica onto the
/// node the fleet already uses. A node absent from the result is Cold.
pub fn derive_warmth<'a>(
    instances: impl IntoIterator<Item = (&'a str, Option<&'a str>, bool)>,
) -> std::collections::BTreeMap<String, Warmth> {
    let mut by_node: std::collections::BTreeMap<String, Warmth> = std::collections::BTreeMap::new();
    for (node, phase, own) in instances {
        if own {
            continue;
        }
        let w = match phase {
            // Updating: a new spec rolls out while the previous one's
            // replicas serve, so the node still holds the model (ADR-0034).
            Some("Ready") | Some("Updating") => Warmth::Warm,
            Some("Warming") => Warmth::Warming,
            _ => Warmth::Cold,
        };
        let entry = by_node.entry(node.to_string()).or_insert(Warmth::Cold);
        *entry = warmer(entry.clone(), w);
    }
    by_node
}

/// Warmth-first placement: prefer the warmest node, tie-break on lowest
/// active service count (spread load), then lowest GPU utilization.
///
/// Returns None on an empty candidate list — the caller's job to decide
/// what that means (no eligible node this reconcile, requeue and retry).
pub fn select_node_for_placement(candidates: &[NodeCandidate]) -> Option<&NodeCandidate> {
    candidates.iter().max_by(|a, b| {
        b.own_replicas
            .cmp(&a.own_replicas)
            .then_with(|| warmth_rank(&a.warmth).cmp(&warmth_rank(&b.warmth)))
            .then_with(|| cmp_count_lower(a.active_service_count, b.active_service_count))
            .then_with(|| {
                cmp_signal_lower(
                    valid_gpu_utilization(a.gpu_utilization),
                    valid_gpu_utilization(b.gpu_utilization),
                )
            })
    })
}

/// ADR-0007 signal sanitisation: a reported value outside its physical
/// domain (or non-finite) is indistinguishable from a broken reporter, so
/// it degrades to "signal not available" rather than poisoning the order.
fn valid_hit_rate(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite() && (0.0..=1.0).contains(x))
}

fn valid_tokens_per_joule(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

/// Total order on an optional efficiency signal, higher is better and
/// None sorts below any valid observed value. Using a total order here is
/// deliberate: deciding None-vs-Some at a later tier would break
/// transitivity and make max_by non-deterministic.
fn cmp_signal(a: Option<f32>, b: Option<f32>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => x.total_cmp(&y),
    }
}

/// Sanitisation for GPU utilization: non-finite or negative degrades to
/// absent. No upper bound on purpose — the unit (fraction vs percent) is
/// the source's contract, not the comparator's.
fn valid_gpu_utilization(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite() && *x >= 0.0)
}

/// Lower-is-better mirror of `cmp_signal`: higher Ordering = more
/// preferred, None still sorts below any observed value.
fn cmp_signal_lower(a: Option<f32>, b: Option<f32>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => y.total_cmp(&x),
    }
}

/// Same, for integer counts.
fn cmp_count_lower(a: Option<i32>, b: Option<i32>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(x), Some(y)) => y.cmp(&x),
    }
}

/// The sanitised tuple the efficiency-aware comparator actually decides
/// on: warmth rank, then each signal after its domain filter. Two
/// candidates with equal keys are indistinguishable to placement however
/// different their raw fields look — `Some(NaN)` and `None` both sanitise
/// to `None`, so a fleet can hold two candidates that compare equal.
///
/// Exposed because equivalence must be defined once. A test that
/// deduplicates on raw fields would call two candidates distinct that this
/// comparator cannot tell apart, and would then assert a unique winner
/// between them.
pub fn comparison_key(
    c: &NodeCandidate,
) -> (u8, Option<f32>, Option<f32>, Option<f32>, Option<i32>) {
    (
        warmth_rank(&c.warmth),
        valid_hit_rate(c.kv_cache_hit_rate),
        valid_tokens_per_joule(c.tokens_per_joule),
        valid_gpu_utilization(c.gpu_utilization),
        c.active_service_count,
    )
}

/// ADR-0007 efficiency-aware placement: strict lexicographic order
/// warmth > tokensPerJoule > kvCacheHitRate > gpuUtilization >
/// activeServiceCount. Cache before energy (cause before effect); the two
/// load tiers are deliberately inverted w.r.t. warmth-first. With no
/// efficiency signal on any candidate the first two tiers are always Equal
/// and the order degenerates to warmth > lowest util > lowest count.
///
/// Candidates whose `comparison_key` is equal are indifferent by design;
/// which one `max_by` returns then depends on their order in the slice.
/// Placement has no reason to prefer one over the other, and inventing a
/// tie-break (name, index) would encode a preference no ADR decided.
pub fn select_node_efficiency_aware(
    candidates: &[NodeCandidate],
    horizon_secs: Option<i64>,
) -> Option<&NodeCandidate> {
    candidates.iter().max_by(|a, b| {
        b.own_replicas
            .cmp(&a.own_replicas)
            .then_with(|| warmth_rank(&a.warmth).cmp(&warmth_rank(&b.warmth)))
            // ADR-0008 D4: energy ranks above cache. A newly placed replica
            // starts with a cold prefix cache on any node — the cache lives in
            // the vLLM process's memory, and modelCacheHostPath shares weights
            // on disk, not KV blocks — so an observed hit-rate carries no
            // causal information about what the new replica will achieve.
            // Tokens/joule reflects the node's physical context, which a
            // replica placed there does inherit.
            .then_with(|| {
                cmp_signal(
                    fresh_tokens_per_joule(a, horizon_secs),
                    fresh_tokens_per_joule(b, horizon_secs),
                )
            })
            .then_with(|| {
                cmp_signal(
                    fresh_hit_rate(a, horizon_secs),
                    fresh_hit_rate(b, horizon_secs),
                )
            })
            .then_with(|| {
                cmp_signal_lower(
                    valid_gpu_utilization(a.gpu_utilization),
                    valid_gpu_utilization(b.gpu_utilization),
                )
            })
            .then_with(|| cmp_count_lower(a.active_service_count, b.active_service_count))
    })
}

/// Strategy dispatch (ADR-0007): EfficiencyAware activates the comparator
/// above; WarmthFirst keeps today's behaviour. Both rank on own_replicas
/// first (ADR-0018), which also removed Spread and BinPack from the API.
pub fn select_node_with_strategy<'a>(
    candidates: &'a [NodeCandidate],
    strategy: &PlacementStrategy,
    horizon_secs: Option<i64>,
) -> Option<&'a NodeCandidate> {
    match strategy {
        // The horizon reaches only EfficiencyAware: it is the sole strategy
        // ranking on the two ADR-0007 signals. WarmthFirst orders on warmth,
        // active service count and utilisation, none of which need one — NVML
        // reports the last two on an idle node.
        PlacementStrategy::EfficiencyAware => {
            select_node_efficiency_aware(candidates, horizon_secs)
        }
        PlacementStrategy::WarmthFirst => select_node_for_placement(candidates),
        // ADR-0018: the controller stops before planning; no node either way.
        PlacementStrategy::Unsupported => None,
    }
}

/// Choose a replacement node for a placement displaced by preemption
/// (ADR-0005). Excludes the preempted node by name, then applies the
/// fleet's placement strategy over the survivors — replacement is one of
/// the natural decision points of ADR-0007 D4, so it must honour the same
/// strategy as initial planning or the two paths diverge semantically.
///
/// Returns None when no survivor is left. The caller has already filtered
/// the candidates on what makes a node unable to take the load (a preemption
/// notice, GPU capacity, the node pool selector), so every survivor is
/// eligible and warmth only orders them (ADR-0011 D2, amending ADR-0005
/// decision 3). The caller treats None as the drain-and-hold case: the
/// replica stays Draining rather than being forced onto a node outside that
/// set.
pub fn select_replacement_node(
    candidates: &[NodeCandidate],
    preempted_node: &str,
    strategy: &PlacementStrategy,
    horizon_secs: Option<i64>,
) -> Option<String> {
    let survivors: Vec<NodeCandidate> = candidates
        .iter()
        .filter(|c| c.name != preempted_node)
        .cloned()
        .collect();
    select_node_with_strategy(&survivors, strategy, horizon_secs).map(|c| c.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(name: &str, warmth: Warmth, util: f32, count: i32) -> NodeCandidate {
        NodeCandidate {
            name: name.to_string(),
            own_replicas: 0,
            warmth,
            gpu_utilization: Some(util),
            active_service_count: Some(count),
            kv_cache_hit_rate: None,
            kv_cache_hit_rate_age_secs: None,
            tokens_per_joule: None,
            tokens_per_joule_age_secs: None,
        }
    }

    #[test]
    fn empty_candidates_returns_none() {
        assert!(select_node_for_placement(&[]).is_none());
    }

    #[test]
    fn warm_node_beats_cold_node_regardless_of_load() {
        let candidates = vec![
            candidate("cold-idle", Warmth::Cold, 0.0, 0),
            candidate("warm-loaded", Warmth::Warm, 90.0, 5),
        ];
        let chosen = select_node_for_placement(&candidates).unwrap();
        assert_eq!(chosen.name, "warm-loaded");
    }

    #[test]
    fn ties_on_warmth_break_on_active_service_count() {
        let candidates = vec![
            candidate("warm-busy", Warmth::Warm, 50.0, 4),
            candidate("warm-idle", Warmth::Warm, 50.0, 1),
        ];
        let chosen = select_node_for_placement(&candidates).unwrap();
        assert_eq!(chosen.name, "warm-idle");
    }

    #[test]
    fn ties_on_warmth_and_count_break_on_gpu_utilization() {
        let candidates = vec![
            candidate("warm-hot", Warmth::Warm, 80.0, 2),
            candidate("warm-cool", Warmth::Warm, 20.0, 2),
        ];
        let chosen = select_node_for_placement(&candidates).unwrap();
        assert_eq!(chosen.name, "warm-cool");
    }

    #[test]
    fn single_candidate_is_always_chosen() {
        let candidates = vec![candidate("only-node", Warmth::Cold, 99.0, 10)];
        let chosen = select_node_for_placement(&candidates).unwrap();
        assert_eq!(chosen.name, "only-node");
    }

    #[test]
    fn replacement_excludes_preempted_and_picks_warmest_survivor() {
        let candidates = vec![
            candidate("preempted", Warmth::Warm, 0.1, 0),
            candidate("survivor-warm", Warmth::Warm, 0.2, 0),
            candidate("survivor-warming", Warmth::Warming, 0.1, 0),
        ];
        let chosen = select_replacement_node(
            &candidates,
            "preempted",
            &PlacementStrategy::WarmthFirst,
            None,
        );
        // preempted is excluded; among survivors the Warm one wins over Warming.
        assert_eq!(chosen, Some("survivor-warm".to_string()));
    }

    #[test]
    fn replacement_takes_a_cold_survivor() {
        // ADR-0011 D2: warmth orders survivors, it does not exclude them. Cold
        // for the fleet's model means the node starts slower, not that it
        // cannot take the load; capacity, preemption and the pool are filtered
        // by the caller. Equal warmth falls to the lower service count.
        let candidates = vec![
            candidate("preempted", Warmth::Warm, 0.1, 0),
            candidate("cold-busy", Warmth::Cold, 0.0, 3),
            candidate("cold-idle", Warmth::Cold, 0.0, 0),
        ];
        assert_eq!(
            select_replacement_node(
                &candidates,
                "preempted",
                &PlacementStrategy::WarmthFirst,
                None
            ),
            Some("cold-idle".to_string())
        );
    }

    #[test]
    fn replacement_still_prefers_a_warmer_survivor() {
        // Warmth still dominates load: a busy Warming survivor beats an idle
        // Cold one.
        let candidates = vec![
            candidate("preempted", Warmth::Warm, 0.1, 0),
            candidate("cold-idle", Warmth::Cold, 0.0, 0),
            candidate("warming-busy", Warmth::Warming, 0.9, 5),
        ];
        assert_eq!(
            select_replacement_node(
                &candidates,
                "preempted",
                &PlacementStrategy::WarmthFirst,
                None
            ),
            Some("warming-busy".to_string())
        );
    }

    #[test]
    fn replacement_holds_when_preempted_was_the_only_node() {
        let candidates = vec![candidate("preempted", Warmth::Warm, 0.1, 0)];
        // Excluding the only node leaves nothing => drain-and-hold.
        assert_eq!(
            select_replacement_node(
                &candidates,
                "preempted",
                &PlacementStrategy::WarmthFirst,
                None
            ),
            None
        );
    }

    // --- ADR-0007 efficiency-aware tests ---

    #[allow(clippy::too_many_arguments)]
    fn eff(
        name: &str,
        warmth: Warmth,
        util: f32,
        count: i32,
        hit: Option<f32>,
        tpj: Option<f32>,
    ) -> NodeCandidate {
        NodeCandidate {
            name: name.to_string(),
            own_replicas: 0,
            warmth,
            gpu_utilization: Some(util),
            active_service_count: Some(count),
            kv_cache_hit_rate: hit,
            // Freshly measured: these tests predate the horizon and assert
            // ordering, not staleness.
            kv_cache_hit_rate_age_secs: Some(0),
            tokens_per_joule: tpj,
            tokens_per_joule_age_secs: Some(0),
        }
    }

    /// Same, with an age on both efficiency signals — for the D2 horizon.
    fn eff_aged(
        name: &str,
        warmth: Warmth,
        hit: Option<f32>,
        tpj: Option<f32>,
        age_secs: Option<i64>,
    ) -> NodeCandidate {
        NodeCandidate {
            name: name.to_string(),
            own_replicas: 0,
            warmth,
            gpu_utilization: Some(50.0),
            active_service_count: Some(1),
            kv_cache_hit_rate: hit,
            kv_cache_hit_rate_age_secs: age_secs,
            tokens_per_joule: tpj,
            tokens_per_joule_age_secs: age_secs,
        }
    }

    #[test]
    fn capacity_excludes_a_node_that_cannot_run_the_pod() {
        assert!(!has_capacity_for(Some(0), 1));
        assert!(!has_capacity_for(Some(1), 2));
    }

    #[test]
    fn capacity_admits_a_node_with_enough_gpus() {
        assert!(has_capacity_for(Some(1), 1));
        assert!(has_capacity_for(Some(4), 1));
    }

    #[test]
    fn capacity_ignores_a_zero_gpu_request() {
        // A CPU-only fleet places anywhere, including nodes reporting no GPU.
        assert!(has_capacity_for(Some(0), 0));
        assert!(has_capacity_for(None, 0));
    }

    #[test]
    fn capacity_keeps_a_node_whose_capacity_is_unknown() {
        // ADR-0008 D3: an unreadable capacity must not exclude the node.
        // Treating "unknown" as "none" would turn one API read failure into a
        // fleet with no eligible nodes at all — a worse outcome than the
        // Pending pod the filter exists to prevent.
        assert!(has_capacity_for(None, 1));
        assert!(has_capacity_for(None, 8));
    }

    fn labels(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn node_pool_empty_selector_admits_every_node() {
        let empty = labels(&[]);
        assert!(matches_node_pool(
            Some(&labels(&[("pool", "batch")])),
            &empty
        ));
        assert!(matches_node_pool(Some(&labels(&[])), &empty));
        // No selector, nothing to verify: an unreadable node is admitted too.
        assert!(matches_node_pool(None, &empty));
    }

    #[test]
    fn node_pool_admits_a_node_with_every_label_and_more() {
        // Kubernetes schedules a Pod "onto nodes that have each of the labels
        // you specify"; labels the selector does not name do not matter.
        let sel = labels(&[("nvidia.com/gpu.present", "true"), ("pool", "inference")]);
        let node = labels(&[
            ("nvidia.com/gpu.present", "true"),
            ("pool", "inference"),
            ("kubernetes.io/hostname", "node-a"),
        ]);
        assert!(matches_node_pool(Some(&node), &sel));
    }

    #[test]
    fn node_pool_excludes_a_node_missing_a_label() {
        let sel = labels(&[("nvidia.com/gpu.present", "true"), ("pool", "inference")]);
        let node = labels(&[("nvidia.com/gpu.present", "true")]);
        assert!(!matches_node_pool(Some(&node), &sel));
    }

    #[test]
    fn node_pool_excludes_a_node_with_a_different_value() {
        let sel = labels(&[("pool", "inference")]);
        assert!(!matches_node_pool(
            Some(&labels(&[("pool", "batch")])),
            &sel
        ));
    }

    #[test]
    fn node_pool_excludes_a_node_whose_labels_are_unknown() {
        // Fail-closed, the opposite of capacity: a selector says where the
        // fleet may run, and an unreadable node cannot be shown to qualify.
        let sel = labels(&[("pool", "inference")]);
        assert!(!matches_node_pool(None, &sel));
    }

    #[test]
    fn derived_warmth_follows_the_service_phase() {
        // The phases phase_for writes (src/lib.rs): Ready, Warming, Pending.
        // None is a service the operator has not reconciled yet.
        let w = derive_warmth([
            ("ready-node", Some("Ready"), false),
            ("warming-node", Some("Warming"), false),
            ("pending-node", Some("Pending"), false),
            ("new-node", None, false),
        ]);
        assert_eq!(w.get("ready-node"), Some(&Warmth::Warm));
        assert_eq!(w.get("warming-node"), Some(&Warmth::Warming));
        assert_eq!(w.get("pending-node"), Some(&Warmth::Cold));
        assert_eq!(w.get("new-node"), Some(&Warmth::Cold));
        assert_eq!(w.get("no-service-node"), None);
    }

    #[test]
    fn derived_warmth_takes_the_warmest_service_on_a_node() {
        let w = derive_warmth([
            ("node-a", Some("Pending"), false),
            ("node-a", Some("Ready"), false),
            ("node-a", Some("Warming"), false),
        ]);
        assert_eq!(w.get("node-a"), Some(&Warmth::Warm));
    }

    #[test]
    fn derived_warmth_skips_the_fleets_own_children() {
        // ADR-0011 postscript: the fleet's own placements count as load, not
        // warmth; a Ready child must not pull the next replica onto its node.
        let w = derive_warmth([
            ("own-node", Some("Ready"), true),
            ("shared-node", Some("Ready"), true),
            ("shared-node", Some("Warming"), false),
        ]);
        assert_eq!(w.get("own-node"), None);
        assert_eq!(w.get("shared-node"), Some(&Warmth::Warming));
    }

    #[test]
    fn warmer_follows_the_ranking_scale_both_ways() {
        let all = [Warmth::Cold, Warmth::Warming, Warmth::Warm];
        for a in &all {
            for b in &all {
                let w = warmer(a.clone(), b.clone());
                assert_eq!(warmth_rank(&w), warmth_rank(a).max(warmth_rank(b)));
            }
        }
    }

    #[test]
    fn ea_expired_signal_loses_to_fresh_one() {
        // ADR-0008 D2: the stale node has the better number and still loses,
        // because past the horizon it ranks as if it had never been measured.
        let candidates = vec![
            eff_aged(
                "stale-excellent",
                Warmth::Warm,
                Some(0.9),
                Some(90.0),
                Some(600),
            ),
            eff_aged("fresh-poor", Warmth::Warm, Some(0.1), Some(5.0), Some(10)),
        ];
        let chosen = select_node_efficiency_aware(&candidates, Some(60)).unwrap();
        assert_eq!(chosen.name, "fresh-poor");
    }

    #[test]
    fn ea_without_horizon_age_is_ignored() {
        // Unset horizon is today's behaviour: the better signal wins whatever
        // its age. A field that changed ranking by existing would be a trap.
        let candidates = vec![
            eff_aged(
                "stale-excellent",
                Warmth::Warm,
                Some(0.9),
                Some(90.0),
                Some(86_400),
            ),
            eff_aged("fresh-poor", Warmth::Warm, Some(0.1), Some(5.0), Some(0)),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "stale-excellent");
    }

    #[test]
    fn ea_warmth_dominates_perfect_efficiency_signals() {
        let candidates = vec![
            eff("cold-perfect", Warmth::Cold, 0.0, 0, Some(0.99), Some(50.0)),
            eff("warm-unmeasured", Warmth::Warm, 90.0, 5, None, None),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "warm-unmeasured");
    }

    #[test]
    fn ea_tokens_per_joule_beats_hit_rate_within_class() {
        // ADR-0008 D4, energy before cache: higher tokens-per-joule wins even
        // against a much better observed hit-rate. The hit-rate belongs to the
        // engine already running on that node; the replica being placed will
        // start cold there regardless.
        let candidates = vec![
            eff("high-tpj", Warmth::Warm, 10.0, 1, Some(0.30), Some(90.0)),
            eff("high-hit", Warmth::Warm, 80.0, 4, Some(0.70), Some(5.0)),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "high-tpj");
    }

    #[test]
    fn ea_hit_rate_breaks_tokens_per_joule_tie() {
        // Demoted, not removed: with energy equal, the cache signal still
        // orders the candidates.
        let candidates = vec![
            eff("low-hit", Warmth::Warm, 10.0, 1, Some(0.30), Some(7.0)),
            eff("high-hit", Warmth::Warm, 80.0, 4, Some(0.70), Some(7.0)),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "high-hit");
    }

    #[test]
    fn ea_measured_beats_unmeasured_within_class() {
        // Even a poor observed hit-rate outranks an absent signal.
        let candidates = vec![
            eff("unmeasured", Warmth::Warm, 5.0, 0, None, None),
            eff("measured-poor", Warmth::Warm, 50.0, 3, Some(0.05), None),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "measured-poor");
    }

    #[test]
    fn ea_invalid_signal_degrades_to_absent() {
        // NaN / out-of-domain values must not poison the order: the NaN
        // candidate ranks as unmeasured and loses to a valid observation.
        let candidates = vec![
            eff(
                "nan-hit",
                Warmth::Warm,
                5.0,
                0,
                Some(f32::NAN),
                Some(f32::INFINITY),
            ),
            eff("neg-hit", Warmth::Warm, 5.0, 0, Some(-0.2), Some(-1.0)),
            eff("valid", Warmth::Warm, 80.0, 4, Some(0.10), Some(0.5)),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "valid");
    }

    #[test]
    fn ea_no_signals_degenerates_to_warmth_then_util_then_count() {
        // Fail-open tail: with no efficiency signal on any candidate the
        // efficiency tiers are always Equal. Note the tail is util > count per ADR-0007, the
        // inverse of WarmthFirst's count > util — documented divergence.
        let candidates = vec![
            eff("high-util", Warmth::Warm, 80.0, 1, None, None),
            eff("low-util", Warmth::Warm, 20.0, 4, None, None),
        ];
        let chosen = select_node_efficiency_aware(&candidates, None).unwrap();
        assert_eq!(chosen.name, "low-util");
    }

    #[test]
    fn ea_dispatch_selects_comparator_per_strategy() {
        // Same fleet, same tie situation: EfficiencyAware resolves on the
        // hit-rate tier, WarmthFirst ignores it and resolves on count.
        let candidates = vec![
            eff("good-cache-busy", Warmth::Warm, 50.0, 4, Some(0.80), None),
            eff("bad-cache-idle", Warmth::Warm, 50.0, 1, Some(0.20), None),
        ];
        let ea = select_node_with_strategy(&candidates, &PlacementStrategy::EfficiencyAware, None);
        let wf = select_node_with_strategy(&candidates, &PlacementStrategy::WarmthFirst, None);
        assert_eq!(ea.unwrap().name, "good-cache-busy");
        assert_eq!(wf.unwrap().name, "bad-cache-idle");
    }
}
