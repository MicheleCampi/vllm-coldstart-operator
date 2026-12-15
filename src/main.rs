use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::apps::v1::{
    Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment,
};
use k8s_openapi::api::core::v1::{
    Capabilities, Pod, PodResourceClaim, PodSecurityContext, ResourceClaim as ContainerClaim,
    SeccompProfile, SecurityContext,
};
use k8s_openapi::api::core::v1::{
    Container, ContainerPort, EmptyDirVolumeSource, EnvVar, ExecAction, HTTPGetAction,
    HostPathVolumeSource, Lifecycle, LifecycleHandler, PodSpec, PodTemplateSpec, Probe,
    ResourceRequirements, Service, ServicePort, ServiceSpec, SleepAction, TopologySpreadConstraint,
    Volume, VolumeMount,
};
use k8s_openapi::api::core::v1::{EnvVarSource, SecretKeySelector};
use k8s_openapi::api::networking::v1::{
    NetworkPolicy, NetworkPolicyIngressRule, NetworkPolicyPeer, NetworkPolicyPort,
    NetworkPolicySpec,
};
use k8s_openapi::api::resource::v1::{
    DeviceClaim, DeviceRequest, ExactDeviceRequest, ResourceClaimSpec, ResourceClaimTemplate,
    ResourceClaimTemplateSpec,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::{
    api::{Api, ListParams, ObjectMeta, Patch, PatchParams},
    runtime::{
        controller::{Action, Controller},
        watcher,
    },
    Client, Resource, ResourceExt,
};
use serde_json::json;
use thiserror::Error;
use tracing::{info, warn};

use vllm_coldstart_operator::fleet_types::FLEET_LABEL;
use vllm_coldstart_operator::reconcile_timeout::{bounded, RECONCILE_TIMEOUT};
use vllm_coldstart_operator::{
    conditions_for, device_count, metrics::Metrics, status_for, with_replica_failure,
    with_unschedulable, CpuPolicy, ModelSignature, Rollout, VllmService, VllmServiceSpec,
    VllmServiceStatus, WarmupRequest, WarmupStrategy, ZoneSpread, DEVICE_CLAIM, NON_ROOT_ENV,
    NON_ROOT_HOME, RESERVED_ENV,
};

mod device_fault;
mod fleet_controller;
mod node_drain;
mod provision;

const MANAGER: &str = "vllm-coldstart-operator";

/// Pods carrying `CLIENT_LABEL=<VllmService name>` in the same namespace
/// may call the vLLM port; everything else is denied (threat model I2).
const CLIENT_LABEL: &str = "inference.michelecampi.dev/client";
/// Namespace allowed to scrape vLLM metrics on port 8000 (Alloy on gke).
const DEFAULT_METRICS_NAMESPACE: &str = "monitoring";

#[derive(Debug, Error)]
enum Error {
    #[error("Kube API error: {0}")]
    Kube(#[from] kube::Error),
    #[error("VllmService is missing its namespace")]
    MissingNamespace,
    #[error("reconcile did not finish within {0:?}")]
    Timeout(Duration),
}

impl Error {
    /// Stable, low-cardinality label for the failures metric.
    fn metric_label(&self) -> &'static str {
        match self {
            Error::Kube(_) => "kube",
            Error::MissingNamespace => "missing_namespace",
            Error::Timeout(_) => "timeout",
        }
    }
}

struct Context {
    client: Client,
    metrics: Metrics,
}

/// Drain window for serving pods, in seconds. On termination the pod leaves
/// Service endpoints immediately (new requests route to the replacement);
/// in-flight generations get this long to complete after SIGTERM before the
/// kubelet kills the pod. Bounds the tail of a make-before-break move.
/// Deliberately a constant, not a spec field: the drain window is operator
/// policy in v1 (same YAGNI stance as ADR-0005's deferred hysteresis).
const TERMINATION_GRACE_SECONDS: i64 = 120;
/// ADR-0019: before SIGTERM every child pod sleeps this long while its
/// endpoint leaves the Service, so a stream in flight can finish even when
/// the serving process exits on SIGTERM, as the llm-d simulator does within
/// 0.3 s. About twice the longest response measured on one L4 on the CI
/// load profile (53.7 s, 589 tokens, B-005); ADR-0024 raised it from 30 s,
/// which cut such streams once the simulator ran at the L4's speed.
const PRE_STOP_SLEEP_SECONDS: i64 = 110;
/// ADR-0038: the drain ends early once the local server has nothing in
/// flight, but never before this: the time for its endpoint to leave the
/// Service and the routers in front of it, so no new request arrives after.
const DRAIN_MIN_SECONDS: i64 = 15;
const _: () = assert!(DRAIN_MIN_SECONDS < PRE_STOP_SLEEP_SECONDS);
/// ADR-0038: the pre-stop drain. After `DRAIN_MIN_SECONDS` it reads the
/// server's own gauges (`vllm:num_requests_running` and `_waiting`, served
/// without the API key) once a second and returns when both are 0; it
/// returns at `PRE_STOP_SLEEP_SECONDS` at the latest, as the ADR-0019 sleep
/// did. A server whose metrics do not answer is drained for the full time.
/// argv[1] and argv[2] are the minimum and the maximum, in seconds.
const DRAIN_SCRIPT: &str = r#"import sys, time, urllib.request as u
t0 = time.monotonic()
low, high = float(sys.argv[1]), float(sys.argv[2])
time.sleep(low)
while time.monotonic() - t0 < high:
    try:
        t = u.urlopen("http://127.0.0.1:8000/metrics", timeout=2).read().decode()
        g = [l for l in t.splitlines() if l.startswith(("vllm:num_requests_running", "vllm:num_requests_waiting"))]
        if g and sum(float(l.rsplit(" ", 1)[1]) for l in g) == 0:
            sys.exit(0)
    except Exception:
        pass
    time.sleep(1)
"#;

/// ADR-0038: the pre-stop command. An image without python3 (the llm-d
/// simulator) keeps the fixed ADR-0019 sleep, through the shell.
fn drain_command() -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        format!(
            r#"python3 -c "$1" {DRAIN_MIN_SECONDS} {PRE_STOP_SLEEP_SECONDS} 2>/dev/null || sleep {PRE_STOP_SLEEP_SECONDS}"#
        ),
        "drain".to_string(),
        DRAIN_SCRIPT.to_string(),
    ]
}

/// Grace for a pod with no GPU: the pre-stop sleep, then 10 s for the process.
const CPU_TERMINATION_GRACE_SECONDS: i64 = PRE_STOP_SLEEP_SECONDS + 10;
/// ADR-0029: what vLLM needs after its in-flight requests end or are
/// aborted to stop its engine processes and exit, before the kubelet's
/// SIGKILL.
const VLLM_EXIT_MARGIN_SECONDS: i64 = 5;
/// ADR-0029: `vllm serve --shutdown-timeout`, derived from the grace. vLLM's
/// default is 0: on SIGTERM it aborts every request still running. With this
/// value a request still running when the pre-stop sleep ends keeps going
/// for the rest of the grace, less the exit margin, instead of being
/// aborted while the kubelet would still let it finish. The pre-stop sleep
/// stays the drain (ADR-0019); this closes the gap after it.
const VLLM_SHUTDOWN_TIMEOUT_SECONDS: i64 =
    TERMINATION_GRACE_SECONDS - PRE_STOP_SLEEP_SECONDS - VLLM_EXIT_MARGIN_SECONDS;
const _: () = assert!(VLLM_SHUTDOWN_TIMEOUT_SECONDS > 0);

/// True when the spec asks for a real vLLM server: GPUs, or CPU-only with
/// both `cpu` and `memory` set. False is the inert placeholder.
/// The startup probe's warmup: one completion against the local server, as
/// a client would send it, long enough to run decode steps and not only the
/// prefill: a sentence prompt and 16 tokens. Any error (server not up yet,
/// no model listed, non-2xx, timeout) exits non-zero, so the probe retries;
/// the server keeps its warm state across retries.
const WARMUP_SCRIPT: &str = r#"import json, os, urllib.request as u
h = {"Content-Type": "application/json"}
k = os.environ.get("VLLM_API_KEY")
if k:
    h["Authorization"] = "Bearer " + k
b = "http://127.0.0.1:8000"
m = json.load(u.urlopen(u.Request(b + "/v1/models", headers=h), timeout=10))["data"][0]["id"]
d = json.dumps({"model": m, "prompt": "Write one sentence about the sea.", "max_tokens": 16}).encode()
u.urlopen(u.Request(b + "/v1/completions", data=d, headers=h), timeout=110).read()
"#;

/// ADR-0031: the startup probe's warmup when `spec.warmupRequests` is set.
/// It sends the requests of argv[1] (the field as JSON) in order, each with
/// a prompt of `promptTokens` words from a fixed list and exactly
/// `maxTokens` output tokens, streamed or not, to the completions or chat
/// API. All of them share one 110 s deadline, inside the probe's 120 s
/// timeout; any error exits non-zero and the probe retries. The prompt is
/// built in the pod, so a long prompt does not grow the pod template.
/// No sampling parameter is set: the requests sample with the server's
/// defaults, as clients do. v0.21.0 sent temperature 0, which left the
/// sampling path cold (ADR-0032 amendment 3: the first sampled request after
/// Ready took 2-3x the second).
const WARMUP_SHAPED_SCRIPT: &str = r#"import json, os, sys, time, urllib.request as u
end = time.monotonic() + 110
h = {"Content-Type": "application/json"}
k = os.environ.get("VLLM_API_KEY")
if k:
    h["Authorization"] = "Bearer " + k
b = "http://127.0.0.1:8000"
m = json.load(u.urlopen(u.Request(b + "/v1/models", headers=h), timeout=10))["data"][0]["id"]
w = ("cluster node pod model token request latency budget queue kernel memory "
     "cache batch stream engine worker region zone policy release image chart "
     "metric trace signal error retry timeout drain label owner team account").split()
for r in json.loads(sys.argv[1]):
    p = " ".join(w[i % len(w)] for i in range(r["promptTokens"]))
    n = r["maxTokens"]
    d = {"model": m, "max_tokens": n, "min_tokens": n, "ignore_eos": True,
         "stream": bool(r.get("stream"))}
    if r.get("api") == "ChatCompletions":
        path, d["messages"] = "/v1/chat/completions", [{"role": "user", "content": p}]
    else:
        path, d["prompt"] = "/v1/completions", p
    t = end - time.monotonic()
    if t <= 1:
        sys.exit("warmup requests did not finish in 110 s")
    u.urlopen(u.Request(b + path, data=json.dumps(d).encode(), headers=h), timeout=t).read()
"#;

/// The startup probe's command (ADR-0031): the built-in warmup, byte for
/// byte as in v0.17.0-v0.20.0, unless the spec lists its own requests.
fn warmup_command(requests: &[WarmupRequest]) -> Vec<String> {
    let mut cmd = vec!["python3".to_string(), "-c".to_string()];
    if requests.is_empty() {
        cmd.push(WARMUP_SCRIPT.to_string());
    } else {
        cmd.push(WARMUP_SHAPED_SCRIPT.to_string());
        cmd.push(serde_json::to_string(requests).expect("warmup requests serialize"));
    }
    cmd
}

/// ADR-0033: where a signed model's verified copy lives in the pod. The
/// fetch container writes it, the verify container and vLLM read it.
const MODEL_DIR: &str = "/model";
/// ADR-0033: the OMS signature inside the model location, the name
/// `model_signing sign` writes by default.
const MODEL_SIGNATURE_FILE: &str = "model.sig";
/// ADR-0033: copies an s3:// location into the pod (AWS CLI v2, which takes
/// EKS Pod Identity and IRSA credentials). Pinned by tag and digest (the
/// multi-architecture index); a release moves it on purpose.
const MODEL_FETCH_IMAGE: &str = "docker.io/amazon/aws-cli:2.43.3@sha256:60216609894490414bd7b7e59738bd5fccbc885d131dd2d862c704766307c25d";
/// ADR-0033: the OpenSSF Model Signing CLI, Sigstore's own image (minimal
/// variant), built and attested by sigstore/model-transparency's release
/// workflow. Pinned by tag and digest.
const MODEL_VERIFY_IMAGE: &str = "ghcr.io/sigstore/model-transparency-cli:v1.1.1-minimal@sha256:edeb1f13e622daceddae2e4e3d54d74284455191efb213f741532aa3cffe37c0";

