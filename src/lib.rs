pub mod fleet_placement;
pub mod fleet_planning;
pub mod fleet_types;
pub mod metrics;
pub mod reconcile_timeout;

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Desired state for a vLLM inference service.
///
/// The cold-start-aware field (`warmup_strategy`) is what makes this
/// operator different from a generic Deployment wrapper: the operator
/// treats time-to-first-token as a first-class concern, configuring the
/// pod for the cold-start/decode-speed trade-off the spec asks for.
#[derive(CustomResource, Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[kube(
    group = "inference.michelecampi.dev",
    version = "v1alpha1",
    kind = "VllmService",
    namespaced,
    status = "VllmServiceStatus",
    shortname = "vllm",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Model","type":"string","jsonPath":".spec.model"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#,
    printcolumn = r#"{"name":"Message","type":"string","priority":1,"jsonPath":".status.message"}"#
)]
#[serde(rename_all = "camelCase")]
// ADR-0029: exclusive cores need whole cores and a memory limit, or the pod
// is not Guaranteed and the static CPU manager pins nothing. The API server
// rejects the spec instead of the operator shipping a pod that only looks
// pinned. `quantity()` is the Kubernetes CEL library (GA since 1.31).
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "!has(self.cpuPolicy) || self.cpuPolicy != 'Exclusive' || (has(self.cpu) && has(self.memory) && isQuantity(self.cpu) && quantity(self.cpu).isInteger() && quantity(self.cpu).isGreaterThan(quantity('0')))",
    "message": "cpuPolicy Exclusive needs cpu as whole cores written as an integer (e.g. \"2\", not \"2000m\") and memory set"
}, {
    "rule": "!has(self.modelSignature) || (self.model.startsWith('s3://') && self.model.size() > 5)",
    "message": "modelSignature needs model as an s3:// location (ADR-0033): the operator copies the weights from there and verifies the copy"
}]))]
pub struct VllmServiceSpec {
    /// HuggingFace model id to serve, e.g. "Qwen/Qwen2.5-7B-Instruct".
    pub model: String,
    /// Number of replicas to run.
    #[serde(default = "default_replicas")]
    pub replicas: i32,
    /// Cold-start vs decode-speed trade-off. `Eager` disables CUDA graphs
    /// for a faster cold start (better for scale-to-zero); `Graph` enables
    /// them for faster per-token decode at a higher cold-start cost, which
    /// is not always more end-to-end throughput (see docs/BENCHMARKS.md).
    #[serde(default)]
    pub warmup_strategy: WarmupStrategy,
    /// Requests the startup probe sends, in order, before a serving pod can
    /// be Ready (ADR-0031): give them the shape of the service's real
    /// traffic (prompt length, output length, streaming, API), so the first
    /// client request does not pay a one-time cost that a short warmup left
    /// unpaid. Each request must fit the server's context window
    /// (`--max-model-len`); one that does not keeps the pod from becoming
    /// Ready. All of them must finish within the probe's 110 s, or the
    /// probe retries (the server keeps what it warmed). Unset (the
    /// default): one completion of 16 tokens on a one-sentence prompt, as
    /// in v0.17.0-v0.20.0, and nothing rolls on upgrade. Ignored where there
    /// is no startup probe (placeholder pods, empty `healthPath`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 4))]
    pub warmup_requests: Vec<WarmupRequest>,
    /// Container image to run. Defaults to the official vLLM OpenAI server,
    /// pinned by tag and digest (v0.34.0): each operator release moves it
    /// on purpose, never a floating tag.
    #[serde(default = "default_image")]
    pub image: String,
    /// Number of GPUs to request per replica. With 0, the replica serves
    /// the model on CPU when both `cpu` and `memory` are set (a CPU image,
    /// e.g. the vLLM CPU release); otherwise it is an inert placeholder that
    /// runs the image's own entrypoint (e.g. CI on a cluster without GPUs).
    #[serde(default = "default_gpu")]
    pub gpu: i32,
    /// HTTP path for the readiness probe, e.g. "/health". When non-empty,
    /// the operator gates readiness (and thus the Warming->Ready transition)
    /// on this endpoint, so "Ready" means the server can actually serve.
    /// On serving pods it also adds a startup probe that sends one completion
    /// first (16 tokens, so decode runs too), so "Ready" means warm: the
    /// first client request does not pay the server's one-time costs (15.9 s
    /// against 2.1 s on the vLLM CPU image). Set to an empty string to disable both probes,
    /// for inert placeholder images that expose no HTTP health endpoint.
    #[serde(default = "default_health_path")]
    pub health_path: String,
    /// RuntimeClass for the workload pod. Cluster-dependent: K3s GPU nodes
    /// need "nvidia" to route the pod to the NVIDIA container runtime, while
    /// managed clusters (GKE, EKS, AKS) expose GPUs through the device plugin
    /// with the default runtime and define no such RuntimeClass. Leave unset
    /// (the default) on managed clusters; setting a non-existent RuntimeClass
    /// makes the API server reject the pod.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_class_name: Option<String>,
    /// Extra command-line arguments appended to `vllm serve <model>`, e.g.
    /// ["--max-model-len", "8192", "--gpu-memory-utilization", "0.90"].
    /// Keeps engine tuning (context length, memory fraction, quantization)
    /// in the resource spec rather than baked into the operator binary.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// CPU to request per replica, as a Kubernetes quantity (e.g. "4",
    /// "500m"). Request only, no limit: a CPU limit throttles the tokenizer
    /// and HTTP front-end under load. Unset (the default): the operator
    /// emits no CPU request and the namespace LimitRange default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    /// How a serving replica holds its CPU (ADR-0029). `Shared` (the
    /// default): `cpu` is a request only, as before, and the pod runs on the
    /// node's shared cores (Burstable QoS). `Exclusive`: the CPU limit equals
    /// the request, so with `memory` (request = limit) the pod is Guaranteed
    /// and a kubelet with the static CPU manager policy gives it whole cores
    /// of its own. The throttling that `Shared` avoids is a fractional limit
    /// on shared cores; on cores of its own the pod cannot use more than the
    /// limit anyway.
    /// Needs `cpu` as whole cores written as an integer (`"2"`, not
    /// `"2000m"`) and `memory`: the API server rejects the
    /// spec otherwise. Without the static policy on the node the pod is
    /// Guaranteed but still shares cores.
    #[serde(default)]
    pub cpu_policy: CpuPolicy,
    /// Memory per replica, as a Kubernetes quantity (e.g. "24Gi"). Set as
    /// both request and limit, so the pod gets a guaranteed amount and an
    /// OOM is a sizing signal rather than a noisy-neighbour surprise. Unset
    /// (the default): the namespace LimitRange default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Exact node this replica must land on, as a `kubernetes.io/hostname`
    /// nodeSelector. Set by the fleet controller (ADR-0004) to pin a placement
    /// to its chosen node while keeping the default scheduler in the loop
    /// (resource fit, admission, taint/toleration). Unset for standalone /
    /// CI use, where no node constraint is emitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    /// Host directory mounted at the container's HuggingFace cache
    /// (/root/.cache/huggingface). Point it at a node-local path holding a
    /// pre-downloaded model so a cold start loads weights from local disk
    /// instead of re-downloading them from the HF CDN, making reschedule
    /// latency an operator property rather than a network property. Unset
    /// (the default) keeps the download-in-pod behaviour. hostPath-backed:
    /// meant for single-tenant benchmark/edge clusters, not multi-tenant
    /// production.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_cache_host_path: Option<String>,
    /// Secret key holding the API key for vLLM, injected as the
    /// VLLM_API_KEY env var (never as a command-line arg, which `get pod`
    /// would show). The reference is not optional: a missing Secret keeps
    /// the pod from starting rather than starting it open. Unset (the
    /// default): no key, any client the NetworkPolicy admits can call it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_secret_ref: Option<ApiKeySecretRef>,
    /// ServiceAccount the replica's pods run as (ADR-0030), so a cloud
    /// identity (EKS Pod Identity, IRSA, GKE Workload Identity) is bound to
    /// this one service instead of the namespace's `default` account, which
    /// every other pod there shares. The account must exist in the
    /// service's namespace: the operator references it and does not create
    /// it (its annotations and bindings belong to the platform team). A
    /// missing account keeps the pods from being created, with the reason on
    /// the ReplicaSet. Unset (the default): the namespace's `default`
    /// account, as before, and nothing rolls on upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(
        length(min = 1, max = 253),
        regex(pattern = r"^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$")
    )]
    pub service_account_name: Option<String>,
    /// Weights run only if their OpenSSF Model Signing (OMS) signature
    /// verifies (ADR-0033). The model must be an `s3://` location holding
    /// the weights and the signature, `model.sig`, made by
    /// `model_signing sign sigstore`. Two init containers run before the
    /// server: one copies the location into a volume of the pod, one checks
    /// the copy against the signature and the expected signer (Sigstore
    /// keyless: certificate identity and OIDC issuer). A missing signature,
    /// another signer, or any file changed, added or removed since signing
    /// stops the pod before vLLM starts. vLLM then serves the verified copy,
    /// read only, so the bytes it loads are the bytes that were checked.
    /// The copy takes room on the node: up to `sizeLimit`. The served model
    /// id stays `model` (`--served-model-name`). Unset (the default): vLLM
    /// reads `model` directly, as before, and nothing rolls on upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_signature: Option<ModelSignature>,
    /// Latency objective the team declares for this service. Unset: the
    /// platform-wide objective applies (ADR-0013: TTFT <= 1s for 95%).
    /// Bounds are enforced by the API server through the CRD schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<Objective>,
    /// Monthly budget the team declares for this service, in EUR. Used for
    /// showback against the measured cost per million tokens (ADR-0025).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    /// Extra environment variables for a serving replica, plain values only
    /// (credentials go through `apiKeySecretRef`, never here). For engine
    /// settings that have no command-line flag, e.g. `VLLM_CPU_KVCACHE_SPACE`:
    /// GiB of KV cache the vLLM CPU image reserves, 4 by default whatever the
    /// memory limit. Names the operator sets itself (`LD_LIBRARY_PATH`,
    /// `VLLM_API_KEY`) are reserved and ignored here. Not applied to the
    /// placeholder pod.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<PlainEnvVar>,
    /// How replicas spread across zones (`topology.kubernetes.io/zone`),
    /// maxSkew 1. `Preferred` (the default) asks the scheduler to spread and
    /// still places a replica when it cannot. `Required` keeps a replica
    /// Pending rather than stacking it in a zone that already has more, so
    /// an autoscaler such as Karpenter launches a node in the other zone
    /// (EKS game day #1, 2026-11-20: after a Spot interruption both replicas
    /// ended in one zone). Required needs zone labels on the nodes: on a
    /// cluster without them (kind) the pods stay Pending. `Disabled` emits no
    /// constraint. Ignored when `nodeName` pins the replica.
    #[serde(default)]
    pub zone_spread: ZoneSpread,
    /// Seconds a rollout of a new spec may go without progress before the
    /// Deployment reports it stuck (`progressDeadlineSeconds`), and the
    /// VllmService with it: condition `Stalled=True`, `Ready=False` with
    /// reason `RolloutStuck` (ADR-0035). Unset (the default): the
    /// Deployment default, 600 s. Raise it for models whose cold start
    /// takes longer (weights of tens of GB on a cold node); lower it where
    /// a stuck promotion must page sooner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 30, max = 86400))]
    pub progress_deadline_seconds: Option<i32>,
    /// Run every container of the pod as this user id, never root, so the
    /// pod is admitted in a namespace that enforces the Pod Security
    /// Standard `restricted` (ADR-0036). The operator then sets
    /// `runAsNonRoot`, this user and group, `fsGroup`, a writable home on an
    /// emptyDir at /home/vllm (HOME, USER and LOGNAME for the engine's
    /// caches) and mounts `modelCacheHostPath` under that home. Unset (the
    /// default): the image's own user, root for vllm/vllm-openai, admitted
    /// at `baseline` but not at `restricted`. `modelCacheHostPath` is a
    /// hostPath volume, which `restricted` refuses whatever the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub run_as_user: Option<i64>,
    /// Request the replica's devices through Dynamic Resource Allocation
    /// (ADR-0037): the operator owns a ResourceClaimTemplate of this
    /// DeviceClass (`gpu.nvidia.com` for the NVIDIA DRA driver) asking for
    /// `gpu` devices, or one when `gpu` is 0, and the serving container
    /// consumes the claim instead of the `nvidia.com/gpu` device-plugin
    /// limit. Each pod gets its own claim, so a device the cluster taints
    /// as faulty (DeviceTaintRule, NoExecute) evicts only the pods using it
    /// and their replacements are allocated a healthy device. Unset (the
    /// default): the device-plugin limit, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 253))]
    pub device_class_name: Option<String>,
}

