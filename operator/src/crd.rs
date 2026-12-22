//! The resources, which are also the operator's API reference.

use hitari::engine::{Preview, Recovered};
use hitari::policy::{Baseline, Decides, Match, Policy, Severity};
use hitari::tempo::{Progress, Tempo};
use k8s_openapi::api::core::v1::ResourceRequirements;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use kube::{CustomResource, KubeSchema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A tail sampling gateway: the engines, and what they sample when no policy matches.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "SamplingGateway",
    namespaced,
    status = "SamplingGatewayStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Engines","type":"integer","jsonPath":".status.readyEngines"}"#,
    printcolumn = r#"{"name":"Version","type":"integer","jsonPath":".status.version"}"#,
    printcolumn = r#"{"name":"Traces","type":"number","jsonPath":".spec.baseline.traces"}"#,
    printcolumn = r#"{"name":"Logs","type":"number","jsonPath":".spec.baseline.logs"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SamplingGatewaySpec {
    #[serde(default)]
    pub engine: EngineKind,
    #[serde(default = "two")]
    #[schemars(range(min = 1))]
    pub replicas: i32,
    /// The image with the engine. The operator has a default.
    pub image: Option<String>,
    pub resources: Option<ResourceRequirements>,
    /// Where the engines export what is sampled, as an OTLP/gRPC URL.
    #[schemars(regex(pattern = r#"^https?://[^\s"]+$"#))]
    pub forward_to: String,
    /// Sampling percentages for what no policy matches.
    #[serde(default)]
    pub baseline: Baseline,
    /// How long an engine waits for a trace to finish.
    #[serde(default = "five_seconds")]
    pub decision_wait: String,
    /// Memory of each engine, in MiB. Half of it is for what waits for a decision or for the
    /// backend, and a quarter for what was dropped and can be recovered.
    #[serde(default = "memory_mib")]
    #[schemars(range(min = 256))]
    pub memory_mib: u32,
    /// How long each change runs on one engine first.
    #[serde(default = "ten_seconds")]
    pub trial: String,
    /// The largest share, from 0 to 1, that a change may keep of traces or of log records.
    /// A higher baseline replaces it.
    #[serde(default = "half")]
    #[schemars(range(min = 0.0, max = 1.0))]
    pub max_share: f64,
    /// Where boosts look back. Without it, only in the engines' memory.
    #[serde(default)]
    pub look_back: LookBack,
    /// How long boosts stay after their end.
    #[serde(default = "three_days")]
    pub retention: String,
}

#[derive(Clone, Debug, Default, JsonSchema, Serialize, Deserialize)]
pub struct LookBack {
    /// A Tempo that holds every trace for a while. The collectors have to send them there.
    pub tempo: Option<Tempo>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
pub enum EngineKind {
    #[default]
    Small,
    Arrow,
}

fn two() -> i32 {
    2
}
fn five_seconds() -> String {
    "5s".into()
}
fn ten_seconds() -> String {
    "10s".into()
}
fn three_days() -> String {
    "72h".into()
}
fn memory_mib() -> u32 {
    1024
}
fn half() -> f64 {
    0.5
}

#[derive(Clone, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SamplingGatewayStatus {
    pub observed_generation: Option<i64>,
    /// The version of the policies that all engines run, or are being brought to.
    pub version: Option<u64>,
    pub ready_engines: Option<i32>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Reference {
    pub name: String,
}

/// A lasting sampling policy.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "SamplingPolicy",
    plural = "samplingpolicies",
    namespaced,
    status = "SamplingPolicyStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Decides","type":"string","jsonPath":".spec.decides"}"#,
    printcolumn = r#"{"name":"Percentage","type":"number","jsonPath":".spec.sampling_percentage"}"#,
    printcolumn = r#"{"name":"Applied","type":"string","jsonPath":".status.conditions[?(@.type==\"Applied\")].status"}"#,
    printcolumn = r#"{"name":"Reason","type":"string","jsonPath":".status.conditions[?(@.type==\"Applied\")].reason"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SamplingPolicySpec {
    pub gateway_ref: Reference,
    #[serde(default)]
    pub decides: Decides,
    pub r#match: Match,
    /// Sampling percentage for what matches.
    #[schemars(range(min = 0.0, max = 100.0))]
    pub sampling_percentage: f64,
    /// Why it exists, for whoever finds it later.
    #[serde(default)]
    pub reason: String,
}