/// ADR-0033: the init containers of a signed model. `model-fetch` copies
/// the s3:// location (weights and `model.sig`) into the pod's model volume;
/// `model-verify` checks every file of the copy against the signature and
/// the expected signer, and fails on a missing signature, another signer,
/// or a file changed, added or removed. Init containers run in order and
/// each must succeed, so vLLM never starts on weights that failed. The
/// verifier mounts the copy read only. Both take the server's CPU and
/// memory (an init container does not add to the pod's request) and its
/// security context; the fetch gets the spec's plain env (region, endpoint),
/// never the API key.
fn model_init_containers(
    svc: &VllmService,
    sig: &ModelSignature,
    resources: &ResourceRequirements,
    security_context: &SecurityContext,
) -> Vec<Container> {
    let source = format!("{}/", svc.spec.model.trim_end_matches('/'));
    let mut env: Vec<EnvVar> = non_root_env(&svc.spec);
    env.extend(
        svc.spec
            .env
            .iter()
            .filter(|v| user_env_allowed(&svc.spec, &v.name))
            .map(|v| EnvVar {
                name: v.name.clone(),
                value: Some(v.value.clone()),
                ..Default::default()
            }),
    );
    // ADR-0036: a non-root pod gives the verifier a writable home too
    // (sigstore's trust root cache).
    let home_env = non_root_env(&svc.spec);
    let mount = |read_only: bool| {
        let mut m = vec![VolumeMount {
            name: "model".to_string(),
            mount_path: MODEL_DIR.to_string(),
            read_only: read_only.then_some(true),
            ..Default::default()
        }];
        if svc.spec.run_as_user.is_some() {
            m.push(home_mount());
        }
        Some(m)
    };
    let fetch = Container {
        name: "model-fetch".to_string(),
        image: Some(MODEL_FETCH_IMAGE.to_string()),
        command: Some(vec!["aws".to_string()]),
        args: Some(vec![
            "s3".to_string(),
            "cp".to_string(),
            "--recursive".to_string(),
            "--only-show-errors".to_string(),
            source,
            format!("{MODEL_DIR}/"),
        ]),
        env: (!env.is_empty()).then_some(env),
        resources: Some(resources.clone()),
        volume_mounts: mount(false),
        security_context: Some(security_context.clone()),
        ..Default::default()
    };
    let verify = Container {
        name: "model-verify".to_string(),
        image: Some(MODEL_VERIFY_IMAGE.to_string()),
        command: Some(vec!["model_signing".to_string()]),
        args: Some(vec![
            "verify".to_string(),
            "sigstore".to_string(),
            "--signature".to_string(),
            format!("{MODEL_DIR}/{MODEL_SIGNATURE_FILE}"),
            "--identity".to_string(),
            sig.identity.clone(),
            "--identity_provider".to_string(),
            sig.issuer.clone(),
            MODEL_DIR.to_string(),
        ]),
        env: (!home_env.is_empty()).then_some(home_env),
        resources: Some(resources.clone()),
        volume_mounts: mount(true),
        security_context: Some(security_context.clone()),
        ..Default::default()
    };
    vec![fetch, verify]
}

/// ADR-0036: the variables a non-root pod needs (`runAsUser` set), else none.
fn non_root_env(spec: &VllmServiceSpec) -> Vec<EnvVar> {
    if spec.run_as_user.is_none() {
        return Vec::new();
    }
    [
        ("HOME", NON_ROOT_HOME),
        ("USER", "vllm"),
        ("LOGNAME", "vllm"),
    ]
    .iter()
    .map(|(n, v)| EnvVar {
        name: n.to_string(),
        value: Some(v.to_string()),
        ..Default::default()
    })
    .collect()
}

/// Whether `spec.env` may set this variable: never the operator's own, and
/// not HOME, USER or LOGNAME when the operator sets them (ADR-0036).
fn user_env_allowed(spec: &VllmServiceSpec, name: &str) -> bool {
    !RESERVED_ENV.contains(&name) && !(spec.run_as_user.is_some() && NON_ROOT_ENV.contains(&name))
}

fn home_mount() -> VolumeMount {
    VolumeMount {
        name: "home".to_string(),
        mount_path: NON_ROOT_HOME.to_string(),
        ..Default::default()
    }
}

/// ADR-0037: the scheduler's message on a pod it could not place.
fn unschedulable_reason(pod: &Pod) -> Option<String> {
    pod.status
        .as_ref()?
        .conditions
        .iter()
        .flatten()
        .find_map(|c| {
            (c.type_ == "PodScheduled"
                && c.status == "False"
                && c.reason.as_deref() == Some("Unschedulable"))
            .then(|| c.message.clone())
            .flatten()
        })
}

fn is_serving(spec: &VllmServiceSpec) -> bool {
    spec.gpu > 0 || (spec.cpu.is_some() && spec.memory.is_some())
}

/// ADR-0037: the ResourceClaimTemplate a serving pod claims its devices
/// from, when the spec names a DeviceClass. The inert placeholder holds no
/// device.
fn device_claim(svc: &VllmService) -> Option<String> {
    if !is_serving(&svc.spec) {
        return None;
    }
    // A template's spec is immutable: its name carries a digest of what it
    // asks for, so a new class or count is a new template and a rolling
    // update, never a rejected patch. The old template stays until the
    // VllmService is deleted (owner reference); a ReplicaSet of the
    // previous spec can still create its pods.
    let class = svc.spec.device_class_name.as_deref()?;
    let digest = fnv1a32(format!("{class}/{}", device_count(svc.spec.gpu)).as_bytes());
    Some(format!("{}-{DEVICE_CLAIM}-{digest:08x}", svc.name_any()))
}

/// FNV-1a, 32 bits: stable across Rust releases, unlike std's hasher, so a
/// toolchain upgrade never renames a claim template and rolls every model.
fn fnv1a32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