/// Home of a pod that runs as `runAsUser` (ADR-0036): an emptyDir, so the
/// engine's caches (Hugging Face, vLLM, torch) are writable for any user id.
/// ADR-0037: the name of the pod's DRA claim and of the container's
/// reference to it.
pub const DEVICE_CLAIM: &str = "devices";

/// ADR-0037: how many devices one replica's claim asks for: `gpu`, or one
/// device when the replica is a CPU server that only holds the device (the
/// kind test with a simulated driver).
pub fn device_count(gpu: i32) -> i64 {
    i64::from(gpu.max(1))
}

pub const NON_ROOT_HOME: &str = "/home/vllm";

/// OIDC issuer of GitHub Actions: the default signer of `modelSignature`.
pub const GITHUB_ACTIONS_ISSUER: &str = "https://token.actions.githubusercontent.com";

fn default_signature_issuer() -> String {
    GITHUB_ACTIONS_ISSUER.to_string()
}

/// Who must have signed the weights (ADR-0033), Sigstore keyless.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSignature {
    /// Identity in the signing certificate, compared exactly. For a GitHub
    /// Actions workflow: `https://github.com/<owner>/<repo>/.github/workflows/<file>@<ref>`,
    /// e.g. the staging workflow on `refs/heads/main`.
    #[schemars(length(min = 1, max = 1024))]
    pub identity: String,
    /// OIDC issuer of that identity. Default: GitHub Actions
    /// (`https://token.actions.githubusercontent.com`).
    #[serde(default = "default_signature_issuer")]
    #[schemars(length(min = 1, max = 1024), regex(pattern = r"^https://"))]
    pub issuer: String,
    /// Most room the verified copy may take on the node, as a Kubernetes
    /// quantity (e.g. "2Gi"). A copy that grows past it gets the pod
    /// evicted. Unset: no limit beyond the node's free ephemeral storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_limit: Option<String>,
}