impl SamplingPolicySpec {
    pub fn policy(&self, name: &str) -> Policy {
        Policy {
            owner: format!("SamplingPolicy {name}"),
            reason: self.reason.clone(),
            decides: self.decides,
            r#match: self.r#match.clone(),
            sampling_percentage: self.sampling_percentage,
            boost: false,
            level: None,
            targets: Vec::new(),
            expires_at: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SamplingPolicyStatus {
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// What boosts may do. Deleting it also ends the boosts that it allowed.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "SamplingAllowance",
    namespaced,
    category = "hitari",
    printcolumn = r#"{"name":"SamplingGateway","type":"string","jsonPath":".spec.gatewayRef.name"}"#,
    printcolumn = r#"{"name":"Max","type":"string","jsonPath":".spec.duration.max"}"#,
    printcolumn = r#"{"name":"Approval","type":"string","jsonPath":".spec.approval.mode"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct SamplingAllowanceSpec {
    pub gateway_ref: Reference,
    /// What a boost may decide: `traces`, `logs` or both.
    pub decides: Vec<Decides>,
    /// A boost must match one of these services. When empty, it may match any or all.
    #[serde(default)]
    pub services: Vec<String>,
    /// The highest sampling percentage that a boost may ask for.
    #[schemars(range(min = 0.0, max = 100.0))]
    pub max_sampling_percentage: f64,
    /// The most detailed level that a boost may raise a service to, such as `debug`. Without
    /// it, a boost can't raise any.
    pub max_level: Option<Severity>,
    #[serde(default)]
    pub duration: DurationRange,
    /// Whether a boost may bring back what was already dropped.
    #[serde(default)]
    pub look_back: bool,
    /// Whether a boost may go to every engine at once.
    #[serde(default)]
    pub skip_trial: bool,
    /// Boosts of this allowance that may be in force at the same time.
    #[serde(default = "five")]
    pub max_active: u32,
    #[serde(default)]
    pub approval: Approval,
}

#[derive(Clone, Debug, JsonSchema, Serialize, Deserialize)]
#[serde(default)]
pub struct DurationRange {
    pub default: String,
    pub max: String,
}

impl Default for DurationRange {
    fn default() -> Self {
        Self {
            default: "1h".into(),
            max: "4h".into(),
        }
    }
}

#[derive(Clone, Debug, JsonSchema, Serialize, Deserialize)]
#[serde(default)]
pub struct Approval {
    pub mode: ApprovalMode,
    /// A request that nobody decided on in this time is denied.
    pub within: String,
}

impl Default for Approval {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::default(),
            within: "15m".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
pub enum ApprovalMode {
    Automatic,
    /// Someone else must approve it. This is the default, so that nothing is allowed
    /// without review by accident.
    #[default]
    Required,
}

fn five() -> u32 {
    5
}

/// More detail for a while. It only ever raises the sampling percentage. It can't be edited. Deleting it ends it early.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "SamplingBoost",
    namespaced,
    status = "SamplingBoostStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"By","type":"string","jsonPath":".spec.requestedBy"}"#,
    printcolumn = r#"{"name":"Ends","type":"string","jsonPath":".status.expiresAt"}"#,
    printcolumn = r#"{"name":"Matched","type":"integer","jsonPath":".status.matched"}"#,
    printcolumn = r#"{"name":"Message","type":"string","jsonPath":".status.message"}"#
)]
#[serde(rename_all = "camelCase")]
#[x_kube(validation = ("self == oldSelf", "a boost can't be edited, make another one"))]
pub struct SamplingBoostSpec {
    pub allowance_ref: Reference,
    /// Who asks. An admission policy should check it, see the chart.
    pub requested_by: String,
    pub reason: String,
    #[serde(default)]
    pub decides: Decides,
    pub r#match: Match,
    /// Sampling percentage for what matches.
    #[schemars(range(min = 0.0, max = 100.0))]
    pub sampling_percentage: f64,
    /// Also raises the service itself to this level, if it uses `hitari-tracing`. That needs
    /// `match.service`. Only what `match` covers is kept of what this adds.
    pub level: Option<Severity>,
    /// Which parts of the service to raise, such as `shop::checkout`. All when empty.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Such as `90m`. The allowance has a default.
    pub duration: Option<String>,
    /// Also bring back what was already dropped.
    #[serde(default)]
    pub look_back: bool,
    /// Apply it to every engine at once.
    #[serde(default)]
    pub skip_trial: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
pub enum Phase {
    #[default]
    Pending,
    PendingApproval,
    /// It runs on one engine, or is about to.
    Trial,
    Active,
    Ended,
    Denied,
    /// It was undone, or could not start.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SamplingBoostStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub message: String,
    /// What it would have kept of what was dropped before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
    /// It is denied if nobody decided by then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decide_by: Option<Time>,
    /// The only part that an approver writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// Set before it is applied, and never moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Time>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Time>,
    /// The version of the policies that it is part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Recovered>,
    /// What it brought back from Tempo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_tempo: Option<Progress>,
    /// The traces or log records that it matched. An engine that restarts counts anew.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched: Option<u64>,
    /// With `level`, the running instances of the service that were told to raise it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instances: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Decision {
    pub approved: bool,
    pub by: String,
    #[serde(default)]
    pub reason: String,
}
