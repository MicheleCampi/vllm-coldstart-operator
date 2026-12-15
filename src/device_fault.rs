//! ADR-0038: no drain for a pod evicted from a faulty device.
//!
//! A `NoExecute` DeviceTaintRule makes the device taint eviction controller
//! delete every pod whose claim holds that device. It deletes with the pod's
//! own grace period, and it marks the pod first with the condition
//! `DisruptionTarget`, reason `DeletionByDeviceTaintManager`
//! (pkg/controller/devicetainteviction). A serving pod then sleeps through
//! its ADR-0019 pre-stop drain (110 s) and keeps its node's CPU and memory
//! for that long. The drain only helps a stream that can still finish, and on
//! a device that the cluster has just declared faulty none can: live A-033 on
//! a real L4 (D-0221, finding F11) spent 110 s of a 204 s repair in it, and
//! the replacement read "Insufficient cpu/memory" while it ran.
//!
//! This watcher shortens the deletion of such a pod to
//! [`FAULT_GRACE_SECONDS`]: a second delete with a shorter grace period, which
//! the API server applies to the pending deletion and the kubelet honours by
//! cutting the pre-stop hook short. Only that reason triggers it: an eviction
//! for any other cause (a node drain, a rollout, ADR-0028's node shutdown)
//! keeps the drain.

use futures::StreamExt;
use k8s_openapi::api::core::v1::Pod;
use kube::{
    api::{Api, DeleteParams},
    runtime::{watcher, WatchStreamExt},
    Client, ResourceExt,
};
use tracing::{info, warn};

/// The condition reason the device taint eviction controller sets before it
/// deletes a pod (Kubernetes 1.33+, GA with device taints in 1.37).
pub const DEVICE_TAINT_REASON: &str = "DeletionByDeviceTaintManager";

/// Grace left to a pod evicted from a faulty device: SIGTERM, then the
/// ADR-0029 exit margin for vLLM's engine processes before SIGKILL. No
/// pre-stop drain.
pub const FAULT_GRACE_SECONDS: i64 = 5;

/// True when the pod is being deleted because a device it holds is tainted
/// `NoExecute`.
pub fn evicted_by_device_taint(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_some()
        && pod
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|cs| {
                cs.iter().any(|c| {
                    c.type_ == "DisruptionTarget"
                        && c.status == "True"
                        && c.reason.as_deref() == Some(DEVICE_TAINT_REASON)
                })
            })
}

/// True when the pod should get the shorter deletion: evicted from a faulty
/// device, and its pending deletion still longer than the fault grace (so a
/// pod already shortened is left alone and the watch does not loop).
pub fn to_shorten(pod: &Pod) -> bool {
    evicted_by_device_taint(pod)
        && pod
            .metadata
            .deletion_grace_period_seconds
            .is_none_or(|g| g > FAULT_GRACE_SECONDS)
}

async fn shorten(client: &Client, pod: &Pod) {
    let (ns, name) = (pod.namespace().unwrap_or_default(), pod.name_any());
    let api: Api<Pod> = Api::namespaced(client.clone(), &ns);
    let dp = DeleteParams {
        grace_period_seconds: Some(FAULT_GRACE_SECONDS as u32),
        ..Default::default()
    };
    match api.delete(&name, &dp).await {
        Ok(_) => info!(
            "pod {ns}/{name} evicted from a faulty device: deletion shortened to {FAULT_GRACE_SECONDS} s, no drain"
        ),
        Err(kube::Error::Api(s)) if s.code == 404 => {}
        Err(e) => warn!("pod {ns}/{name} evicted from a faulty device: shortening its deletion failed: {e}"),
    }
}

/// Watch this operator's pods for the rest of the process; the stream never
/// ends.
pub async fn run(client: Client, manager: &'static str) {
    let pods: Api<Pod> = Api::all(client.clone());
    let cfg = watcher::Config::default().labels(&format!("app.kubernetes.io/managed-by={manager}"));
    watcher(pods, cfg)
        .default_backoff()
        .applied_objects()
        .for_each(|res| {
            let client = client.clone();
            async move {
                match res {
                    Ok(pod) if to_shorten(&pod) => shorten(&client, &pod).await,
                    Ok(_) => {}
                    Err(e) => warn!("pod watch error: {e}"),
                }
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(deleting: Option<i64>, reason: Option<&str>) -> Pod {
        let mut meta = json!({"name": "p", "namespace": "ns"});
        if let Some(g) = deleting {
            meta["deletionTimestamp"] = json!("2026-12-14T18:49:45Z");
            meta["deletionGracePeriodSeconds"] = json!(g);
        }
        let mut conditions = vec![json!({"type": "Ready", "status": "False"})];
        if let Some(r) = reason {
            conditions.push(json!({"type": "DisruptionTarget", "status": "True", "reason": r}));
        }
        serde_json::from_value(json!({"metadata": meta, "status": {"conditions": conditions}}))
            .unwrap()
    }

    #[test]
    fn a_device_taint_eviction_loses_its_drain() {
        assert!(to_shorten(&pod(Some(120), Some(DEVICE_TAINT_REASON))));
    }

    #[test]
    fn other_evictions_keep_their_drain() {
        // Node drain through the Eviction API, node lifecycle taints, a
        // rollout (no condition): the drain is what they rely on.
        assert!(!to_shorten(&pod(Some(120), Some("EvictionByEvictionAPI"))));
        assert!(!to_shorten(&pod(Some(120), Some("DeletionByTaintManager"))));
        assert!(!to_shorten(&pod(Some(120), None)));
    }

    #[test]
    fn only_pods_being_deleted_and_only_once() {
        // The condition is set just before the delete: not yet deleting.
        assert!(!to_shorten(&pod(None, Some(DEVICE_TAINT_REASON))));
        // Already shortened (or shorter): leave it, so the watch does not loop.
        assert!(!to_shorten(&pod(
            Some(FAULT_GRACE_SECONDS),
            Some(DEVICE_TAINT_REASON)
        )));
        assert!(!to_shorten(&pod(Some(1), Some(DEVICE_TAINT_REASON))));
    }
}