/// How a serving replica holds its CPU (ADR-0029).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Default, PartialEq)]
pub enum CpuPolicy {
    /// CPU request only: Burstable QoS, shared cores.
    #[default]
    Shared,
    /// CPU limit = request on whole cores: Guaranteed QoS, exclusive cores
    /// under the kubelet's static CPU manager policy.
    Exclusive,
}

/// One request of the startup probe's warmup (ADR-0031).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WarmupRequest {
    /// OpenAI API the request goes to. `Completions` (the default):
    /// `/v1/completions`; `ChatCompletions`: `/v1/chat/completions`, one
    /// user message, through the model's chat template.
    #[serde(default)]
    pub api: WarmupApi,
    /// Prompt length, in words from a fixed list (about one token each on
    /// common tokenizers). The prompt and the output must fit the context
    /// window.
    #[schemars(range(min = 1, max = 131072))]
    pub prompt_tokens: u32,
    /// Output tokens; the probe asks for exactly this many (`min_tokens`,
    /// `ignore_eos`), so decode runs every step.
    #[schemars(range(min = 1, max = 8192))]
    pub max_tokens: u32,
    /// Stream the answer, as clients that measure time to first token do.
    #[serde(default)]
    pub stream: bool,
}

/// API of a warmup request.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Default, PartialEq)]
pub enum WarmupApi {
    /// `/v1/completions`.
    #[default]
    Completions,
    /// `/v1/chat/completions`.
    ChatCompletions,
}

