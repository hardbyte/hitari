//! The resources, which are also the API reference.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::{CustomResource, KubeSchema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The level of a service's logs and spans, from the most detailed.
#[derive(Clone, Copy, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    /// Nothing at all.
    Off,
}

impl From<Level> for hitari_core::Level {
    fn from(level: Level) -> Self {
        match level {
            Level::Trace => Self::Trace,
            Level::Debug => Self::Debug,
            Level::Info => Self::Info,
            Level::Warn => Self::Warn,
            Level::Error => Self::Error,
            Level::Off => Self::Off,
        }
    }
}

/// Other levels for the logs and spans of one service in this namespace, for a while. It can't be edited. Deleting it ends it early.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "TelemetryOverride",
    namespaced,
    status = "TelemetryOverrideStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Service","type":"string","jsonPath":".spec.service"}"#,
    printcolumn = r#"{"name":"Level","type":"string","jsonPath":".spec.level"}"#,
    printcolumn = r#"{"name":"When","type":"string","jsonPath":".spec.when"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"By","type":"string","jsonPath":".spec.requestedBy"}"#,
    printcolumn = r#"{"name":"Ends","type":"string","jsonPath":".status.expiresAt"}"#,
    printcolumn = r#"{"name":"Message","type":"string","jsonPath":".status.message"}"#
)]
#[serde(rename_all = "camelCase")]
#[x_kube(validation = ("self == oldSelf", "an override can't be edited, make another one"))]
pub struct TelemetryOverrideSpec {
    /// The TelemetryOverridePolicy that permits it.
    #[serde(default)]
    pub policy_ref: Reference,
    /// Who asks. The chart's admission policy checks it.
    #[schemars(length(min = 1, max = 253))]
    pub requested_by: String,
    /// Why, for whoever finds it later. It may be left out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[schemars(length(max = 1000))]
    pub reason: String,
    /// What the service calls itself, which is best its `service.name`.
    #[schemars(length(min = 1, max = 253))]
    pub service: String,
    /// The levels to go to, more or less detailed than usual, in the syntax of `RUST_LOG`. `debug`
    /// is for all modules, and `shop::prices=trace,sqlx=off` for those that it names. Each name is
    /// the start of a target, and the longest that fits decides. The others keep their usual level.
    /// So do the libraries that carry the telemetry itself, such as `h2`, unless they are named,
    /// because they log more with each export. Lowering a level holds back log records, but never
    /// the usual spans.
    #[schemars(length(min = 1, max = 2000))]
    pub level: String,
    /// Only for records for which this expression in CEL holds, such as
    /// `customer.id == "42" && !has(cache.hit)`. A name is an attribute: a field of the record, or
    /// of a span around it that started after the override. `attributes["x-tenant"]` is for names
    /// that CEL can't write, and `target` is the module. It can use `&&`, `||`, `!`, `==`, `!=`,
    /// `<`, `<=`, `>`, `>=`, `in`, `has`, `startsWith`, `endsWith` and `contains`. As in CEL, a
    /// comparison with an attribute that isn't there is neither true nor false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 2000))]
    pub when: Option<String>,
    /// Such as `90m`. The policy has a default.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 40))]
    pub duration: Option<String>,
    /// What only a later version knows. It may narrow the override, so it is denied.
    #[serde(flatten, skip_serializing)]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Reference {
    pub name: String,
}

impl Default for Reference {
    fn default() -> Self {
        Self {
            name: "default".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
pub enum Phase {
    /// It was not looked at yet, or waits until others of the same person end.
    #[default]
    Pending,
    PendingApproval,
    Active,
    Ended,
    Denied,
}

#[derive(Clone, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOverrideStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub message: String,
    /// While it is pending: it is denied at this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_until: Option<Time>,
    /// The only part that an approver writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    /// Set when it becomes active, and never moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Time>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Time>,
    /// The running instances of the service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instances: Option<u32>,
    /// Those that confirmed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed: Option<u32>,
    /// Those whose library can't follow it, such as an old one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<u32>,
    /// Why an instance refused it, or can only follow a part of it. The message says it too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The log records that it added, over all instances. One that goes to several outputs,
    /// such as the console and OpenTelemetry, counts once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added: Option<u64>,
    /// The same for spans.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spans: Option<u64>,
    /// The usual log records that it held back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removed: Option<u64>,
    /// The log records and spans that it did not add, because they were over the limit of their
    /// instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Decision {
    pub approved: bool,
    pub by: String,
    #[serde(default)]
    pub reason: String,
}

/// What overrides in this namespace may do. Deleting it, or making it stricter, also ends the overrides that it allowed.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "TelemetryOverridePolicy",
    namespaced,
    status = "TelemetryOverridePolicyStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Max level","type":"string","jsonPath":".spec.maxLevel"}"#,
    printcolumn = r#"{"name":"Max duration","type":"string","jsonPath":".spec.duration.max"}"#,
    printcolumn = r#"{"name":"Approval","type":"string","jsonPath":".spec.approval.mode"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOverridePolicySpec {
    /// The services that an override may change. All in this namespace when empty.
    #[serde(default)]
    pub services: Vec<String>,
    /// The most detailed level.
    #[serde(default = "trace")]
    pub max_level: Level,
    /// The least detailed level. With `error`, nobody can hide errors.
    #[serde(default = "off")]
    pub min_level: Level,
    /// Modules that an override leaves alone, such as one that logs credentials. Each is the start
    /// of a target.
    #[serde(default)]
    #[schemars(length(max = 200), inner(length(min = 1, max = 253)))]
    pub except: Vec<String>,
    /// How long an override lasts.
    #[serde(default)]
    pub duration: DurationRange,
    /// The overrides that one person can have in force at the same time. More wait.
    #[serde(default = "five")]
    #[schemars(range(min = 1))]
    pub max_active_each: u32,
    /// Whether someone else must approve an override.
    #[serde(default)]
    pub approval: Approval,
    /// What only a later version knows. It may forbid something, so it allows nothing.
    #[serde(flatten, skip_serializing)]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct TelemetryOverridePolicyStatus {
    /// The services that ask for levels, of those that this policy allows. At most 200.
    #[serde(default)]
    pub services: Vec<Service>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Service {
    pub name: String,
    /// Those that are running.
    pub instances: u32,
    /// Its levels without overrides, as one of its instances says.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usual: String,
}

fn trace() -> Level {
    Level::Trace
}

fn off() -> Level {
    Level::Off
}

fn five() -> u32 {
    5
}

#[derive(Clone, Debug, JsonSchema, Serialize, Deserialize)]
#[serde(default)]
pub struct DurationRange {
    /// For an override that doesn't say how long.
    pub default: String,
    /// At most `7d`.
    pub max: String,
}

impl Default for DurationRange {
    fn default() -> Self {
        Self {
            default: "30m".into(),
            max: "8h".into(),
        }
    }
}

#[derive(Clone, Debug, JsonSchema, Serialize, Deserialize)]
#[serde(default)]
pub struct Approval {
    pub mode: ApprovalMode,
    /// A request that still waits after this time is denied.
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
    /// Nobody has to.
    #[default]
    Automatic,
    /// Someone else must approve it.
    Required,
}