/// ADR-0037: the owned ResourceClaimTemplate behind `device_claim`: one
/// request of `device_count` devices of the spec's DeviceClass. Each pod of
/// the Deployment gets its own ResourceClaim from it, released with the pod.
fn build_claim_template(svc: &VllmService) -> Result<Option<ResourceClaimTemplate>, Error> {
    let (Some(name), Some(class)) = (device_claim(svc), svc.spec.device_class_name.clone()) else {
        return Ok(None);
    };
    let ns = svc.namespace().ok_or(Error::MissingNamespace)?;
    let mut labels = BTreeMap::new();
    labels.insert("app".to_string(), svc.name_any());
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGER.to_string(),
    );
    Ok(Some(ResourceClaimTemplate {
        metadata: ObjectMeta {
            name: Some(name),
            namespace: Some(ns),
            labels: Some(labels),
            owner_references: Some(vec![svc.controller_owner_ref(&()).unwrap()]),
            ..Default::default()
        },
        spec: ResourceClaimTemplateSpec {
            metadata: None,
            spec: ResourceClaimSpec {
                devices: Some(DeviceClaim {
                    requests: Some(vec![DeviceRequest {
                        name: DEVICE_CLAIM.to_string(),
                        exactly: Some(ExactDeviceRequest {
                            device_class_name: class,
                            allocation_mode: Some("ExactCount".to_string()),
                            count: Some(device_count(svc.spec.gpu)),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
            },
        },
    }))
}

fn build_deployment(svc: &VllmService) -> Result<Deployment, Error> {
    let name = svc.name_any();
    let ns = svc.namespace().ok_or(Error::MissingNamespace)?;

    let mut labels = BTreeMap::new();
    labels.insert("app".to_string(), name.clone());
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGER.to_string(),
    );

    // ADR-0014: the selector stays `labels`, byte for byte, because a
    // Deployment's selector is immutable. A fleet's child adds the fleet
    // label to its pods only, so the fleet's scale selector matches them.
    let mut pod_labels = labels.clone();
    if let Some(fleet) = svc.labels().get(FLEET_LABEL) {
        pod_labels.insert(FLEET_LABEL.to_string(), fleet.clone());
    }

    let enforce_eager = matches!(svc.spec.warmup_strategy, WarmupStrategy::Eager);

    // A real vLLM workload is either a GPU request, or a CPU-only request
    // that sizes itself (cpu and memory both set: an unsized CPU vLLM pod
    // would take the LimitRange default or none). Everything else is the
    // inert CI placeholder (gpu=0, pause image, no sizing), which stays a
    // do-nothing pod. Only serving pods get the serving command, the
    // shared-memory volume and the tuning args; only GPU pods get the GPU
    // limit and the GPU driver path.
    let gpu = svc.spec.gpu > 0;
    let serving = is_serving(&svc.spec);
    // ADR-0033: only a serving pod loads weights, so only it verifies them.
    let signature = svc.spec.model_signature.as_ref().filter(|_| serving);

    // GPU resource limit, only when requested. With gpu=0 (CI / CPU-only)
    // the container requests no GPU and schedules on any node.
    // Serving: GPU limit, plus CPU as a request only (a fractional CPU limit
    // throttles the tokenizer) and memory as request = limit (guaranteed,
    // OOM is a sizing signal). ADR-0029: cpuPolicy Exclusive adds a CPU
    // limit equal to the request, whole cores by the CRD's rule, so the pod
    // is Guaranteed and the static CPU manager gives it cores of its own. Unset fields emit nothing, so the namespace LimitRange
    // default applies. Placeholder: a tiny fixed request, so an inert pause
    // pod does not reserve the LimitRange default (2 CPU / 12Gi today).
    let resources = {
        let mut requests = BTreeMap::new();
        let mut limits = BTreeMap::new();
        if serving {
            // ADR-0037: with a DeviceClass the devices come from the pod's
            // DRA claim (below), not from the device-plugin limit.
            if gpu && svc.spec.device_class_name.is_none() {
                limits.insert(
                    "nvidia.com/gpu".to_string(),
                    Quantity(svc.spec.gpu.to_string()),
                );
            }
            if let Some(c) = &svc.spec.cpu {
                requests.insert("cpu".to_string(), Quantity(c.clone()));
                if svc.spec.cpu_policy == CpuPolicy::Exclusive {
                    limits.insert("cpu".to_string(), Quantity(c.clone()));
                }
            }
            if let Some(m) = &svc.spec.memory {
                requests.insert("memory".to_string(), Quantity(m.clone()));
                limits.insert("memory".to_string(), Quantity(m.clone()));
            }
        } else {
            requests.insert("cpu".to_string(), Quantity("10m".to_string()));
            requests.insert("memory".to_string(), Quantity("16Mi".to_string()));
        }
        Some(ResourceRequirements {
            requests: (!requests.is_empty()).then_some(requests),
            limits: (!limits.is_empty()).then_some(limits),
            claims: device_claim(svc).map(|_| {
                vec![ContainerClaim {
                    name: DEVICE_CLAIM.to_string(),
                    request: None,
                }]
            }),
        })
    };

    // Invocation. The vllm/vllm-openai image's entrypoint is `vllm serve`,
    // but we set command+args explicitly so the operator does not depend on
    // the image's entrypoint staying stable across tags. `vllm serve` takes
    // the model as a positional argument; warmupStrategy maps to
    // --enforce-eager (CUDA graphs off => faster cold start); extraArgs
    // carries per-deployment engine tuning (e.g. --max-model-len,
    // --gpu-memory-utilization). The placeholder keeps the pause entrypoint.
    let (command, args) = if serving {
        // ADR-0033: a signed model is served from its verified copy, under
        // its own name (before extraArgs, which may still rename it).
        let mut a = vec![
            if signature.is_some() {
                MODEL_DIR.to_string()
            } else {
                svc.spec.model.clone()
            },
            "--host".to_string(),
            "0.0.0.0".to_string(),
            "--port".to_string(),
            "8000".to_string(),
        ];
        if signature.is_some() {
            a.push("--served-model-name".to_string());
            a.push(svc.spec.model.clone());
        }
        if enforce_eager {
            a.push("--enforce-eager".to_string());
        }
        // ADR-0029. Before extraArgs: vLLM's parser keeps the last value, so
        // a service that sets its own --shutdown-timeout wins.
        a.push("--shutdown-timeout".to_string());
        a.push(VLLM_SHUTDOWN_TIMEOUT_SECONDS.to_string());
        a.extend(svc.spec.extra_args.iter().cloned());
        (Some(vec!["vllm".to_string(), "serve".to_string()]), Some(a))
    } else {
        (None, None)
    };

    // vLLM uses /dev/shm for intra-process tensor transfer; the container
    // runtime's default 64MiB is too small and causes hard-to-diagnose
    // crashes under load. Back it with a memory-medium emptyDir on real
    // serving pods. The placeholder needs none.
    let (volumes, volume_mounts) = if serving {
        let mut vols = vec![Volume {
            name: "dshm".to_string(),
            empty_dir: Some(EmptyDirVolumeSource {
                medium: Some("Memory".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }];
        let mut mounts = vec![VolumeMount {
            name: "dshm".to_string(),
            mount_path: "/dev/shm".to_string(),
            ..Default::default()
        }];
        // ADR-0036: a writable home for a non-root pod, mounted before the
        // model cache that sits under it.
        if svc.spec.run_as_user.is_some() {
            vols.push(Volume {
                name: "home".to_string(),
                empty_dir: Some(EmptyDirVolumeSource::default()),
                ..Default::default()
            });
            mounts.push(home_mount());
        }
        // Optional host-backed HuggingFace cache (spec.modelCacheHostPath):
        // mounting a node-local, pre-downloaded cache turns a cold start
        // from "re-download the weights from the HF CDN" into "load from
        // local disk". DirectoryOrCreate keeps first use on a fresh node
        // from failing outright (it just downloads into the mount).
        if let Some(path) = &svc.spec.model_cache_host_path {
            vols.push(Volume {
                name: "model-cache".to_string(),
                host_path: Some(HostPathVolumeSource {
                    path: path.clone(),
                    type_: Some("DirectoryOrCreate".to_string()),
                }),
                ..Default::default()
            });
            // ADR-0036: under the non-root home when runAsUser is set.
            let home = if svc.spec.run_as_user.is_some() {
                NON_ROOT_HOME
            } else {
                "/root"
            };
            mounts.push(VolumeMount {
                name: "model-cache".to_string(),
                mount_path: format!("{home}/.cache/huggingface"),
                ..Default::default()
            });
        }
        // ADR-0033: the verified copy of a signed model, on the node's
        // disk, read only for vLLM.
        if let Some(sig) = signature {
            vols.push(Volume {
                name: "model".to_string(),
                empty_dir: Some(EmptyDirVolumeSource {
                    size_limit: sig.size_limit.clone().map(Quantity),
                    ..Default::default()
                }),
                ..Default::default()
            });
            mounts.push(VolumeMount {
                name: "model".to_string(),
                mount_path: MODEL_DIR.to_string(),
                read_only: Some(true),
                ..Default::default()
            });
        }
        (Some(vols), Some(mounts))
    } else {
        (None, None)
    };

    // Readiness probe, built only when health_path is non-empty. This is
    // what makes "Ready" mean "warm": when set, Kubernetes marks the pod
    // ready only once the server answers on this endpoint, so the
    // Warming->Ready transition tracks the real cold start. Inert
    // placeholder images set health_path to "" to disable the probe.
    let readiness_probe = if svc.spec.health_path.is_empty() {
        None
    } else {
        Some(Probe {
            http_get: Some(HTTPGetAction {
                path: Some(svc.spec.health_path.clone()),
                port: IntOrString::Int(8000),
                ..Default::default()
            }),
            initial_delay_seconds: Some(5),
            period_seconds: Some(5),
            failure_threshold: Some(60),
            ..Default::default()
        })
    };
    // Startup probe, on serving pods with a health path: one real
    // completion (sentence prompt, 16 tokens) before the pod can become
    // Ready. /health answers as soon as the server is up, and the first
    // completion pays one-time costs: on the vLLM CPU image v0.11.2 15.9 s
    // against 2.1 s after it (CI job "first request after Ready on vLLM
    // CPU"; EKS game day #1, 17 to 19 s for the first client). Up to
    // v0.16.0 the probe sent 1 token, prefill only: enough on v0.11.2, not
    // on v0.34.0, where decode pays its own first-use cost. Study run
    // 44953491417, eager mode: after a 1-token warmup the first 32-token
    // request took 5.1 s on an Intel Xeon 6975P (AMX; steady 2.6 s) and
    // 61.4 s on an AMD EPYC 7763 (steady 4.7 s). Kubernetes
    // runs readiness only after the startup probe has passed once, so
    // Ready now means warm. The model id comes from /v1/models (it honours
    // --served-model-name) and the API key from the pod's own variable.
    // ADR-0031: `warmupRequests` replaces that one request with requests of
    // the service's own traffic shape (long prompt, streaming, chat API).
    // Budget: 720 x 5 s = 1 h, the termination grace period; a server that
    // cannot answer one completion in an hour is restarted.
    let startup_probe = if serving && !svc.spec.health_path.is_empty() {
        Some(Probe {
            exec: Some(ExecAction {
                command: Some(warmup_command(&svc.spec.warmup_requests)),
            }),
            initial_delay_seconds: Some(5),
            period_seconds: Some(5),
            timeout_seconds: Some(120),
            failure_threshold: Some(720),
            ..Default::default()
        })
    } else {
        None
    };
    // vLLM's base image (CUDA 12.8+) sets LD_LIBRARY_PATH to /usr/local/cuda
    // paths, but GKE/EKS/AKS mount the GPU driver at /usr/local/nvidia/lib64;
    // without this the loader cannot find libcuda.so.1 and vLLM falls back to
    // "UnspecifiedPlatform" and fails to infer the device. Point the loader at
    // the managed-cluster driver mount. Only meaningful on real GPU pods: a
    // CPU image keeps its own LD_LIBRARY_PATH (its oneDNN/torch libraries).
    let env = if serving {
        let mut e = non_root_env(&svc.spec);
        if gpu {
            e.push(EnvVar {
                name: "LD_LIBRARY_PATH".to_string(),
                value: Some("/usr/local/nvidia/lib64".to_string()),
                ..Default::default()
            });
        }
        // threat model S1: the API key comes from a Secret, never from args.
        if let Some(r) = &svc.spec.api_key_secret_ref {
            e.push(EnvVar {
                name: "VLLM_API_KEY".to_string(),
                value_from: Some(EnvVarSource {
                    secret_key_ref: Some(SecretKeySelector {
                        name: r.name.clone(),
                        key: r.key.clone(),
                        optional: Some(false),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            });
        }
        // Engine settings without a CLI flag (VLLM_CPU_KVCACHE_SPACE). The
        // operator's own variables above are never overridden.
        for v in &svc.spec.env {
            if user_env_allowed(&svc.spec, &v.name) {
                e.push(EnvVar {
                    name: v.name.clone(),
                    value: Some(v.value.clone()),
                    ..Default::default()
                });
            }
        }
        Some(e)
    } else {
        None
    };
    // T5 (threat model): no privilege escalation, no Linux capabilities,
    // runtime-default seccomp. runAsNonRoot only with spec.runAsUser
    // (ADR-0036): the image is user-supplied and vllm/vllm-openai runs as
    // root.
    let security_context = SecurityContext {
        run_as_non_root: svc.spec.run_as_user.map(|_| true),
        allow_privilege_escalation: Some(false),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".to_string()]),
            ..Default::default()
        }),
        seccomp_profile: Some(SeccompProfile {
            type_: "RuntimeDefault".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    // ADR-0033: the server's CPU and memory, without its GPU.
    let init_containers = signature.map(|sig| {
        let mut r = resources.clone().unwrap_or_default();
        if let Some(l) = r.limits.as_mut() {
            l.remove("nvidia.com/gpu");
        }
        // ADR-0037: the device stays with the server; the init containers
        // only verify and copy weights.
        r.claims = None;
        if r.limits.as_ref().is_some_and(|l| l.is_empty()) {
            r.limits = None;
        }
        model_init_containers(svc, sig, &r, &security_context)
    });
    let container = Container {
        name: "inference".to_string(),
        image: Some(svc.spec.image.clone()),
        command,
        args,
        env,
        ports: Some(vec![ContainerPort {
            container_port: 8000,
            name: Some("http".to_string()),
            ..Default::default()
        }]),
        resources,
        readiness_probe,
        startup_probe,
        volume_mounts,
        security_context: Some(security_context),
        lifecycle: Some(Lifecycle {
            // ADR-0038: a replica on DRA devices drains until idle, at most
            // the ADR-0019 sleep; any other keeps the sleep, so an operator
            // upgrade does not roll it.
            pre_stop: Some(if device_claim(svc).is_some() {
                LifecycleHandler {
                    exec: Some(ExecAction {
                        command: Some(drain_command()),
                    }),
                    ..Default::default()
                }
            } else {
                LifecycleHandler {
                    sleep: Some(SleepAction {
                        seconds: PRE_STOP_SLEEP_SECONDS,
                    }),
                    ..Default::default()
                }
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    // RuntimeClass is cluster-dependent and comes from the spec (default
    // None). Managed clusters (GKE/EKS/AKS) expose GPUs via the device
    // plugin with the default runtime and define no "nvidia" RuntimeClass;
    // setting a non-existent one makes the API server reject the pod. K3s
    // GPU nodes set it to "nvidia".
    // Pin to an exact node when the spec names one (ADR-0004). The fleet
    // controller sets node_name to land a placement on its chosen node via
    // the well-known kubernetes.io/hostname label, keeping the default
    // scheduler in the loop (resource fit, admission, taint/toleration)
    // rather than bypassing it with spec.nodeName. Unset => no constraint.
    let node_selector = svc.spec.node_name.as_ref().map(|n| {
        let mut m = BTreeMap::new();
        m.insert("kubernetes.io/hostname".to_string(), n.clone());
        m
    });

    // Replicas spread across zones (spec.zoneSpread), counted by the
    // Deployment's selector labels. No constraint when node_name pins the
    // replica: the fleet controller already chose the node.
    let when_unsatisfiable = match (svc.spec.node_name.is_some(), svc.spec.zone_spread) {
        (true, _) | (_, ZoneSpread::Disabled) => None,
        (false, ZoneSpread::Preferred) => Some("ScheduleAnyway"),
        (false, ZoneSpread::Required) => Some("DoNotSchedule"),
    };
    let topology_spread_constraints = when_unsatisfiable.map(|w| {
        vec![TopologySpreadConstraint {
            max_skew: 1,
            topology_key: "topology.kubernetes.io/zone".to_string(),
            when_unsatisfiable: w.to_string(),
            label_selector: Some(LabelSelector {
                match_labels: Some(labels.clone()),
                ..Default::default()
            }),
            ..Default::default()
        }]
    });

    // ADR-0036: the pod as a whole runs as spec.runAsUser, never root, its
    // volumes group-owned by it; runtime-default seccomp at pod level too.
    let pod_security_context = svc.spec.run_as_user.map(|uid| PodSecurityContext {
        run_as_non_root: Some(true),
        run_as_user: Some(uid),
        run_as_group: Some(uid),
        fs_group: Some(uid),
        seccomp_profile: Some(SeccompProfile {
            type_: "RuntimeDefault".to_string(),
            ..Default::default()
        }),
        ..Default::default()
    });

    let template = PodTemplateSpec {
        metadata: Some(ObjectMeta {
            labels: Some(pod_labels),
            ..Default::default()
        }),
        spec: Some(PodSpec {
            containers: vec![container],
            init_containers,
            runtime_class_name: svc.spec.runtime_class_name.clone(),
            // ADR-0030: None keeps the namespace's default account.
            service_account_name: svc.spec.service_account_name.clone(),
            node_selector,
            topology_spread_constraints,
            volumes,
            security_context: pod_security_context,
            resource_claims: device_claim(svc).map(|t| {
                vec![PodResourceClaim {
                    name: DEVICE_CLAIM.to_string(),
                    resource_claim_template_name: Some(t),
                    ..Default::default()
                }]
            }),
            termination_grace_period_seconds: Some(if serving {
                TERMINATION_GRACE_SECONDS
            } else {
                CPU_TERMINATION_GRACE_SECONDS
            }),
            ..Default::default()
        }),
    };

    // Make-before-break, declared rather than inherited: maxSurge=1 /
    // maxUnavailable=0 is what the k8s defaults (25%/25%) already round to at
    // replicas=1, but the anti-cascade drain of ADR-0005 dec.5 relies on it,
    // so it must not drift silently with defaults. On a cross-node move
    // (nodeSelector change, ADR-0004) the replacement pod must be Ready on
    // the target node before the displaced pod is terminated. Trade-off,
    // stated: an in-place update on a full single-GPU node holds (surge pod
    // unschedulable) until capacity frees — correct for fleet moves, which
    // always change node.
    let strategy = DeploymentStrategy {
        type_: Some("RollingUpdate".to_string()),
        rolling_update: Some(RollingUpdateDeployment {
            max_surge: Some(IntOrString::Int(1)),
            max_unavailable: Some(IntOrString::Int(0)),
        }),
    };

    let spec = DeploymentSpec {
        replicas: Some(svc.spec.replicas),
        selector: LabelSelector {
            match_labels: Some(labels.clone()),
            ..Default::default()
        },
        strategy: Some(strategy),
        template,
        // ADR-0035: unset keeps the Deployment default (600 s).
        progress_deadline_seconds: svc.spec.progress_deadline_seconds,
        ..Default::default()
    };

    Ok(Deployment {
        metadata: ObjectMeta {
            name: Some(name),
            namespace: Some(ns),
            labels: Some(labels),
            owner_references: Some(vec![svc.controller_owner_ref(&()).unwrap()]),
            ..Default::default()
        },
        spec: Some(spec),
        ..Default::default()
    })
}

/// Stable routing surface for a VllmService: an owned ClusterIP Service
/// selecting the Deployment's pods on port 8000. This is what makes the
/// make-before-break drain of ADR-0005 dec.5 real: on a reschedule the
/// replacement pod joins these endpoints when it turns Ready and the
/// terminating pod leaves them immediately, so new requests never route to
/// a draining pod. Also created for placeholder pods — harmless, since a
/// never-ready pod contributes no endpoints.
fn build_service(svc: &VllmService) -> Result<Service, Error> {
    let name = svc.name_any();
    let ns = svc.namespace().ok_or(Error::MissingNamespace)?;
    let mut selector = BTreeMap::new();
    selector.insert("app".to_string(), name.clone());
    let mut labels = selector.clone();
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGER.to_string(),
    );
    Ok(Service {
        metadata: ObjectMeta {
            name: Some(name),
            namespace: Some(ns),
            labels: Some(labels),
            owner_references: Some(vec![svc.controller_owner_ref(&()).unwrap()]),
            ..Default::default()
        },
        spec: Some(ServiceSpec {
            selector: Some(selector),
            ports: Some(vec![ServicePort {
                name: Some("http".to_string()),
                port: 8000,
                target_port: Some(IntOrString::Int(8000)),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    })
}

/// Default-deny ingress for a VllmService's pods: only TCP 8000, only from
/// labelled clients in the same namespace or from the metrics namespace.
/// Closes threat-model row I2 (lateral access) for every model the
/// operator creates, without breaking the vLLM metrics scrape.
#[cfg(test)]
fn build_network_policy(svc: &VllmService, metrics_ns: &str) -> Result<NetworkPolicy, Error> {
    build_network_policy_with(svc, metrics_ns, &[])
}

/// Like build_network_policy, plus namespaces whose pods may also reach
/// port 8000 (a gateway, or the KEDA HTTP interceptor). Empty means none.
fn build_network_policy_with(
    svc: &VllmService,
    metrics_ns: &str,
    extra_ns: &[String],
) -> Result<NetworkPolicy, Error> {
    let name = svc.name_any();
    let ns = svc.namespace().ok_or(Error::MissingNamespace)?;
    let mut selector = BTreeMap::new();
    selector.insert("app".to_string(), name.clone());
    let mut labels = selector.clone();
    labels.insert(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGER.to_string(),
    );
    let clients = NetworkPolicyPeer {
        pod_selector: Some(LabelSelector {
            match_labels: Some(BTreeMap::from([(CLIENT_LABEL.to_string(), name.clone())])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let metrics = NetworkPolicyPeer {
        namespace_selector: Some(LabelSelector {
            match_labels: Some(BTreeMap::from([(
                "kubernetes.io/metadata.name".to_string(),
                metrics_ns.to_string(),
            )])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut from = vec![clients, metrics];
    if !extra_ns.is_empty() {
        from.push(NetworkPolicyPeer {
            namespace_selector: Some(LabelSelector {
                match_expressions: Some(vec![LabelSelectorRequirement {
                    key: "kubernetes.io/metadata.name".to_string(),
                    operator: "In".to_string(),
                    values: Some(extra_ns.to_vec()),
                }]),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    Ok(NetworkPolicy {
        metadata: ObjectMeta {
            name: Some(name),
            namespace: Some(ns),
            labels: Some(labels),
            owner_references: Some(vec![svc.controller_owner_ref(&()).unwrap()]),
            ..Default::default()
        },
        spec: Some(NetworkPolicySpec {
            pod_selector: Some(LabelSelector {
                match_labels: Some(selector),
                ..Default::default()
            }),
            policy_types: Some(vec!["Ingress".to_string()]),
            ingress: Some(vec![NetworkPolicyIngressRule {
                from: Some(from),
                ports: Some(vec![NetworkPolicyPort {
                    protocol: Some("TCP".to_string()),
                    port: Some(IntOrString::Int(8000)),
                    ..Default::default()
                }]),
            }]),
            ..Default::default()
        }),
    })
}

async fn reconcile(svc: Arc<VllmService>, ctx: Arc<Context>) -> Result<Action, Error> {
    // An API call the server never answers would hold this reconcile for
    // the client's read timeout; bound it, so that it fails and is
    // requeued by error_policy (ADR-0016).
    bounded(reconcile_inner(svc, ctx), RECONCILE_TIMEOUT)
        .await
        .unwrap_or(Err(Error::Timeout(RECONCILE_TIMEOUT)))
}

async fn reconcile_inner(svc: Arc<VllmService>, ctx: Arc<Context>) -> Result<Action, Error> {
    let name = svc.name_any();
    let _measurer = ctx.metrics.count_and_measure();
    let ns = svc.namespace().ok_or(Error::MissingNamespace)?;
    info!(
        "reconciling VllmService '{}' in '{}': model={} replicas={} strategy={:?}",
        name, ns, svc.spec.model, svc.spec.replicas, svc.spec.warmup_strategy
    );

    let pp = PatchParams::apply(MANAGER).force();

    // 0. ADR-0037: the DRA claim template first, so the Deployment's pods
    //    never reference a template that does not exist yet.
    if let Some(template) = build_claim_template(&svc)? {
        let templates: Api<ResourceClaimTemplate> = Api::namespaced(ctx.client.clone(), &ns);
        let tname = template.name_any();
        templates
            .patch(&tname, &pp, &Patch::Apply(&template))
            .await?;
    }

    // 1. Apply the owned Deployment (idempotent server-side apply).
    let deployments: Api<Deployment> = Api::namespaced(ctx.client.clone(), &ns);
    let desired = build_deployment(&svc)?;
    let applied = deployments
        .patch(&name, &pp, &Patch::Apply(&desired))
        .await?;

    // 1b. Apply the owned Service (stable routing surface; see
    //     build_service). Same SSA manager and force semantics as the
    //     Deployment.
    let k8s_services: Api<Service> = Api::namespaced(ctx.client.clone(), &ns);
    let desired_service = build_service(&svc)?;
    k8s_services
        .patch(&name, &pp, &Patch::Apply(&desired_service))
        .await?;

    // 1c. Apply the owned NetworkPolicy (default-deny ingress except
    //     labelled clients and the metrics namespace on 8000).
    let metrics_ns = std::env::var("METRICS_NAMESPACE")
        .unwrap_or_else(|_| DEFAULT_METRICS_NAMESPACE.to_string());
    // NETWORK_POLICY_ENABLED=false skips it (test harnesses that reach the
    // pods through a NodePort); anything else, or unset, applies it.
    let policy_enabled = std::env::var("NETWORK_POLICY_ENABLED").map_or(true, |v| v != "false");
    let policies: Api<NetworkPolicy> = Api::namespaced(ctx.client.clone(), &ns);
    let extra_ns: Vec<String> = std::env::var("EXTRA_INGRESS_NAMESPACES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let desired_policy = build_network_policy_with(&svc, &metrics_ns, &extra_ns)?;
    if policy_enabled {
        policies
            .patch(&name, &pp, &Patch::Apply(&desired_policy))
            .await?;
    }

    // 2. Derive the lifecycle phase from the Deployment's rollout: ready
    //    replicas, and whether they run the current spec (ADR-0034).
    let desired_replicas = svc.spec.replicas;
    let st = applied.status.clone().unwrap_or_default();
    // ADR-0036: why the ReplicaSet could not create pods (admission, such
    // as Pod Security, or quota), so that it reads on the service itself.
    let replica_failure = st.conditions.iter().flatten().find_map(|c| {
        (c.type_ == "ReplicaFailure" && c.status == "True")
            .then(|| c.message.clone())
            .flatten()
    });
    let rollout = Rollout {
        generation: applied.metadata.generation.unwrap_or(0),
        observed_generation: st.observed_generation.unwrap_or(0),
        replicas: st.replicas.unwrap_or(0),
        updated: st.updated_replicas.unwrap_or(0),
        available: st.available_replicas.unwrap_or(0),
        ready: st.ready_replicas.unwrap_or(0),
        deadline_exceeded: st.conditions.unwrap_or_default().iter().any(|c| {
            c.type_ == "Progressing"
                && c.status == "False"
                && c.reason.as_deref() == Some("ProgressDeadlineExceeded")
        }),
    };
    let ready_replicas = rollout.ready;
    let (phase, message) = status_for(desired_replicas, &rollout);
    let message = with_replica_failure(message, replica_failure.as_deref());
    // ADR-0037: while replicas are missing, the scheduler's reason for a pod
    // it cannot place (a DRA claim with no usable device, no node fit).
    let unschedulable = if rollout.ready < desired_replicas {
        let pods: Api<Pod> = Api::namespaced(ctx.client.clone(), &ns);
        let lp = ListParams::default().labels(&format!("app={name}"));
        pods.list(&lp)
            .await?
            .items
            .iter()
            .find_map(unschedulable_reason)
    } else {
        None
    };
    let message = with_unschedulable(message, unschedulable.as_deref());
    // ADR-0035: standard conditions next to the phase; a condition keeps its
    // lastTransitionTime while its status does not change.
    let previous = svc
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    let now = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let conditions = conditions_for(
        phase,
        &message,
        &rollout,
        svc.metadata.generation,
        &previous,
        &now,
    );

    // 3. Write status on the /status subresource (does not retrigger the
    //    spec watcher, so no reconcile loop).
    let services: Api<VllmService> = Api::namespaced(ctx.client.clone(), &ns);
    let status_patch = json!({
        "status": VllmServiceStatus {
            phase: phase.to_string(),
            message,
            observed_generation: svc.metadata.generation,
            ready_replicas: Some(rollout.ready),
            updated_replicas: Some(rollout.updated),
            conditions,
        }
    });
    services
        .patch_status(&name, &PatchParams::default(), &Patch::Merge(&status_patch))
        .await?;
    info!(
        "status of '{}' -> {} ({}/{} ready)",
        name, phase, ready_replicas, desired_replicas
    );

    // Requeue sooner while warming so the phase converges to Ready quickly;
    // slow steady-state requeue once ready.
    let requeue = if phase == "Ready" { 300 } else { 5 };
    Ok(Action::requeue(Duration::from_secs(requeue)))
}

fn error_policy(svc: Arc<VllmService>, err: &Error, ctx: Arc<Context>) -> Action {
    warn!("reconcile failed: {}", err);
    ctx.metrics.set_failure(&svc.name_any(), err.metric_label());
    Action::requeue(Duration::from_secs(15))
}

mod http {
    use crate::Metrics;
    use axum::{
        extract::State, http::header::CONTENT_TYPE, response::IntoResponse, routing::get, Router,
    };
    use tokio::net::TcpListener;
    use tracing::info;

    /// OpenMetrics scrape endpoint.
    async fn metrics_handler(State(metrics): State<Metrics>) -> impl IntoResponse {
        let body = metrics.encode();
        (
            [(
                CONTENT_TYPE,
                "application/openmetrics-text; version=1.0.0; charset=utf-8",
            )],
            body,
        )
    }

    /// Liveness/readiness probe target.
    async fn health_handler() -> &'static str {
        "ok"
    }

    /// Serve `/metrics` and `/healthz` on 0.0.0.0:8080 until shutdown.
    pub async fn serve(metrics: Metrics) -> anyhow::Result<()> {
        let app = Router::new()
            .route("/metrics", get(metrics_handler))
            .route("/healthz", get(health_handler))
            .with_state(metrics);
        let listener = TcpListener::bind("0.0.0.0:8080").await?;
        info!("metrics server listening on 0.0.0.0:8080");
        axum::serve(listener, app).await?;
        Ok(())
    }
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Two rustls crypto providers reach the tree (kube pulls ring,
    // reqwest's feature graph pulls aws-lc-rs): auto-detection refuses to
    // pick one at runtime, so install explicitly before any TLS init.
    // aws-lc-rs: rustls 0.23.46 deprecates the ring provider because it
    // has no post-quantum key exchange; aws-lc-rs offers X25519MLKEM768.
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("install rustls aws-lc-rs provider before any TLS use");
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,kube=warn".into()),
        )
        .init();

    let client = Client::try_default().await?;
    let services: Api<VllmService> = Api::all(client.clone());
    let deployments: Api<Deployment> = Api::all(client.clone());
    let controller = Controller::new(services, watcher::Config::default())
        .owns(deployments, watcher::Config::default());
    // ADR-0023: the per-VllmService series are read from this cache.
    let metrics = Metrics::with_services(controller.store());
    let fleet_metrics = metrics.clone();
    let fleet_client = client.clone();
    let context = Arc::new(Context {
        client: client.clone(),
        metrics: metrics.clone(),
    });

    tokio::spawn(async move {
        if let Err(e) = http::serve(metrics).await {
            tracing::error!("metrics server exited: {}", e);
        }
    });
    info!("starting vllm-coldstart-operator controller");

    let vllm_fut = controller
        .run(reconcile, error_policy, context)
        .for_each(|res| async move {
            match res {
                Ok((obj, _action)) => info!("reconciled {}", obj.name),
                Err(e) => warn!("reconcile loop error: {:?}", e),
            }
        });

    // Both controllers share the runtime and the metrics registry. join!
    // keeps both alive for the process lifetime; neither stream terminates
    // under normal operation, so this never returns. (select! would tear the
    // other controller down the instant one stream ended — wrong here.)
    let fleet_fut = fleet_controller::run(fleet_client, fleet_metrics);
    // ADR-0028: pods off the Service when their node shuts down.
    let drain_fut = node_drain::run(client.clone(), MANAGER);
    // ADR-0038: no drain for a pod evicted from a faulty device.
    let fault_fut = device_fault::run(client.clone(), MANAGER);
    tokio::join!(vllm_fut, fleet_fut, drain_fut, fault_fut);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kube::CustomResourceExt;

    fn gpu_svc(key: bool) -> VllmService {
        let mut spec = json!({"model": "facebook/opt-125m", "gpu": 1});
        if key {
            spec["apiKeySecretRef"] = json!({"name": "k", "key": "api-key"});
        }
        serde_json::from_value(json!({"metadata": {"name": "svc-a", "namespace": "default", "uid": "00000000-0000-0000-0000-000000000001"}, "spec": spec})).unwrap()
    }

    fn container(svc: &VllmService) -> k8s_openapi::api::core::v1::Container {
        build_deployment(svc)
            .unwrap()
            .spec
            .unwrap()
            .template
            .spec
            .unwrap()
            .containers[0]
            .clone()
    }

    fn svc_with(spec: serde_json::Value) -> VllmService {
        serde_json::from_value(json!({"metadata": {"name": "r", "namespace": "default", "uid": "00000000-0000-0000-0000-000000000003"}, "spec": spec})).unwrap()
    }

    fn qty(m: &Option<BTreeMap<String, Quantity>>, k: &str) -> Option<String> {
        m.as_ref().and_then(|m| m.get(k)).map(|q| q.0.clone())
    }

    fn spread(svc: &VllmService) -> Option<Vec<TopologySpreadConstraint>> {
        build_deployment(svc)
            .unwrap()
            .spec
            .unwrap()
            .template
            .spec
            .unwrap()
            .topology_spread_constraints
    }

    #[test]
    fn ready_waits_for_one_real_completion_on_serving_pods() {
        let container = |spec| {
            build_deployment(&svc_with(spec))
                .unwrap()
                .spec
                .unwrap()
                .template
                .spec
                .unwrap()
                .containers
                .remove(0)
        };
        // Serving CPU pod (the game day's model): exec startup probe that
        // sends a completion; readiness on /health stays.
        let c = container(json!({"model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi"}));
        let p = c.startup_probe.expect("startup probe on a serving pod");
        let cmd = p.exec.unwrap().command.unwrap();
        assert_eq!(cmd[..2], ["python3".to_string(), "-c".to_string()]);
        assert!(cmd[2].contains("/v1/completions"));
        // More than one token: the warmup must run decode, not only prefill.
        assert!(cmd[2].contains("\"max_tokens\": 16"));
        assert!(cmd[2].contains("VLLM_API_KEY"));
        assert_eq!(
            p.period_seconds.unwrap() * p.failure_threshold.unwrap(),
            3600
        );
        assert!(c.readiness_probe.unwrap().http_get.is_some());
        // GPU pod: same.
        assert!(container(json!({"model": "m", "gpu": 1}))
            .startup_probe
            .is_some());
        // Placeholder (no python, no server) and healthPath "": none.
        assert!(container(json!({"model": "m", "gpu": 0}))
            .startup_probe
            .is_none());
        assert!(container(json!({"model": "m", "gpu": 1, "healthPath": ""}))
            .startup_probe
            .is_none());
    }

    #[test]
    fn the_default_warmup_is_unchanged() {
        // ADR-0031: without warmupRequests the probe is v0.20.0's, byte for
        // byte, so an upgrade rolls no pod. The literal is v0.20.0's script.
        const V0_20_0: &str = r#"import json, os, urllib.request as u
h = {"Content-Type": "application/json"}
k = os.environ.get("VLLM_API_KEY")
if k:
    h["Authorization"] = "Bearer " + k
b = "http://127.0.0.1:8000"
m = json.load(u.urlopen(u.Request(b + "/v1/models", headers=h), timeout=10))["data"][0]["id"]
d = json.dumps({"model": m, "prompt": "Write one sentence about the sea.", "max_tokens": 16}).encode()
u.urlopen(u.Request(b + "/v1/completions", data=d, headers=h), timeout=110).read()
"#;
        let p = build_deployment(&svc_with(
            json!({"model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi"}),
        ))
        .unwrap()
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .containers
        .remove(0)
        .startup_probe
        .unwrap();
        assert_eq!(
            p.exec.unwrap().command.unwrap(),
            ["python3", "-c", V0_20_0].map(String::from)
        );
        assert_eq!(p.timeout_seconds, Some(120));
        // An explicit empty list is the default too.
        assert_eq!(
            warmup_command(&[]),
            ["python3", "-c", V0_20_0].map(String::from)
        );
    }

    #[test]
    fn warmup_requests_give_the_probe_the_traffic_shape() {
        // ADR-0031: the listed requests replace the built-in one, in order,
        // passed to the script as JSON; the prompt is built in the pod.
        let cmd = build_deployment(&svc_with(json!({
            "model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "warmupRequests": [
                {"promptTokens": 1024, "maxTokens": 128, "stream": true},
                {"api": "ChatCompletions", "promptTokens": 200, "maxTokens": 32}
            ]
        })))
        .unwrap()
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .containers
        .remove(0)
        .startup_probe
        .unwrap()
        .exec
        .unwrap()
        .command
        .unwrap();
        assert_eq!(cmd.len(), 4);
        assert_eq!(cmd[2], WARMUP_SHAPED_SCRIPT);
        for needle in [
            "/v1/completions",
            "/v1/chat/completions",
            "min_tokens",
            "ignore_eos",
            "VLLM_API_KEY",
            "time.monotonic() + 110",
        ] {
            assert!(cmd[2].contains(needle), "script lacks {needle}");
        }
        // The warmup samples as clients do: no greedy or other sampling
        // override (ADR-0032 amendment 3).
        for needle in ["temperature", "top_p", "top_k", "seed"] {
            assert!(!cmd[2].contains(needle), "script sets {needle}");
        }
        let args: serde_json::Value = serde_json::from_str(&cmd[3]).unwrap();
        assert_eq!(
            args,
            json!([
                {"api": "Completions", "promptTokens": 1024, "maxTokens": 128, "stream": true},
                {"api": "ChatCompletions", "promptTokens": 200, "maxTokens": 32, "stream": false}
            ])
        );
        // A placeholder has no probe, so the field is ignored there.
        assert!(build_deployment(&svc_with(json!({
            "model": "m", "gpu": 0,
            "warmupRequests": [{"promptTokens": 8, "maxTokens": 8}]
        })))
        .unwrap()
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .containers[0]
            .startup_probe
            .is_none());
    }

    #[test]
    fn the_crd_bounds_the_warmup_requests() {
        // ADR-0031: at most 4 requests, lengths bounded, the API an enum,
        // so the API server refuses a probe that could never pass.
        let crd = serde_json::to_value(VllmService::crd()).unwrap();
        let f = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
            ["properties"]["warmupRequests"];
        assert_eq!(f["type"], json!("array"));
        assert_eq!(f["maxItems"], json!(4));
        let item = &f["items"];
        assert_eq!(item["required"], json!(["maxTokens", "promptTokens"]));
        let p = &item["properties"];
        let range = |f: &str| {
            let n = |k: &str| p[f][k].as_f64().unwrap_or_else(|| panic!("{f} {k}"));
            (n("minimum"), n("maximum"))
        };
        assert_eq!(range("promptTokens"), (1.0, 131072.0));
        assert_eq!(range("maxTokens"), (1.0, 8192.0));
        assert_eq!(p["api"]["enum"], json!(["Completions", "ChatCompletions"]));
        assert_eq!(p["stream"]["type"], json!("boolean"));
    }

    #[test]
    fn replicas_spread_across_zones_as_the_spec_asks() {
        // Default: preferred, so a cluster without zone labels (kind) still schedules.
        let c = spread(&svc_with(json!({"model": "m", "gpu": 0, "replicas": 2})))
            .expect("default spread");
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].topology_key, "topology.kubernetes.io/zone");
        assert_eq!(c[0].max_skew, 1);
        assert_eq!(c[0].when_unsatisfiable, "ScheduleAnyway");
        // Counted by the Deployment's own selector, not by every pod in the namespace.
        let d = build_deployment(&svc_with(json!({"model": "m", "gpu": 0}))).unwrap();
        assert_eq!(
            c[0].label_selector.as_ref().unwrap().match_labels,
            d.spec.unwrap().selector.match_labels
        );

        let c = spread(&svc_with(
            json!({"model": "m", "gpu": 0, "zoneSpread": "Required"}),
        ))
        .unwrap();
        assert_eq!(c[0].when_unsatisfiable, "DoNotSchedule");

        assert!(spread(&svc_with(
            json!({"model": "m", "gpu": 0, "zoneSpread": "Disabled"})
        ))
        .is_none());
        // Pinned to a node by the fleet controller: no zone constraint.
        assert!(spread(&svc_with(
            json!({"model": "m", "gpu": 0, "zoneSpread": "Required", "nodeName": "n1"})
        ))
        .is_none());
    }

    #[test]
    fn resources_follow_spec_and_placeholder_is_tiny() {
        // Serving with cpu+memory: CPU request only, memory request = limit.
        let r = container(&svc_with(
            json!({"model": "m", "gpu": 1, "cpu": "4", "memory": "24Gi"}),
        ))
        .resources
        .unwrap();
        assert_eq!(qty(&r.requests, "cpu").as_deref(), Some("4"));
        assert_eq!(qty(&r.limits, "cpu"), None);
        assert_eq!(qty(&r.requests, "memory").as_deref(), Some("24Gi"));
        assert_eq!(qty(&r.limits, "memory").as_deref(), Some("24Gi"));
        assert_eq!(qty(&r.limits, "nvidia.com/gpu").as_deref(), Some("1"));

        // Serving without cpu/memory: GPU limit only, LimitRange fills the rest.
        let r = container(&gpu_svc(false)).resources.unwrap();
        assert!(r.requests.is_none());
        assert_eq!(r.limits.as_ref().map(|l| l.len()), Some(1));

        // Placeholder: tiny fixed request, no limits.
        let r = container(&svc_with(json!({"model": "m", "gpu": 0})))
            .resources
            .unwrap();
        assert_eq!(qty(&r.requests, "cpu").as_deref(), Some("10m"));
        assert_eq!(qty(&r.requests, "memory").as_deref(), Some("16Mi"));
        assert!(r.limits.is_none());
    }

    #[test]
    fn a_sized_cpu_only_service_serves_without_gpu_settings() {
        // gpu=0 with cpu and memory: a real CPU vLLM server, not the placeholder.
        let c = container(&svc_with(json!({
            "model": "Qwen/Qwen2.5-0.5B-Instruct", "gpu": 0, "cpu": "1",
            "memory": "6Gi", "warmupStrategy": "Eager",
            "extraArgs": ["--max-model-len", "2048"]
        })));
        assert_eq!(
            c.command,
            Some(vec!["vllm".to_string(), "serve".to_string()])
        );
        let args = c.args.expect("args");
        assert_eq!(args[0], "Qwen/Qwen2.5-0.5B-Instruct");
        assert!(args.contains(&"--enforce-eager".to_string()));
        assert_eq!(&args[args.len() - 2..], ["--max-model-len", "2048"]);
        let r = c.resources.expect("resources");
        assert_eq!(qty(&r.requests, "cpu").as_deref(), Some("1"));
        assert_eq!(qty(&r.limits, "memory").as_deref(), Some("6Gi"));
        assert_eq!(qty(&r.limits, "nvidia.com/gpu"), None);
        // No GPU driver path: the CPU image keeps its own LD_LIBRARY_PATH.
        let env = c.env.unwrap_or_default();
        assert!(env.iter().all(|e| e.name != "LD_LIBRARY_PATH"));
        // vLLM still gets a real /dev/shm.
        let mounts = c.volume_mounts.expect("mounts");
        assert!(mounts.iter().any(|m| m.mount_path == "/dev/shm"));
    }

    #[test]
    fn spec_env_reaches_a_serving_replica_but_not_reserved_names() {
        let c = container(&svc_with(json!({
            "model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "env": [
                {"name": "VLLM_CPU_KVCACHE_SPACE", "value": "1"},
                {"name": "LD_LIBRARY_PATH", "value": "/evil"},
                {"name": "VLLM_API_KEY", "value": "plain"}
            ]
        })));
        let env = c.env.expect("env");
        let kv = env.iter().find(|e| e.name == "VLLM_CPU_KVCACHE_SPACE");
        assert_eq!(kv.and_then(|e| e.value.as_deref()), Some("1"));
        assert!(env.iter().all(|e| e.name != "LD_LIBRARY_PATH"));
        assert!(env.iter().all(|e| e.name != "VLLM_API_KEY"));

        // On a GPU replica the operator's driver path wins.
        let mut svc = gpu_svc(false);
        svc.spec.env = vec![vllm_coldstart_operator::PlainEnvVar {
            name: "LD_LIBRARY_PATH".to_string(),
            value: "/evil".to_string(),
        }];
        let env = container(&svc).env.expect("env");
        let ld: Vec<_> = env.iter().filter(|e| e.name == "LD_LIBRARY_PATH").collect();
        assert_eq!(ld.len(), 1);
        assert_eq!(ld[0].value.as_deref(), Some("/usr/local/nvidia/lib64"));

        // The placeholder gets no env at all.
        let c = container(&svc_with(json!({
            "model": "m", "gpu": 0,
            "env": [{"name": "VLLM_CPU_KVCACHE_SPACE", "value": "1"}]
        })));
        assert!(c.env.is_none());
    }

    #[test]
    fn gpu_zero_without_full_sizing_stays_a_placeholder() {
        // Only one of cpu/memory, or neither: the inert pod of the CI jobs.
        for spec in [
            json!({"model": "m", "gpu": 0}),
            json!({"model": "m", "gpu": 0, "cpu": "1"}),
            json!({"model": "m", "gpu": 0, "memory": "1Gi"}),
        ] {
            let c = container(&svc_with(spec.clone()));
            assert!(c.command.is_none() && c.args.is_none(), "{spec}");
            assert!(c.env.is_none(), "{spec}");
            assert!(c.volume_mounts.is_none(), "{spec}");
        }
    }

    #[test]
    fn container_is_hardened() {
        for gpu in [true, false] {
            let svc = if gpu {
                gpu_svc(false)
            } else {
                serde_json::from_value(json!({"metadata": {"name": "p", "namespace": "default", "uid": "00000000-0000-0000-0000-000000000002"}, "spec": {"model": "m", "gpu": 0}})).unwrap()
            };
            let sc = container(&svc)
                .security_context
                .expect("securityContext missing");
            assert_eq!(sc.allow_privilege_escalation, Some(false));
            assert_eq!(sc.capabilities.unwrap().drop, Some(vec!["ALL".to_string()]));
            assert_eq!(sc.seccomp_profile.unwrap().type_, "RuntimeDefault");
            assert_eq!(sc.run_as_non_root, None);
        }
    }

    #[test]
    fn api_key_comes_from_secret_and_never_from_args() {
        let c = container(&gpu_svc(true));
        let env = c.env.clone().unwrap();
        let e = env
            .iter()
            .find(|e| e.name == "VLLM_API_KEY")
            .expect("VLLM_API_KEY missing");
        assert!(e.value.is_none());
        let r = e
            .value_from
            .as_ref()
            .unwrap()
            .secret_key_ref
            .as_ref()
            .unwrap();
        assert_eq!(r.name, "k");
        assert_eq!(r.key, "api-key");
        assert_eq!(r.optional, Some(false));
        assert!(c
            .args
            .unwrap_or_default()
            .iter()
            .all(|a| !a.contains("api-key")));
    }

    #[test]
    fn no_api_key_env_when_unset() {
        let c = container(&gpu_svc(false));
        assert!(c
            .env
            .unwrap_or_default()
            .iter()
            .all(|e| e.name != "VLLM_API_KEY"));
    }

    fn sample() -> VllmService {
        serde_json::from_value(json!({
            "metadata": {
                "name": "svc-a",
                "namespace": "default",
                "uid": "00000000-0000-0000-0000-000000000001"
            },
            "spec": {"model": "facebook/opt-125m", "gpu": 0}
        }))
        .expect("valid fixture")
    }

    fn fleet_child() -> VllmService {
        let mut svc = sample();
        svc.metadata.labels = Some(BTreeMap::from([(FLEET_LABEL.to_string(), "f".to_string())]));
        svc
    }

    #[test]
    fn a_fleet_child_labels_its_pods_and_keeps_the_selector() {
        // ADR-0014: the selector is immutable, so a child must keep exactly
        // the one a standalone service has; only its pods gain the fleet label.
        let alone = build_deployment(&sample())
            .expect("deployment")
            .spec
            .expect("spec");
        let child = build_deployment(&fleet_child())
            .expect("deployment")
            .spec
            .expect("spec");
        assert_eq!(child.selector, alone.selector);
        let pod = child
            .template
            .metadata
            .and_then(|m| m.labels)
            .expect("pod labels");
        assert_eq!(pod.get(FLEET_LABEL).map(String::as_str), Some("f"));
        for (k, v) in child.selector.match_labels.expect("match labels") {
            assert_eq!(pod.get(&k), Some(&v));
        }
    }

    #[test]
    fn every_pod_sleeps_before_sigterm_within_its_grace() {
        // ADR-0019: the window for streams in flight is the pre-stop sleep,
        // with or without a GPU, and the kubelet must not kill it early.
        for gpu in [0, 1] {
            let mut svc = sample();
            svc.spec.gpu = gpu;
            let pod = build_deployment(&svc)
                .expect("deployment")
                .spec
                .expect("spec")
                .template
                .spec
                .expect("pod spec");
            let sleep = pod.containers[0]
                .lifecycle
                .as_ref()
                .and_then(|l| l.pre_stop.as_ref())
                .and_then(|h| h.sleep.as_ref())
                .map(|s| s.seconds);
            assert_eq!(sleep, Some(PRE_STOP_SLEEP_SECONDS), "gpu {gpu}");
            let grace = pod.termination_grace_period_seconds.expect("grace");
            assert!(grace > PRE_STOP_SLEEP_SECONDS, "gpu {gpu}: grace {grace}");
        }
    }

    #[test]
    fn a_replica_on_dra_devices_drains_until_idle() {
        // ADR-0038: with deviceClassName the pre-stop hook is the drain
        // script, capped at the ADR-0019 sleep, which an image without
        // python falls back to; without it the sleep stays (no roll).
        for gpu in [0, 1] {
            let pod = build_deployment(&svc_with(json!({
                "model": "m", "gpu": gpu, "cpu": "1", "memory": "6Gi",
                "deviceClassName": "gpu.nvidia.com",
            })))
            .unwrap()
            .spec
            .unwrap()
            .template
            .spec
            .unwrap();
            let hook = pod.containers[0]
                .lifecycle
                .as_ref()
                .and_then(|l| l.pre_stop.clone())
                .expect("pre-stop");
            assert!(hook.sleep.is_none(), "gpu {gpu}");
            let cmd = hook.exec.and_then(|e| e.command).expect("exec");
            assert_eq!(cmd, drain_command(), "gpu {gpu}");
            assert!(cmd[2].ends_with(&format!("|| sleep {PRE_STOP_SLEEP_SECONDS}")));
            assert!(cmd[2].contains(&format!(" {DRAIN_MIN_SECONDS} {PRE_STOP_SLEEP_SECONDS} ")));
            assert!(pod.termination_grace_period_seconds.unwrap() > PRE_STOP_SLEEP_SECONDS);
        }
    }

    #[test]
    fn exclusive_cpu_policy_makes_a_guaranteed_pod() {
        // ADR-0029: the default stays request-only (Burstable, shared cores).
        let r = container(&svc_with(
            json!({"model": "m", "gpu": 0, "cpu": "2", "memory": "6Gi"}),
        ))
        .resources
        .unwrap();
        assert_eq!(qty(&r.requests, "cpu").as_deref(), Some("2"));
        assert_eq!(qty(&r.limits, "cpu"), None);

        // Exclusive: every resource has limit = request, what the kubelet
        // calls Guaranteed and what its static CPU manager pins.
        for gpu in [0, 1] {
            let r = container(&svc_with(json!({
                "model": "m", "gpu": gpu, "cpu": "2", "memory": "6Gi",
                "cpuPolicy": "Exclusive",
            })))
            .resources
            .unwrap();
            for res in ["cpu", "memory"] {
                assert_eq!(
                    qty(&r.requests, res),
                    qty(&r.limits, res),
                    "gpu {gpu}: {res} request = limit"
                );
            }
            assert_eq!(qty(&r.limits, "cpu").as_deref(), Some("2"), "gpu {gpu}");
        }

        // The placeholder ignores the policy: it serves nothing.
        let r = container(&svc_with(
            json!({"model": "m", "gpu": 0, "cpuPolicy": "Exclusive"}),
        ))
        .resources
        .unwrap();
        assert!(r.limits.is_none());
    }

    #[test]
    fn the_crd_rejects_exclusive_cpu_without_whole_cores() {
        // ADR-0029: the rule lives in the CRD, so the API server enforces it.
        let crd = serde_json::to_value(VllmService::crd()).unwrap();
        let spec = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
        let rules = spec["x-kubernetes-validations"]
            .as_array()
            .expect("validation rules on spec");
        let rule = rules[0]["rule"].as_str().unwrap();
        for needed in ["has(self.cpu)", "has(self.memory)", "isInteger()"] {
            assert!(rule.contains(needed), "{needed} in {rule}");
        }
        assert_eq!(spec["properties"]["cpuPolicy"]["default"], json!("Shared"));
    }

    #[test]
    fn vllm_waits_for_requests_until_the_grace_ends() {
        // ADR-0029: --shutdown-timeout fits after the pre-stop sleep, with
        // the exit margin, inside the grace the kubelet gives.
        let svc = svc_with(json!({"model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi"}));
        let pod = build_deployment(&svc)
            .unwrap()
            .spec
            .unwrap()
            .template
            .spec
            .unwrap();
        let args = pod.containers[0].args.clone().unwrap();
        let i = args
            .iter()
            .position(|a| a == "--shutdown-timeout")
            .expect("--shutdown-timeout on a serving pod");
        let timeout: i64 = args[i + 1].parse().unwrap();
        assert!(timeout > 0, "vLLM's default 0 aborts requests on SIGTERM");
        let grace = pod.termination_grace_period_seconds.unwrap();
        assert_eq!(
            PRE_STOP_SLEEP_SECONDS + timeout + VLLM_EXIT_MARGIN_SECONDS,
            grace
        );

        // A service's own value comes after ours, and vLLM keeps the last.
        let args = container(&svc_with(json!({
            "model": "m", "gpu": 1,
            "extraArgs": ["--shutdown-timeout", "0"],
        })))
        .args
        .unwrap();
        let last = args
            .iter()
            .rposition(|a| a == "--shutdown-timeout")
            .unwrap();
        assert_eq!(args[last + 1], "0");

        // The placeholder keeps its image's entrypoint.
        assert!(container(&svc_with(json!({"model": "m", "gpu": 0})))
            .args
            .is_none());
    }

    #[test]
    fn a_service_account_binds_the_identity_to_one_service() {
        // ADR-0030: unset keeps the namespace's default account (no field in
        // the pod template, so an upgrade rolls nothing).
        let pod = |spec| {
            build_deployment(&svc_with(spec))
                .unwrap()
                .spec
                .unwrap()
                .template
                .spec
                .unwrap()
        };
        assert_eq!(
            pod(json!({"model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi"})).service_account_name,
            None
        );
        // Set: every pod of the service, serving or placeholder, runs as it.
        for gpu in [0, 1] {
            let p =
                pod(json!({"model": "m", "gpu": gpu, "serviceAccountName": "qwen-model-reader"}));
            assert_eq!(
                p.service_account_name.as_deref(),
                Some("qwen-model-reader"),
                "gpu {gpu}"
            );
        }
    }

    #[test]
    fn the_crd_accepts_only_a_valid_service_account_name() {
        // ADR-0030: a DNS subdomain, checked by the API server, so a typo is
        // refused at apply time instead of a ReplicaSet that creates nothing.
        let crd = serde_json::to_value(VllmService::crd()).unwrap();
        let f = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
            ["properties"]["serviceAccountName"];
        assert_eq!(f["type"], json!("string"));
        assert_eq!(
            (f["minLength"].clone(), f["maxLength"].clone()),
            (json!(1), json!(253))
        );
        let re = regex_lite(f["pattern"].as_str().expect("pattern"));
        for ok in ["default", "qwen-model-reader", "a.b-c", "x1"] {
            assert!(re(ok), "{ok} refused");
        }
        for no in ["Model", "my_reader", "-x", "x-", "a..b", ""] {
            assert!(!re(no), "{no} accepted");
        }
    }

    /// The CRD pattern, applied to whole names: DNS-1123 labels joined by dots.
    fn regex_lite(pattern: &str) -> impl Fn(&str) -> bool {
        assert_eq!(
            pattern,
            r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$"
        );
        |name: &str| {
            !name.is_empty()
                && name.split('.').all(|l| {
                    !l.is_empty()
                        && l.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                        && !l.starts_with('-')
                        && !l.ends_with('-')
                })
        }
    }

    #[test]
    fn a_standalone_service_keeps_its_pod_template() {
        // No fleet label, no change: upgrading rolls out no standalone service.
        let spec = build_deployment(&sample())
            .expect("deployment")
            .spec
            .expect("spec");
        let pod = spec
            .template
            .metadata
            .and_then(|m| m.labels)
            .expect("pod labels");
        assert_eq!(Some(pod), spec.selector.match_labels);
    }

    #[test]
    fn service_selects_deployment_pods_on_port_8000() {
        let svc = sample();
        let service = build_service(&svc).expect("service");
        let deploy = build_deployment(&svc).expect("deployment");
        let pod_labels = deploy
            .spec
            .and_then(|s| s.template.metadata)
            .and_then(|m| m.labels)
            .expect("pod labels");
        let spec = service.spec.expect("service spec");
        // Every selector key must be present on the pod template, or the
        // Service selects nothing and ADR-0005 dec.5 silently has no
        // endpoints to speak of.
        for (k, v) in spec.selector.expect("selector").iter() {
            assert_eq!(pod_labels.get(k), Some(v));
        }
        let ports = spec.ports.expect("ports");
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].port, 8000);
    }
    #[test]
    fn network_policy_admits_extra_namespaces_only_when_set() {
        let svc = sample();
        let none = build_network_policy_with(&svc, "monitoring", &[]).expect("policy");
        let from = none.spec.unwrap().ingress.unwrap()[0].from.clone().unwrap();
        assert_eq!(from.len(), 2, "no extra namespaces by default");
        let extra = vec!["keda".to_string()];
        let np = build_network_policy_with(&svc, "monitoring", &extra).expect("policy");
        let from = np.spec.unwrap().ingress.unwrap()[0].from.clone().unwrap();
        assert_eq!(from.len(), 3);
        assert!(
            from[2].pod_selector.is_none(),
            "whole namespace, not a pod subset"
        );
        let sel = from[2].namespace_selector.clone().expect("ns selector");
        assert!(sel.match_labels.is_none());
        let exprs = sel.match_expressions.expect("expressions");
        assert_eq!(exprs.len(), 1);
        assert_eq!(exprs[0].key, "kubernetes.io/metadata.name");
        assert_eq!(exprs[0].operator, "In");
        assert_eq!(exprs[0].values, Some(extra));
    }

    #[test]
    fn network_policy_admits_only_clients_and_metrics_on_8000() {
        let svc = sample();
        let deploy = build_deployment(&svc).expect("deployment");
        let pod_labels = deploy
            .spec
            .and_then(|s| s.template.metadata)
            .and_then(|m| m.labels)
            .expect("pod labels");
        let np = build_network_policy(&svc, "monitoring").expect("policy");
        let spec = np.spec.expect("policy spec");
        // Selects exactly the Deployment's pods.
        let sel = spec
            .pod_selector
            .and_then(|s| s.match_labels)
            .expect("selector");
        for (k, v) in sel.iter() {
            assert_eq!(pod_labels.get(k), Some(v));
        }
        assert_eq!(spec.policy_types, Some(vec!["Ingress".to_string()]));
        let rules = spec.ingress.expect("ingress");
        assert_eq!(rules.len(), 1);
        let ports = rules[0].ports.clone().expect("ports");
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].port, Some(IntOrString::Int(8000)));
        let from = rules[0].from.clone().expect("from");
        assert_eq!(from.len(), 2);
        let client = from[0]
            .pod_selector
            .clone()
            .and_then(|s| s.match_labels)
            .expect("client");
        assert_eq!(client.get(CLIENT_LABEL), Some(&svc.name_any()));
        assert!(
            from[0].namespace_selector.is_none(),
            "clients must be same-namespace only"
        );
        let mns = from[1]
            .namespace_selector
            .clone()
            .and_then(|s| s.match_labels)
            .expect("ns");
        assert_eq!(
            mns.get("kubernetes.io/metadata.name"),
            Some(&"monitoring".to_string())
        );
    }
    #[test]
    fn model_cache_host_path_mounts_hf_cache() {
        let svc: VllmService = serde_json::from_value(json!({
            "metadata": {
                "name": "svc-b",
                "namespace": "default",
                "uid": "00000000-0000-0000-0000-000000000002"
            },
            "spec": {
                "model": "facebook/opt-125m",
                "gpu": 1,
                "modelCacheHostPath": "/opt/hf-cache"
            }
        }))
        .expect("valid fixture");
        let deploy = build_deployment(&svc).expect("deployment");
        let pod_spec = deploy.spec.and_then(|s| s.template.spec).expect("pod spec");
        let volumes = pod_spec.volumes.expect("volumes");
        let cache_vol = volumes
            .iter()
            .find(|v| v.name == "model-cache")
            .expect("model-cache volume");
        let host_path = cache_vol.host_path.as_ref().expect("hostPath source");
        assert_eq!(host_path.path, "/opt/hf-cache");
        assert_eq!(host_path.type_.as_deref(), Some("DirectoryOrCreate"));
        let mounts = pod_spec.containers[0]
            .volume_mounts
            .as_ref()
            .expect("mounts");
        let cache_mount = mounts
            .iter()
            .find(|m| m.name == "model-cache")
            .expect("model-cache mount");
        assert_eq!(cache_mount.mount_path, "/root/.cache/huggingface");
        // dshm must survive the addition
        assert!(volumes.iter().any(|v| v.name == "dshm"));
    }
    #[test]
    fn no_model_cache_volume_when_unset() {
        let svc: VllmService = serde_json::from_value(json!({
            "metadata": {
                "name": "svc-c",
                "namespace": "default",
                "uid": "00000000-0000-0000-0000-000000000003"
            },
            "spec": {"model": "facebook/opt-125m", "gpu": 1}
        }))
        .expect("valid fixture");
        let deploy = build_deployment(&svc).expect("deployment");
        let volumes = deploy
            .spec
            .and_then(|s| s.template.spec)
            .expect("pod spec")
            .volumes
            .expect("volumes");
        assert!(volumes.iter().all(|v| v.name != "model-cache"));
        assert!(volumes.iter().any(|v| v.name == "dshm"));
    }

    const STAGE_ID: &str = "https://github.com/MicheleCampi/eks-llm-inference-platform/.github/workflows/models-stage.yml@refs/heads/main";

    fn signed_svc(extra: serde_json::Value) -> VllmService {
        let mut spec = json!({
            "model": "s3://bucket/qwen/7ae5576", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "modelSignature": {"identity": STAGE_ID, "sizeLimit": "2Gi"},
            "env": [{"name": "AWS_REGION", "value": "eu-west-1"}],
            "apiKeySecretRef": {"name": "k", "key": "key"},
            "extraArgs": ["--served-model-name", "Qwen/Qwen2.5-0.5B-Instruct"]
        });
        for (k, v) in extra.as_object().unwrap() {
            spec[k] = v.clone();
        }
        svc_with(spec)
    }

    fn pod_of(svc: &VllmService) -> PodSpec {
        build_deployment(svc)
            .unwrap()
            .spec
            .unwrap()
            .template
            .spec
            .unwrap()
    }

    // ADR-0036: the Pod Security Standard `restricted`, as the API server
    // checks it, on every container of the pod.
    fn assert_restricted(pod: &PodSpec) {
        let psc = pod.security_context.as_ref().expect("pod security context");
        assert_eq!(psc.run_as_non_root, Some(true));
        assert!(psc.run_as_user.is_some_and(|u| u > 0));
        assert_eq!(
            psc.seccomp_profile.as_ref().map(|p| p.type_.as_str()),
            Some("RuntimeDefault")
        );
        for v in pod.volumes.iter().flatten() {
            assert!(v.host_path.is_none(), "hostPath volume {}", v.name);
        }
        let all = pod
            .containers
            .iter()
            .chain(pod.init_containers.iter().flatten());
        for c in all {
            let sc = c
                .security_context
                .as_ref()
                .expect("container security context");
            assert_eq!(sc.allow_privilege_escalation, Some(false), "{}", c.name);
            assert_eq!(sc.run_as_non_root, Some(true), "{}", c.name);
            assert_eq!(
                sc.capabilities.as_ref().and_then(|c| c.drop.clone()),
                Some(vec!["ALL".to_string()]),
                "{}",
                c.name
            );
            assert!(
                sc.privileged.is_none() && sc.run_as_user.is_none(),
                "{}",
                c.name
            );
        }
    }

    fn env_of(c: &Container, name: &str) -> Vec<String> {
        c.env
            .iter()
            .flatten()
            .filter(|e| e.name == name)
            .filter_map(|e| e.value.clone())
            .collect()
    }

    #[test]
    fn run_as_user_makes_a_serving_pod_restricted() {
        let pod = pod_of(&svc_with(json!({
            "model": "Qwen/Qwen2.5-0.5B-Instruct", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "runAsUser": 1000,
            "env": [{"name": "HOME", "value": "/root"}, {"name": "VLLM_CPU_KVCACHE_SPACE", "value": "1"}]
        })));
        assert_restricted(&pod);
        let psc = pod.security_context.as_ref().unwrap();
        assert_eq!(
            (psc.run_as_user, psc.run_as_group, psc.fs_group),
            (Some(1000), Some(1000), Some(1000))
        );
        let c = &pod.containers[0];
        // The operator's HOME wins over spec.env's; other variables pass.
        assert_eq!(env_of(c, "HOME"), [NON_ROOT_HOME]);
        assert_eq!(env_of(c, "USER"), ["vllm"]);
        assert_eq!(env_of(c, "VLLM_CPU_KVCACHE_SPACE"), ["1"]);
        let home = pod
            .volumes
            .iter()
            .flatten()
            .find(|v| v.name == "home")
            .expect("home volume");
        assert!(home.empty_dir.is_some());
        assert!(c
            .volume_mounts
            .iter()
            .flatten()
            .any(|m| m.name == "home" && m.mount_path == NON_ROOT_HOME));
    }

    #[test]
    fn run_as_user_covers_the_signed_model_init_containers() {
        let pod = pod_of(&signed_svc(json!({"runAsUser": 65532})));
        assert_restricted(&pod);
        for c in pod.init_containers.iter().flatten() {
            assert_eq!(env_of(c, "HOME"), [NON_ROOT_HOME], "{}", c.name);
            assert!(
                c.volume_mounts.iter().flatten().any(|m| m.name == "home"),
                "{}",
                c.name
            );
        }
        // The fetch still gets the spec's plain env, never the API key.
        let fetch = &pod.init_containers.as_ref().unwrap()[0];
        assert_eq!(env_of(fetch, "AWS_REGION"), ["eu-west-1"]);
        assert!(env_of(fetch, "VLLM_API_KEY").is_empty());
    }

    #[test]
    fn run_as_user_moves_the_model_cache_under_the_home() {
        let pod = pod_of(&svc_with(json!({
            "model": "m", "gpu": 1, "runAsUser": 1000, "modelCacheHostPath": "/opt/hf-cache"
        })));
        let mounts: Vec<_> = pod.containers[0].volume_mounts.iter().flatten().collect();
        let at = |n: &str| mounts.iter().position(|m| m.name == n).expect(n);
        assert_eq!(
            mounts[at("model-cache")].mount_path,
            "/home/vllm/.cache/huggingface"
        );
        // The home is mounted before the cache that sits under it.
        assert!(at("home") < at("model-cache"));
    }

    #[test]
    fn without_run_as_user_nothing_changes() {
        let pod = pod_of(&svc_with(json!({
            "model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "env": [{"name": "HOME", "value": "/data"}]
        })));
        assert!(pod.security_context.is_none());
        let c = &pod.containers[0];
        let sc = c.security_context.as_ref().unwrap();
        assert!(sc.run_as_non_root.is_none());
        assert_eq!(env_of(c, "HOME"), ["/data"]);
        assert!(pod.volumes.iter().flatten().all(|v| v.name != "home"));
    }

    #[test]
    fn run_as_user_keeps_the_placeholder_inert_and_non_root() {
        let pod = pod_of(&svc_with(
            json!({"model": "m", "gpu": 0, "runAsUser": 1000}),
        ));
        assert_restricted(&pod);
        assert!(pod.volumes.is_none());
        assert!(pod.containers[0].env.is_none());
    }

    #[test]
    fn a_signed_model_is_fetched_then_verified_before_vllm() {
        // ADR-0033: two init containers, in this order, on the model volume.
        let pod = pod_of(&signed_svc(json!({})));
        let init = pod.init_containers.expect("init containers");
        assert_eq!(
            init.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["model-fetch", "model-verify"]
        );
        let (fetch, verify) = (&init[0], &init[1]);
        // Images pinned by tag and digest (Kyverno disallow-latest-tag and
        // any digest policy admit them as they are).
        for c in &init {
            assert!(
                c.image.as_ref().unwrap().contains("@sha256:"),
                "{:?}",
                c.image
            );
        }
        // The fetch copies the location (one trailing slash: a prefix, not
        // a key) into the volume, writable.
        assert_eq!(fetch.command, Some(vec!["aws".to_string()]));
        let a = fetch.args.clone().unwrap();
        assert_eq!(&a[a.len() - 2..], ["s3://bucket/qwen/7ae5576/", "/model/"]);
        let m = &fetch.volume_mounts.as_ref().unwrap()[0];
        assert_eq!(
            (m.name.as_str(), m.mount_path.as_str(), m.read_only),
            ("model", "/model", None)
        );
        // The verify checks the copy, read only, against the expected signer.
        assert_eq!(verify.command, Some(vec!["model_signing".to_string()]));
        assert_eq!(
            verify.args.clone().unwrap(),
            [
                "verify",
                "sigstore",
                "--signature",
                "/model/model.sig",
                "--identity",
                STAGE_ID,
                "--identity_provider",
                "https://token.actions.githubusercontent.com",
                "/model"
            ]
            .map(String::from)
        );
        assert_eq!(
            verify.volume_mounts.as_ref().unwrap()[0].read_only,
            Some(true)
        );
        // The volume is on the node's disk, bounded by sizeLimit.
        let vol = pod
            .volumes
            .unwrap()
            .into_iter()
            .find(|v| v.name == "model")
            .expect("model volume");
        let ed = vol.empty_dir.expect("emptyDir");
        assert_eq!(ed.medium, None);
        assert_eq!(ed.size_limit, Some(Quantity("2Gi".to_string())));
    }

    #[test]
    fn vllm_serves_the_verified_copy_under_the_models_name() {
        let c = pod_of(&signed_svc(json!({}))).containers.remove(0);
        let args = c.args.unwrap();
        assert_eq!(args[0], "/model");
        // Served name = the location, as without a signature; extraArgs still win (last).
        let i = args
            .iter()
            .position(|a| a == "--served-model-name")
            .unwrap();
        assert_eq!(args[i + 1], "s3://bucket/qwen/7ae5576");
        assert_eq!(
            &args[args.len() - 2..],
            ["--served-model-name", "Qwen/Qwen2.5-0.5B-Instruct"]
        );
        let m = c
            .volume_mounts
            .unwrap()
            .into_iter()
            .find(|m| m.name == "model")
            .unwrap();
        assert_eq!((m.mount_path.as_str(), m.read_only), ("/model", Some(true)));
    }

    #[test]
    fn the_init_containers_get_the_servers_sizing_and_plain_env_only() {
        let pod = pod_of(&signed_svc(json!({"gpu": 1, "cpu": "4", "memory": "24Gi"})));
        let main = &pod.containers[0];
        for c in pod.init_containers.as_ref().unwrap() {
            let r = c.resources.as_ref().unwrap();
            assert_eq!(qty(&r.requests, "cpu").as_deref(), Some("4"));
            assert_eq!(qty(&r.limits, "memory").as_deref(), Some("24Gi"));
            // An init container holding a GPU would hold it for nothing.
            assert_eq!(qty(&r.limits, "nvidia.com/gpu"), None);
            assert_eq!(c.security_context, main.security_context);
        }
        let fetch = &pod.init_containers.as_ref().unwrap()[0];
        let names: Vec<_> = fetch
            .env
            .as_ref()
            .unwrap()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["AWS_REGION"]);
        // The verifier needs no credentials at all.
        assert!(pod.init_containers.as_ref().unwrap()[1].env.is_none());
    }

    #[test]
    fn without_a_signature_the_pod_is_unchanged() {
        // ADR-0033: no init container, no model volume, the model as given;
        // an upgrade rolls no pod of an unsigned service.
        let mut spec = signed_svc(json!({}));
        spec.spec.model_signature = None;
        let pod = pod_of(&spec);
        assert!(pod.init_containers.is_none());
        assert!(pod.volumes.unwrap().iter().all(|v| v.name != "model"));
        let args = pod.containers[0].args.clone().unwrap();
        assert_eq!(args[0], "s3://bucket/qwen/7ae5576");
        assert_eq!(
            args.iter().filter(|a| *a == "--served-model-name").count(),
            1
        );
        // A placeholder loads no weights, so it verifies none.
        let p = pod_of(&svc_with(json!({"model": "s3://b/m", "gpu": 0,
            "modelSignature": {"identity": STAGE_ID}})));
        assert!(p.init_containers.is_none());
    }

    #[test]
    fn the_crd_takes_a_signature_only_for_an_s3_model() {
        let crd = serde_json::to_value(VllmService::crd()).unwrap();
        let spec = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
        let rules = spec["x-kubernetes-validations"].as_array().unwrap();
        assert!(rules.iter().any(|r| r["rule"]
            .as_str()
            .unwrap()
            .contains("self.model.startsWith('s3://')")));
        let ms = &spec["properties"]["modelSignature"];
        assert_eq!(ms["required"], json!(["identity"]));
        assert_eq!(
            ms["properties"]["issuer"]["default"],
            json!("https://token.actions.githubusercontent.com")
        );
        assert_eq!(ms["properties"]["issuer"]["pattern"], json!("^https://"));
    }

    // ADR-0037: devices through a DRA claim instead of the device plugin.
    fn template_of(svc: &VllmService) -> ResourceClaimTemplate {
        build_claim_template(svc)
            .unwrap()
            .expect("a claim template")
    }

    fn exact(t: &ResourceClaimTemplate) -> ExactDeviceRequest {
        let reqs = t.spec.spec.devices.clone().unwrap().requests.unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].name, DEVICE_CLAIM);
        reqs[0].exactly.clone().unwrap()
    }

    #[test]
    fn device_class_replaces_the_gpu_limit_with_a_claim() {
        let svc = svc_with(json!({"model": "m", "gpu": 2, "cpu": "4", "memory": "24Gi",
            "deviceClassName": "gpu.nvidia.com"}));
        let pod = pod_of(&svc);
        let c = &pod.containers[0];
        let r = c.resources.as_ref().unwrap();
        assert_eq!(qty(&r.limits, "nvidia.com/gpu"), None);
        let claims = r.claims.as_ref().expect("container claims the device");
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].name, DEVICE_CLAIM);
        let pod_claims = pod.resource_claims.as_ref().expect("pod claims");
        let t = template_of(&svc);
        assert_eq!(pod_claims[0].name, DEVICE_CLAIM);
        assert_eq!(pod_claims[0].resource_claim_template_name, t.metadata.name);
        let e = exact(&t);
        assert_eq!(e.device_class_name, "gpu.nvidia.com");
        assert_eq!(e.allocation_mode.as_deref(), Some("ExactCount"));
        assert_eq!(e.count, Some(2));
        // Owned by the VllmService, in its namespace.
        assert_eq!(t.metadata.namespace.as_deref(), Some("default"));
        let owner = &t.metadata.owner_references.as_ref().unwrap()[0];
        assert_eq!(owner.kind, "VllmService");
        assert_eq!(owner.controller, Some(true));
        // A GPU pod keeps the driver path: DRA changes how the device is
        // allocated, not how the engine finds the driver.
        assert_eq!(env_of(c, "LD_LIBRARY_PATH"), ["/usr/local/nvidia/lib64"]);
    }

    #[test]
    fn a_cpu_server_with_a_device_class_holds_one_device() {
        let svc = svc_with(json!({"model": "m", "gpu": 0, "cpu": "1", "memory": "6Gi",
            "deviceClassName": "gpu.example.com"}));
        assert_eq!(exact(&template_of(&svc)).count, Some(1));
        let pod = pod_of(&svc);
        assert!(pod.resource_claims.is_some());
        assert!(env_of(&pod.containers[0], "LD_LIBRARY_PATH").is_empty());
    }

    #[test]
    fn the_placeholder_holds_no_device() {
        let svc = svc_with(json!({"model": "m", "gpu": 0, "deviceClassName": "gpu.example.com"}));
        assert!(build_claim_template(&svc).unwrap().is_none());
        let pod = pod_of(&svc);
        assert!(pod.resource_claims.is_none());
        assert!(pod.containers[0]
            .resources
            .as_ref()
            .unwrap()
            .claims
            .is_none());
    }

    #[test]
    fn without_a_device_class_nothing_changes() {
        let svc = svc_with(json!({"model": "m", "gpu": 1, "cpu": "4", "memory": "24Gi"}));
        assert!(build_claim_template(&svc).unwrap().is_none());
        let pod = pod_of(&svc);
        assert!(pod.resource_claims.is_none());
        let r = pod.containers[0].resources.as_ref().unwrap();
        assert_eq!(qty(&r.limits, "nvidia.com/gpu").as_deref(), Some("1"));
        assert!(r.claims.is_none());
    }

    #[test]
    fn the_signed_model_init_containers_do_not_hold_the_device() {
        let pod = pod_of(&signed_svc(json!({"deviceClassName": "gpu.example.com"})));
        let inits = pod.init_containers.as_ref().expect("init containers");
        assert!(!inits.is_empty());
        for c in inits {
            assert!(
                c.resources.as_ref().is_none_or(|r| r.claims.is_none()),
                "{}",
                c.name
            );
        }
        assert!(pod.containers[0]
            .resources
            .as_ref()
            .unwrap()
            .claims
            .is_some());
    }

    #[test]
    fn the_claim_template_is_renamed_when_what_it_asks_for_changes() {
        let name = |spec: serde_json::Value| template_of(&svc_with(spec)).metadata.name.unwrap();
        let base = json!({"model": "m", "gpu": 1, "deviceClassName": "gpu.nvidia.com"});
        let a = name(base.clone());
        assert!(a.starts_with("r-devices-"), "{a}");
        assert_eq!(a.len(), "r-devices-".len() + 8);
        // Same request, same name: a reconcile never churns the template.
        assert_eq!(a, name(base.clone()));
        // A field the template does not carry leaves the name alone.
        let mut other = base.clone();
        other["replicas"] = json!(3);
        assert_eq!(a, name(other));
        let mut count = base.clone();
        count["gpu"] = json!(2);
        assert_ne!(a, name(count));
        let mut class = base;
        class["deviceClassName"] = json!("gpu.example.com");
        assert_ne!(a, name(class));
        // FNV-1a pinned: a toolchain upgrade cannot rename templates.
        assert_eq!(fnv1a32(b"gpu.nvidia.com/1"), fnv1a32(b"gpu.nvidia.com/1"));
        assert_eq!(fnv1a32(b""), 0x811c_9dc5);
        assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
    }

    #[test]
    fn the_scheduler_reason_is_read_only_from_an_unschedulable_pod() {
        let pod = |status: &str, reason: &str| -> Pod {
            serde_json::from_value(json!({"metadata": {"name": "p"}, "status": {"conditions": [
                {"type": "PodScheduled", "status": status, "reason": reason,
                 "message": "0/1 nodes are available: 1 cannot allocate all claims."}]}}))
            .unwrap()
        };
        assert_eq!(
            unschedulable_reason(&pod("False", "Unschedulable")).as_deref(),
            Some("0/1 nodes are available: 1 cannot allocate all claims.")
        );
        assert_eq!(unschedulable_reason(&pod("True", "")), None);
        assert_eq!(unschedulable_reason(&pod("False", "SchedulingGated")), None);
        let no_status: Pod = serde_json::from_value(json!({"metadata": {"name": "p"}})).unwrap();
        assert_eq!(unschedulable_reason(&no_status), None);
    }
}