/// Zone spread of a service's replicas.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Default, PartialEq)]
pub enum ZoneSpread {
    /// whenUnsatisfiable: ScheduleAnyway.
    #[default]
    Preferred,
    /// whenUnsatisfiable: DoNotSchedule.
    Required,
    /// No zone constraint.
    Disabled,
}

/// Environment variables the operator sets itself; `spec.env` cannot
/// override them.
pub const RESERVED_ENV: [&str; 2] = ["LD_LIBRARY_PATH", "VLLM_API_KEY"];

/// Set by the operator when `runAsUser` is (ADR-0036); `spec.env` cannot
/// override them then. `USER` and `LOGNAME` let `getpass.getuser()` answer
/// for a user id with no entry in the image's /etc/passwd (torch calls it).
pub const NON_ROOT_ENV: [&str; 3] = ["HOME", "USER", "LOGNAME"];

/// One environment variable with a literal value.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
pub struct PlainEnvVar {
    /// Variable name.
    pub name: String,
    /// Literal value.
    pub value: String,
}

/// Time-to-first-token objective: `percentile`% of requests must see the
/// first token within `ttftSeconds`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Objective {
    /// TTFT target in seconds.
    #[schemars(range(min = 0.05, max = 60.0))]
    pub ttft_seconds: f64,
    /// Share of requests, in percent, that must meet the target.
    #[schemars(range(min = 50.0, max = 99.9))]
    pub percentile: f64,
}

/// Monthly spending limit for the service.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    /// Budget in EUR per calendar month.
    #[schemars(range(min = 0.0))]
    pub eur_per_month: f64,
}

/// Reference to one key of a Secret in the VllmService's namespace.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq)]
pub struct ApiKeySecretRef {
    /// Secret name.
    pub name: String,
    /// Key within the Secret whose value is the API key.
    pub key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Default, PartialEq)]
pub enum WarmupStrategy {
    /// enforce_eager=true — fast cold start, slower per-token decode.
    #[default]
    Eager,
    /// CUDA graphs on — slow cold start, faster per-token decode.
    Graph,
}

fn default_replicas() -> i32 {
    1
}
/// Pinned so that a VllmService without `image` is reproducible and passes
/// admission policies that reject `:latest` (e.g. Kyverno disallow-latest-tag).
pub const DEFAULT_IMAGE: &str =
    "vllm/vllm-openai:v0.34.0@sha256:20fdb089454afbb324efa4110a2c025ff7b27cc1a086e07aa580b18df8ad1ce1";
pub fn default_image() -> String {
    DEFAULT_IMAGE.to_string()
}
fn default_gpu() -> i32 {
    1
}
fn default_health_path() -> String {
    "/health".to_string()
}

/// Observed state, written back by the operator.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase")]
pub struct VllmServiceStatus {
    /// Lifecycle phase: Pending -> Warming -> Ready; Updating while a new
    /// spec rolls out and replicas of the previous one still serve
    /// (ADR-0034).
    pub phase: String,
    /// Human-readable detail about the current phase.
    pub message: String,
    /// The `metadata.generation` of this VllmService the status describes
    /// (ADR-0034): a client that changed the spec reads Ready as "my spec
    /// serves" only once this reaches its generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// Replicas ready, whatever spec they run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_replicas: Option<i32>,
    /// Replicas on the current spec, ready or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_replicas: Option<i32>,
    /// Standard conditions (ADR-0035), in the shape of `metav1.Condition`
    /// and with the types the Kubernetes status library (kstatus: Flux,
    /// kpt, cli-utils) reads: `Ready`, `Reconciling`, `Stalled`. So
    /// `kubectl wait --for=condition=Ready` and generic health checks work
    /// without knowing this operator's phases.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("x-kubernetes-list-type" = "map", "x-kubernetes-list-map-keys" = ["type"]))]
    pub conditions: Vec<Condition>,
}

