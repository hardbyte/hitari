//! The resources, which are also the API reference.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::{CustomResource, KubeSchema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A level of logs or traces, from the most detailed.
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

/// Other levels for the logs, the traces or both of one service in this namespace, for a while. It can't be edited, but `endedBy` ends it early. Deleting it does too, without a record.
#[derive(Clone, Debug, CustomResource, KubeSchema, Serialize, Deserialize)]
#[kube(
    group = "hitari.dev",
    version = "v1alpha1",
    kind = "TelemetryOverride",
    namespaced,
    status = "TelemetryOverrideStatus",
    category = "hitari",
    printcolumn = r#"{"name":"Service","type":"string","jsonPath":".spec.service"}"#,
    printcolumn = r#"{"name":"Logs","type":"string","jsonPath":".spec.logs"}"#,
    printcolumn = r#"{"name":"Traces","type":"string","jsonPath":".spec.traces"}"#,
    printcolumn = r#"{"name":"When","type":"string","jsonPath":".spec.when"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"By","type":"string","jsonPath":".spec.requestedBy"}"#,
    printcolumn = r#"{"name":"Ends","type":"string","jsonPath":".status.expiresAt"}"#,
    printcolumn = r#"{"name":"Message","type":"string","jsonPath":".status.message"}"#
)]
#[serde(rename_all = "camelCase")]
#[x_kube(validation = (
    "self.policyRef == oldSelf.policyRef && self.requestedBy == oldSelf.requestedBy \
     && self.service == oldSelf.service \
     && has(self.reason) == has(oldSelf.reason) \
     && (!has(self.reason) || self.reason == oldSelf.reason) \
     && has(self.logs) == has(oldSelf.logs) \
     && (!has(self.logs) || self.logs == oldSelf.logs) \
     && has(self.traces) == has(oldSelf.traces) \
     && (!has(self.traces) || self.traces == oldSelf.traces) \
     && has(self.when) == has(oldSelf.when) \
     && (!has(self.when) || self.when == oldSelf.when) \
     && has(self.duration) == has(oldSelf.duration) \
     && (!has(self.duration) || self.duration == oldSelf.duration) \
     && (!has(oldSelf.endedBy) || has(self.endedBy) && self.endedBy == oldSelf.endedBy)",
    "an override can't be edited, make another one"
))]
#[x_kube(validation = ("has(self.logs) || has(self.traces)", "say which levels logs or traces go to"))]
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
    /// The levels for logs to go to, more or less detailed than usual, in the syntax of `RUST_LOG`.
    /// `debug` is for all modules, and `shop::prices=trace,sqlx=off` for those that it names. Each
    /// name is the start of a target, and the longest that fits decides. The others keep their usual
    /// level. So do the libraries that carry the telemetry itself, such as `h2`, unless they are
    /// named, because they log more with each export. This never changes traces. Without it, logs
    /// stay as they usually are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 2000))]
    pub logs: Option<String>,
    /// The same for traces: which spans are made, and which events are put on them. This never
    /// changes logs. When a usual span is held back, those in it belong to the span around it. If
    /// none is around it, the trace falls apart there, also for the services that it calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 2000))]
    pub traces: Option<String>,
    /// Only for the records and spans for which this expression in CEL holds, such as
    /// `customer.id == "42" && !has(cache.hit)`. A name is an attribute: a field of the record, or
    /// of a span around it that started after the override. A span is only judged by those around it. `attributes["x-tenant"]` is for names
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
    /// Who ends it before its time. Setting this ends it, and is the only change that can be made.
    /// The chart's admission policy checks the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 253))]
    pub ended_by: Option<String>,
    /// What only a later version knows. It may narrow the override, so it is denied.
    #[serde(flatten, skip_serializing)]
    #[schemars(skip)]
    pub unknown: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, JsonSchema, Serialize, Deserialize)]
pub struct Reference {
    #[schemars(length(min = 1, max = 253))]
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
    /// While it is pending. It is denied at this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_until: Option<Time>,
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
    pub logs_added: Option<u64>,
    /// The usual log records that it held back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logs_removed: Option<u64>,
    /// The spans that it added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spans_added: Option<u64>,
    /// The usual spans that it held back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spans_removed: Option<u64>,
    /// The log records, spans and events on spans that it did not add, because they were over the
    /// limit of their instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u64>,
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
    printcolumn = r#"{"name":"Max duration","type":"string","jsonPath":".spec.duration.max"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOverridePolicySpec {
    /// The services that an override may change. All in this namespace when empty.
    #[serde(default)]
    pub services: Vec<String>,
    /// The most detailed level, for logs and for traces.
    #[serde(default = "trace")]
    pub max_level: Level,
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
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub name: String,
    /// Those that are running.
    pub instances: u32,
    /// The levels of its logs without overrides, as one of its instances says. It is missing when
    /// it has no logs that Hītari can change.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usual_logs: String,
    /// The same for its traces.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usual_traces: String,
}

fn trace() -> Level {
    Level::Trace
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