/// One condition, in the shape of `metav1.Condition` (ADR-0035).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// `Ready`, `Reconciling` or `Stalled`.
    #[serde(rename = "type")]
    pub type_: String,
    /// `True`, `False` or `Unknown`.
    pub status: String,
    /// CamelCase reason, for machines.
    pub reason: String,
    /// Detail, for people.
    pub message: String,
    /// When `status` last changed (RFC 3339).
    pub last_transition_time: String,
    /// The VllmService generation the condition was computed for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}

/// What the owned Deployment reports about its rollout (ADR-0034).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rollout {
    /// Deployment `metadata.generation`.
    pub generation: i64,
    /// Deployment `status.observedGeneration`.
    pub observed_generation: i64,
    /// Deployment `status.replicas`: pods of every template.
    pub replicas: i32,
    /// `status.updatedReplicas`: pods of the current template.
    pub updated: i32,
    /// `status.availableReplicas`.
    pub available: i32,
    /// `status.readyReplicas`.
    pub ready: i32,
    /// Condition Progressing=False, reason ProgressDeadlineExceeded.
    pub deadline_exceeded: bool,
}

impl Rollout {
    /// The rollout of the current template is over, as `kubectl rollout
    /// status` decides it: the controller saw the template, every desired
    /// replica runs it and is available, and no pod of an older one is left.
    pub fn complete(&self, desired: i32) -> bool {
        self.observed_generation >= self.generation
            && self.updated >= desired
            && self.replicas <= self.updated
            && self.available >= self.updated
    }
}

/// Phase from the rollout (ADR-0034). Until 0.23.0 the phase read ready
/// replicas only, so a new spec whose pods could not start (weights whose
/// signature fails, a bad image) still read Ready while the previous spec's
/// replica served: true of the pod, false of the spec. Ready now also means
/// the rollout of the current spec is complete; while replicas of the
/// previous spec still serve it is Updating.
pub fn status_for(desired: i32, r: &Rollout) -> (&'static str, String) {
    if r.complete(desired) || r.ready == 0 {
        let (phase, msg) = phase_for(desired, r.ready);
        if r.deadline_exceeded && r.ready == 0 {
            return (
                phase,
                format!("{msg}; rollout stuck (ProgressDeadlineExceeded)"),
            );
        }
        return (phase, msg);
    }
    (
        "Updating",
        format!(
            "{}/{desired} replicas ready; rollout of the current spec not complete: {}{}",
            r.ready,
            rollout_wait(desired, r),
            if r.deadline_exceeded {
                "; rollout stuck (ProgressDeadlineExceeded)"
            } else {
                ""
            }
        ),
    )
}

/// What the rollout waits for, in the words and order of `kubectl rollout
/// status`. Until 0.24.0 the message said "1/1 on the current spec" from
/// `updatedReplicas`, which counts pods created on the current spec,
/// started or not: next to "1/1 replicas ready" it read as if the new spec
/// served. The Deployment does not report how many of its updated pods are
/// ready, only how many are available, so the message says what it knows.
pub fn rollout_wait(desired: i32, r: &Rollout) -> String {
    if r.observed_generation < r.generation {
        "the Deployment controller has not yet seen the new spec".to_string()
    } else if r.updated < desired {
        format!("{} of {desired} new replicas created", r.updated)
    } else if r.replicas > r.updated {
        // The Deployment cannot say whether its ready replicas are the old
        // or the new ones; it can say that old ones are still there.
        let old = r.replicas - r.updated;
        let pods = if old == 1 { "replica" } else { "replicas" };
        format!("{old} {pods} of the previous spec still running")
    } else {
        format!(
            "{} of {} updated replicas available",
            r.available, r.updated
        )
    }
}

/// ADR-0036: the Deployment's `ReplicaFailure` message, when pods cannot be
/// created at all (refused at admission by Pod Security or a quota), added
/// to the status message so that `kubectl get` and the conditions show why.
pub fn with_replica_failure(message: String, failure: Option<&str>) -> String {
    match failure.map(str::trim).filter(|f| !f.is_empty()) {
        Some(f) => format!("{message}; pods not created: {f}"),
        None => message,
    }
}

/// ADR-0037: the scheduler's reason when a replica's pod exists but cannot
/// be placed (PodScheduled=False, Unschedulable), such as no device left
/// that the DRA claim may use after a device is tainted as faulty. Added to
/// the status message so the service says why it is not ready. It does not
/// set Stalled: the pod schedules on its own once a device or node frees.
pub fn with_unschedulable(message: String, reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => format!("{message}; pods unschedulable: {r}"),
        None => message,
    }
}

pub const CONDITION_READY: &str = "Ready";
pub const CONDITION_RECONCILING: &str = "Reconciling";
pub const CONDITION_STALLED: &str = "Stalled";

/// Conditions from the phase and the rollout (ADR-0035), following the
/// kstatus convention: `Ready` is the one a client waits for;
/// `Reconciling` and `Stalled` are "abnormal-true" (present and True only
/// while something is in progress or stuck). All three are always written,
/// so `kubectl wait --for=condition=Stalled=False` has something to read.
/// `lastTransitionTime` moves only when a condition's status changes.
pub fn conditions_for(
    phase: &str,
    message: &str,
    r: &Rollout,
    generation: Option<i64>,
    previous: &[Condition],
    now: &str,
) -> Vec<Condition> {
    let ready = phase == "Ready";
    let ready_reason = match (phase, r.deadline_exceeded) {
        ("Ready", _) => "Serving",
        (_, true) => "RolloutStuck",
        ("Updating", false) => "RollingOut",
        ("Warming", false) => "Warming",
        _ => "NoReplicaReady",
    };
    let (rec, rec_reason) = match (ready, r.deadline_exceeded) {
        (true, _) => (false, "Serving"),
        (false, true) => (false, "RolloutStuck"),
        (false, false) => (true, ready_reason),
    };
    let stalled_reason = if r.deadline_exceeded {
        "ProgressDeadlineExceeded"
    } else {
        "WithinProgressDeadline"
    };
    let tf = |b: bool| if b { "True" } else { "False" };
    [
        (
            CONDITION_READY,
            tf(ready),
            ready_reason,
            message.to_string(),
        ),
        (
            CONDITION_RECONCILING,
            tf(rec),
            rec_reason,
            if rec {
                message.to_string()
            } else {
                String::new()
            },
        ),
        (
            CONDITION_STALLED,
            tf(r.deadline_exceeded),
            stalled_reason,
            if r.deadline_exceeded {
                message.to_string()
            } else {
                String::new()
            },
        ),
    ]
    .into_iter()
    .map(|(t, status, reason, message)| {
        let last_transition_time = previous
            .iter()
            .find(|c| c.type_ == t && c.status == status)
            .map(|c| c.last_transition_time.clone())
            .unwrap_or_else(|| now.to_string());
        Condition {
            type_: t.to_string(),
            status: status.to_string(),
            reason: reason.to_string(),
            message,
            last_transition_time,
            observed_generation: generation,
        }
    })
    .collect()
}

/// Lifecycle phase derived from the owned Deployment's ready replicas.
///
/// This is the heart of the operator: a vLLM pod that Kubernetes considers
/// "Running" is not yet able to serve a token — it still has to load weights
/// and warm up. The cold-start study quantified that gap; here it becomes an
/// observable phase. "Ready" means warm, not merely alive.
pub fn phase_for(desired: i32, ready: i32) -> (&'static str, String) {
    if ready == 0 {
        (
            "Pending",
            "Deployment created; no replica ready yet".to_string(),
        )
    } else if ready < desired {
        (
            "Warming",
            format!("{ready}/{desired} replicas ready; warming up"),
        )
    } else {
        (
            "Ready",
            format!("{ready}/{desired} replicas ready and warm"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{device_count, with_replica_failure, with_unschedulable};

    #[test]
    fn an_unschedulable_pod_reads_on_the_status_message() {
        let why = "0/1 nodes are available: 1 cannot allocate all claims. still not schedulable, preemption: 0/1 nodes are available: 1 Preemption is not helpful for scheduling.";
        assert_eq!(
            with_unschedulable("0/1 replicas ready".into(), Some(why)),
            format!("0/1 replicas ready; pods unschedulable: {why}")
        );
        assert_eq!(with_unschedulable("m".into(), None), "m");
        assert_eq!(with_unschedulable("m".into(), Some("")), "m");
    }

    #[test]
    fn a_claim_asks_for_the_gpus_or_one_device() {
        assert_eq!(device_count(2), 2);
        assert_eq!(device_count(1), 1);
        assert_eq!(device_count(0), 1);
    }

    #[test]
    fn a_replica_failure_reads_on_the_status_message() {
        let refused = "pods \"r-1\" is forbidden: violates PodSecurity \"restricted:latest\": runAsNonRoot != true";
        assert_eq!(
            with_replica_failure("0/1 replicas ready".into(), Some(refused)),
            format!("0/1 replicas ready; pods not created: {refused}")
        );
        assert_eq!(with_replica_failure("m".into(), None), "m");
        assert_eq!(with_replica_failure("m".into(), Some("  ")), "m");
    }

    #[test]
    fn default_image_is_pinned_not_latest() {
        // Admission policies such as Kyverno disallow-latest-tag reject
        // :latest; the default must be a tag and a digest.
        let (name, digest) = DEFAULT_IMAGE.split_once('@').expect("digest");
        assert!(!name.ends_with(":latest") && name.contains(':'), "{name}");
        assert!(
            digest.starts_with("sha256:") && digest.len() == 71,
            "{digest}"
        );
    }

    use super::*;

    fn rollout(updated: i32, replicas: i32, available: i32, ready: i32) -> Rollout {
        Rollout {
            generation: 2,
            observed_generation: 2,
            replicas,
            updated,
            available,
            ready,
            deadline_exceeded: false,
        }
    }

    #[test]
    fn a_new_spec_that_cannot_start_is_updating_not_ready() {
        // F1 of model-promotion-bridge's e2e: one replica of the previous
        // spec serves, the one of the new spec stays in Init:Error.
        let (phase, msg) = status_for(1, &rollout(1, 2, 1, 1));
        assert_eq!(phase, "Updating");
        assert!(msg.contains("1/1 replicas ready"), "{msg}");
        // The 0.24.0 message said "1/1 on the current spec" here, which read
        // as if the new spec served (bridge e2e, 2026-12-07).
        assert!(!msg.contains("on the current spec,"), "{msg}");
        assert!(
            msg.contains("1 replica of the previous spec still running"),
            "{msg}"
        );
        let mut r = rollout(1, 2, 1, 1);
        r.deadline_exceeded = true;
        assert!(status_for(1, &r).1.contains("ProgressDeadlineExceeded"));
    }

    #[test]
    fn a_template_not_yet_observed_is_updating() {
        let mut r = rollout(1, 1, 1, 1);
        r.generation = 3;
        assert_eq!(status_for(1, &r).0, "Updating");
    }

    #[test]
    fn rollout_status_fields_are_camel_case_like_every_kubernetes_status() {
        let st = VllmServiceStatus {
            phase: "Updating".into(),
            message: String::new(),
            observed_generation: Some(2),
            ready_replicas: Some(1),
            updated_replicas: Some(0),
            conditions: vec![],
        };
        let v = serde_json::to_value(&st).unwrap();
        assert_eq!(v["observedGeneration"], 2);
        assert_eq!(v["readyReplicas"], 1);
        assert_eq!(v["updatedReplicas"], 0);
    }

    #[test]
    fn a_complete_rollout_reads_as_before() {
        assert_eq!(status_for(1, &rollout(1, 1, 1, 1)).0, "Ready");
        assert_eq!(status_for(3, &rollout(3, 3, 3, 1)).0, "Warming");
        assert_eq!(status_for(1, &rollout(1, 2, 0, 0)).0, "Pending");
        // Old pod still terminating after the new one is available.
        assert_eq!(status_for(1, &rollout(1, 2, 1, 1)).0, "Updating");
    }

    #[test]
    fn zero_ready_is_pending() {
        let (phase, _) = phase_for(3, 0);
        assert_eq!(phase, "Pending");
    }

    #[test]
    fn partial_ready_is_warming() {
        let (phase, msg) = phase_for(3, 1);
        assert_eq!(phase, "Warming");
        assert!(msg.contains("1/3"));
    }

    #[test]
    fn all_ready_is_ready() {
        let (phase, msg) = phase_for(3, 3);
        assert_eq!(phase, "Ready");
        assert!(msg.contains("3/3"));
    }

    #[test]
    fn single_replica_ready() {
        // The common scale-to-one case: one desired, one ready -> Ready.
        let (phase, _) = phase_for(1, 1);
        assert_eq!(phase, "Ready");
    }

    #[test]
    fn ready_exceeding_desired_is_still_ready() {
        // During a scale-down a Deployment can briefly report more ready
        // than desired; that is still a serving state, not a warming one.
        let (phase, _) = phase_for(2, 3);
        assert_eq!(phase, "Ready");
    }

    fn cond<'a>(cs: &'a [Condition], t: &str) -> &'a Condition {
        cs.iter().find(|c| c.type_ == t).expect(t)
    }

    #[test]
    fn a_served_spec_is_ready_and_neither_reconciling_nor_stalled() {
        let r = rollout(1, 1, 1, 1);
        let (phase, msg) = status_for(1, &r);
        let cs = conditions_for(phase, &msg, &r, Some(2), &[], "t0");
        assert_eq!(cs.len(), 3);
        let ready = cond(&cs, "Ready");
        assert_eq!(
            (ready.status.as_str(), ready.reason.as_str()),
            ("True", "Serving")
        );
        assert_eq!(ready.observed_generation, Some(2));
        assert_eq!(cond(&cs, "Reconciling").status, "False");
        assert_eq!(cond(&cs, "Stalled").status, "False");
    }

    #[test]
    fn a_rollout_in_progress_is_reconciling_and_not_ready() {
        let r = rollout(1, 2, 1, 1);
        let (phase, msg) = status_for(1, &r);
        let cs = conditions_for(phase, &msg, &r, Some(3), &[], "t0");
        let ready = cond(&cs, "Ready");
        assert_eq!(
            (ready.status.as_str(), ready.reason.as_str()),
            ("False", "RollingOut")
        );
        assert_eq!(cond(&cs, "Reconciling").status, "True");
        assert_eq!(cond(&cs, "Stalled").status, "False");
    }

    #[test]
    fn a_stuck_rollout_is_stalled_and_not_ready() {
        let mut r = rollout(1, 2, 1, 1);
        r.deadline_exceeded = true;
        let (phase, msg) = status_for(1, &r);
        assert_eq!(phase, "Updating");
        let cs = conditions_for(phase, &msg, &r, Some(3), &[], "t0");
        let ready = cond(&cs, "Ready");
        assert_eq!(
            (ready.status.as_str(), ready.reason.as_str()),
            ("False", "RolloutStuck")
        );
        assert_eq!(cond(&cs, "Reconciling").status, "False");
        let st = cond(&cs, "Stalled");
        assert_eq!(
            (st.status.as_str(), st.reason.as_str()),
            ("True", "ProgressDeadlineExceeded")
        );
        assert!(st.message.contains("rollout stuck"), "{}", st.message);
    }

    #[test]
    fn a_first_spec_that_never_starts_is_stalled_too() {
        let mut r = rollout(1, 1, 0, 0);
        r.deadline_exceeded = true;
        let (phase, msg) = status_for(1, &r);
        assert_eq!(phase, "Pending");
        assert!(msg.contains("ProgressDeadlineExceeded"), "{msg}");
        let cs = conditions_for(phase, &msg, &r, Some(1), &[], "t0");
        assert_eq!(cond(&cs, "Ready").reason, "RolloutStuck");
        assert_eq!(cond(&cs, "Stalled").status, "True");
    }

    #[test]
    fn last_transition_time_moves_only_when_the_status_changes() {
        let r = rollout(1, 2, 1, 1);
        let (phase, msg) = status_for(1, &r);
        let first = conditions_for(phase, &msg, &r, Some(3), &[], "t0");
        let again = conditions_for(phase, &msg, &r, Some(3), &first, "t1");
        assert!(again.iter().all(|c| c.last_transition_time == "t0"));
        let done = rollout(1, 1, 1, 1);
        let (phase, msg) = status_for(1, &done);
        let served = conditions_for(phase, &msg, &done, Some(3), &again, "t2");
        assert_eq!(cond(&served, "Ready").last_transition_time, "t2");
        assert_eq!(cond(&served, "Reconciling").last_transition_time, "t2");
        // Stalled stayed False: its time does not move.
        assert_eq!(cond(&served, "Stalled").last_transition_time, "t0");
    }

    #[test]
    fn conditions_serialize_like_metav1_condition() {
        let r = rollout(1, 1, 1, 1);
        let cs = conditions_for("Ready", "m", &r, Some(2), &[], "2026-12-12T00:00:00Z");
        let v = serde_json::to_value(&cs[0]).unwrap();
        for k in [
            "type",
            "status",
            "reason",
            "message",
            "lastTransitionTime",
            "observedGeneration",
        ] {
            assert!(v.get(k).is_some(), "{k} missing in {v}");
        }
    }

    #[test]
    fn the_rollout_message_follows_kubectl_rollout_status() {
        let mut r = rollout(1, 1, 1, 1);
        r.generation = 3;
        assert!(rollout_wait(1, &r).contains("not yet seen"));
        assert_eq!(
            rollout_wait(3, &rollout(1, 3, 2, 2)),
            "1 of 3 new replicas created"
        );
        assert_eq!(
            rollout_wait(2, &rollout(2, 2, 1, 1)),
            "1 of 2 updated replicas available"
        );
    }
}

#[cfg(test)]
mod spec_contract_tests {
    use super::*;

    #[test]
    fn spec_without_objective_or_budget_still_parses() {
        let s: VllmServiceSpec = serde_json::from_str(r#"{"model":"m"}"#).unwrap();
        assert_eq!(s.objective, None);
        assert_eq!(s.budget, None);
    }

    #[test]
    fn objective_and_budget_parse_in_camel_case() {
        let s: VllmServiceSpec = serde_json::from_str(
            r#"{"model":"m","objective":{"ttftSeconds":0.8,"percentile":95.0},"budget":{"eurPerMonth":300.0}}"#,
        )
        .unwrap();
        assert_eq!(
            s.objective,
            Some(Objective {
                ttft_seconds: 0.8,
                percentile: 95.0
            })
        );
        assert_eq!(
            s.budget,
            Some(Budget {
                eur_per_month: 300.0
            })
        );
    }

    #[test]
    fn schema_bounds_are_enforced_by_the_api_server() {
        let schema = serde_json::to_string(&schemars::schema_for!(Objective)).unwrap();
        for bound in [
            r#""minimum":50.0"#,
            r#""maximum":99.9"#,
            r#""minimum":0.05"#,
            r#""maximum":60.0"#,
        ] {
            assert!(schema.contains(bound), "missing {bound} in {schema}");
        }
    }
}
