//! Policies: small independent rules that say which traces and log records to keep.
//!
//! A trace is kept at the highest `samplingPercentage` of the trace policies that match it, or at the
//! baseline when none does. The result does not depend on their order. A log record has
//! a share of its own in the same way, and is kept at the higher of that and its trace's.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, Span};
use serde::{Deserialize, Serialize};

use crate::setting;
use hitari_tracing::EXTRA;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicySet {
    #[serde(default)]
    pub baseline: Baseline,
    #[serde(default)]
    pub policies: BTreeMap<String, Policy>,
}

/// Sampling percentages for the traces and log records that no policy matches.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Baseline {
    pub traces: f64,
    pub logs: f64,
}

impl Default for Baseline {
    /// Logs are all kept until someone decides otherwise, because services have usually
    /// chosen their log level already.
    fn default() -> Self {
        Self {
            traces: 5.0,
            logs: 100.0,
        }
    }
}

impl Baseline {
    /// From `BASELINE_TRACES` and `BASELINE_LOGS`.
    pub fn from_env() -> anyhow::Result<Self> {
        let default = Self::default();
        Ok(Self {
            traces: setting("BASELINE_TRACES", default.traces)?,
            logs: setting("BASELINE_LOGS", default.logs)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Decides {
    /// Whole traces. Their log records are kept with them.
    #[default]
    Traces,
    /// Single log records.
    Logs,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    /// Who asked for it and why, for whoever finds it later.
    pub owner: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub decides: Decides,
    pub r#match: Match,
    /// Sampling percentage for what matches.
    pub sampling_percentage: f64,
    /// It can only raise a share, over the other policies and the baseline. Without it, a
    /// policy that matches also replaces the baseline with a lower share.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub boost: bool,
    /// Raises the services that match to this level, if they use `hitari-tracing`. It needs
    /// `boost`, `match.service` and `expiresAt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<Severity>,
    /// Which parts of the service to raise, such as `shop::checkout`. All when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// Unix seconds. The policy stops matching at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Every condition must hold. For a trace, the conditions about spans must hold on one
/// same span, and those about log records on one same record. `service` and `attributes`
/// are about both, and `minDurationMs` is about the whole trace.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Match {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_duration_ms: Option<u64>,
    /// This severity or a worse one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_severity: Option<Severity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_contains: Option<String>,
}

/// The values are the lowest OpenTelemetry severity numbers of each.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Trace = 1,
    Debug = 5,
    Info = 9,
    Warn = 13,
    Error = 17,
    Fatal = 21,
}

/// What a boost asks of a service itself.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Raise<'a> {
    pub level: Severity,
    pub targets: &'a [String],
    pub expires_at: u64,
}

/// How much is kept of something, and why.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Share<'a> {
    pub percentage: f64,
    /// The policy that set the percentage, or `None` for the baseline.
    pub policy: Option<&'a str>,
}

impl PolicySet {
    pub fn validate(&self) -> Result<(), String> {
        check_percentage("baseline.traces", self.baseline.traces)?;
        check_percentage("baseline.logs", self.baseline.logs)?;
        for (id, policy) in &self.policies {
            policy
                .validate()
                .map_err(|error| format!("{id}: {error}"))?;
        }
        Ok(())
    }

    /// The share of the trace that these spans and log records belong to.
    pub fn trace_share<'a>(
        &self,
        spans: &[ResourceSpans],
        logs: impl Iterator<Item = &'a ResourceLogs> + Clone,
        now: u64,
    ) -> Share<'_> {
        self.share(Decides::Traces, now, false, |m| {
            m.matches_trace(spans, logs.clone())
        })
    }

    /// A log record's own share, without regard to its trace. One that is only there because
    /// of a boost has none, except by a boost, so raising a service's level for one customer
    /// doesn't also keep what it logs about the others.
    pub fn log_share(
        &self,
        resource: Option<&Resource>,
        record: &LogRecord,
        now: u64,
    ) -> Share<'_> {
        let is_extra = record.attributes.iter().any(|a| a.key == EXTRA);
        self.share(Decides::Logs, now, is_extra, |m| {
            m.is_service(resource) && m.matches_record(record)
        })
    }

    /// What boosts ask of a service itself.
    pub fn raises(&self, service: &str, now: u64) -> Vec<Raise<'_>> {
        let policies = self.policies.values();
        policies
            .filter(|policy| policy.r#match.service.as_deref() == Some(service))
            .filter_map(|policy| {
                Some(Raise {
                    level: policy.level?,
                    targets: &policy.targets,
                    expires_at: policy.expires_at.filter(|at| now < *at)?,
                })
            })
            .collect()
    }

    fn share(
        &self,
        decides: Decides,
        now: u64,
        only_boosts: bool,
        matches: impl Fn(&Match) -> bool,
    ) -> Share<'_> {
        let highest = |boost: bool| {
            self.policies
                .iter()
                .filter(|(_, policy)| policy.boost == boost && policy.decides == decides)
                .filter(|(_, policy)| !policy.is_over(now))
                .filter(|(_, policy)| matches(&policy.r#match))
                .map(|(id, policy)| Share {
                    percentage: policy.sampling_percentage,
                    policy: Some(id),
                })
                .max_by(|a, b| a.percentage.total_cmp(&b.percentage))
        };
        let lasting = if only_boosts { None } else { highest(false) };
        let share = lasting.unwrap_or(Share {
            percentage: match decides {
                _ if only_boosts => 0.0,
                Decides::Traces => self.baseline.traces,
                Decides::Logs => self.baseline.logs,
            },
            policy: None,
        });
        match highest(true) {
            Some(boost) if boost.percentage > share.percentage => boost,
            _ => share,
        }
    }
}

impl Policy {
    pub fn is_over(&self, now: u64) -> bool {
        self.expires_at.is_some_and(|at| at <= now)
    }

    pub fn validate(&self) -> Result<(), String> {
        check_percentage("samplingPercentage", self.sampling_percentage)?;
        let m = &self.r#match;
        if *m == Match::default() {
            return Err("it matches everything, use the baseline instead".into());
        }
        if self.decides == Decides::Logs
            && (m.span_name.is_some() || m.error.is_some() || m.min_duration_ms.is_some())
        {
            return Err("it decides logs, so it can't match on spans".into());
        }
        if self.level.is_some() && !(self.boost && m.service.is_some() && self.expires_at.is_some())
        {
            return Err("only a boost for one service, with an end, can raise a level".into());
        }
        if self.level.is_none() && !self.targets.is_empty() {
            return Err("targets are of no use without a level".into());
        }
        Ok(())
    }
}

fn check_percentage(name: &str, value: f64) -> Result<(), String> {
    if (0.0..=100.0).contains(&value) {
        Ok(())
    } else {
        Err(format!("{name}: {value} is not a percentage"))
    }
}

impl Match {
    fn matches_trace<'a>(
        &self,
        trace: &[ResourceSpans],
        mut logs: impl Iterator<Item = &'a ResourceLogs>,
    ) -> bool {
        if let Some(min) = self.min_duration_ms
            && duration_ns(trace) < min.saturating_mul(1_000_000)
        {
            return false;
        }
        let about_records = self.min_severity.is_some() || self.body_contains.is_some();
        let about_spans = self.span_name.is_some() || self.error.is_some();
        (about_records && !about_spans
            || trace.iter().any(|group| {
                self.is_service(group.resource.as_ref())
                    && spans(group).any(|span| self.matches_span(span))
            }))
            && (!about_records
                || logs.any(|group| {
                    self.is_service(group.resource.as_ref())
                        && records(group).any(|record| self.matches_record(record))
                }))
    }

    fn is_service(&self, resource: Option<&Resource>) -> bool {
        self.service.is_none()
            || self.service
                == resource.and_then(|resource| find(&resource.attributes, "service.name"))
    }

    fn matches_span(&self, span: &Span) -> bool {
        // OTLP status code 2 is ERROR.
        let is_error = span.status.as_ref().is_some_and(|status| status.code == 2);
        self.span_name
            .as_ref()
            .is_none_or(|name| *name == span.name)
            && self.error.is_none_or(|error| error == is_error)
            && self.has_attributes(&span.attributes)
    }

    fn matches_record(&self, record: &LogRecord) -> bool {
        self.min_severity
            .is_none_or(|severity| severity_number(record) >= severity as i32)
            && self.body_contains.as_ref().is_none_or(|text| {
                let body = record.body.as_ref().and_then(to_text);
                body.is_some_and(|body| body.contains(text))
            })
            && self.has_attributes(&record.attributes)
    }

    fn has_attributes(&self, attributes: &[KeyValue]) -> bool {
        self.attributes
            .iter()
            .all(|(key, value)| find(attributes, key).as_ref() == Some(value))
    }
}

/// Some senders set only the text.
fn severity_number(record: &LogRecord) -> i32 {
    if record.severity_number != 0 {
        return record.severity_number;
    }
    let severity = match record.severity_text.to_ascii_lowercase().as_str() {
        "trace" => Severity::Trace,
        "debug" => Severity::Debug,
        "info" | "information" => Severity::Info,
        "warn" | "warning" => Severity::Warn,
        "error" => Severity::Error,
        "fatal" | "critical" => Severity::Fatal,
        _ => return 0,
    };
    severity as i32
}

pub fn records(group: &ResourceLogs) -> impl Iterator<Item = &LogRecord> {
    group.scope_logs.iter().flat_map(|scope| &scope.log_records)
}

pub fn spans(group: &ResourceSpans) -> impl Iterator<Item = &Span> {
    group.scope_spans.iter().flat_map(|scope| &scope.spans)
}

fn duration_ns(trace: &[ResourceSpans]) -> u64 {
    let all = || trace.iter().flat_map(spans);
    let start = all()
        .map(|span| span.start_time_unix_nano)
        .min()
        .unwrap_or(0);
    let end = all().map(|span| span.end_time_unix_nano).max().unwrap_or(0);
    end.saturating_sub(start)
}

fn find(attributes: &[KeyValue], key: &str) -> Option<String> {
    let attribute = attributes.iter().find(|attribute| attribute.key == key)?;
    to_text(attribute.value.as_ref()?)
}

fn to_text(value: &AnyValue) -> Option<String> {
    Some(match value.value.as_ref()? {
        any_value::Value::StringValue(text) => text.clone(),
        any_value::Value::BoolValue(flag) => flag.to_string(),
        any_value::Value::IntValue(number) => number.to_string(),
        any_value::Value::DoubleValue(number) => number.to_string(),
        _ => return None,
    })
}

// OpenTelemetry's consistent probability sampling: something is kept when its 56 random
// bits, for a trace the low bits of its ID, reach a threshold. Every engine reaches the
// same decision for the same trace and policy, and the recorded threshold tells later
// stages how many a kept one stands for.
// https://opentelemetry.io/docs/specs/otel/trace/tracestate-probability-sampling/

const RANGE: u64 = 1 << 56;
/// What the collector's probabilistic sampler calls them on log records.
const THRESHOLD: &str = "sampling.threshold";
const RANDOMNESS: &str = "sampling.randomness";

pub fn is_sampled(trace_id: &[u8; 16], percentage: f64) -> bool {
    trace_randomness(trace_id) >= rejection_threshold(percentage)
}

fn trace_randomness(trace_id: &[u8; 16]) -> u64 {
    trace_id[9..]
        .iter()
        .fold(0, |bits, byte| bits << 8 | u64::from(*byte))
}

fn rejection_threshold(percentage: f64) -> u64 {
    ((1.0 - percentage / 100.0) * RANGE as f64) as u64
}

fn threshold_digits(percentage: f64) -> String {
    let digits = format!("{:014x}", rejection_threshold(percentage));
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() { "0" } else { digits }.to_owned()
}

pub fn trace_state(percentage: f64) -> String {
    format!("ot=th:{}", threshold_digits(percentage))
}

/// Like [`is_sampled`], for a log record. A kept one gets its threshold. One without a
/// trace gets its own random bits, so that a later decision about it agrees with this one.
pub fn sample_record(record: &mut LogRecord, percentage: f64) -> bool {
    if percentage <= 0.0 || percentage >= 100.0 {
        return percentage > 0.0;
    }
    let recorded = find(&record.attributes, RANDOMNESS);
    let recorded = recorded.and_then(|digits| u64::from_str_radix(&digits, 16).ok());
    let trace_id = <[u8; 16]>::try_from(&*record.trace_id).ok();
    let randomness = recorded
        .or_else(|| trace_id.filter(is_valid).map(|id| trace_randomness(&id)))
        .unwrap_or_else(|| {
            let drawn = rand::random_range(0..RANGE);
            set(record, RANDOMNESS, format!("{drawn:014x}"));
            drawn
        });
    let sampled = randomness >= rejection_threshold(percentage);
    if sampled {
        set(record, THRESHOLD, threshold_digits(percentage));
    }
    sampled
}

pub fn is_valid(trace_id: &[u8; 16]) -> bool {
    *trace_id != [0; 16]
}

fn set(record: &mut LogRecord, key: &str, value: String) {
    record.attributes.retain(|attribute| attribute.key != key);
    record.attributes.push(KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value)),
        }),
        ..Default::default()
    });
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::logs::v1::ScopeLogs;
    use opentelemetry_proto::tonic::trace::v1::{ScopeSpans, Status};

    fn trace(name: &str, code: i32) -> Vec<ResourceSpans> {
        let span = Span {
            name: name.into(),
            status: Some(Status {
                code,
                ..Default::default()
            }),
            end_time_unix_nano: 5_000_000,
            ..Default::default()
        };
        vec![ResourceSpans {
            scope_spans: vec![ScopeSpans {
                spans: vec![span],
                ..Default::default()
            }],
            ..Default::default()
        }]
    }

    fn set(json: &str) -> PolicySet {
        serde_json::from_str(json).unwrap()
    }

    fn record(severity_text: &str, body: &str) -> LogRecord {
        LogRecord {
            severity_text: severity_text.into(),
            body: Some(AnyValue {
                value: Some(any_value::Value::StringValue(body.into())),
            }),
            ..Default::default()
        }
    }

    fn logs(record: LogRecord) -> [ResourceLogs; 1] {
        [ResourceLogs {
            scope_logs: vec![ScopeLogs {
                log_records: vec![record],
                ..Default::default()
            }],
            ..Default::default()
        }]
    }

    #[test]
    fn the_highest_matching_keep_wins_and_the_baseline_is_the_fallback() {
        let set = set(r#"{"policies": {
            "health": {"owner": "a", "match": {"spanName": "health"}, "samplingPercentage": 0},
            "errors": {"owner": "a", "match": {"error": true}, "samplingPercentage": 100}}}"#);
        let policy = |name, code| set.trace_share(&trace(name, code), [].iter(), 0).policy;
        assert_eq!(policy("health", 2), Some("errors"));
        assert_eq!(policy("health", 1), Some("health"));
        assert_eq!(policy("other", 1), None);
    }

    #[test]
    fn a_boost_never_lowers_a_share() {
        for (keep, expected) in [(0.0, 5.0), (50.0, 50.0)] {
            let json = serde_json::json!({"baseline": {"traces": 5}, "policies": {
                "x": {"owner": "a", "match": {"spanName": "x"}, "samplingPercentage": keep, "boost": true},
                "y": {"owner": "a", "match": {"spanName": "y"}, "samplingPercentage": 90},
                "z": {"owner": "a", "match": {"spanName": "y"}, "samplingPercentage": keep, "boost": true}}});
            let set = set(&json.to_string());
            let share = |name| set.trace_share(&trace(name, 0), [].iter(), 0).percentage;
            assert_eq!(share("x"), expected);
            assert_eq!(share("y"), 90.0);
        }
    }

    #[test]
    fn what_a_boost_adds_is_only_kept_by_a_boost() {
        let set = set(r#"{"policies": {
            "all": {"owner": "a", "decides": "logs", "match": {"minSeverity": "trace"},
                "samplingPercentage": 100},
            "42": {"owner": "a", "decides": "logs", "match": {"bodyContains": "42"},
                "samplingPercentage": 100, "boost": true}}}"#);
        let record = |body| {
            let mut record = record("debug", body);
            let usual = set.log_share(None, &record, 0).percentage;
            record.attributes.push(KeyValue {
                key: EXTRA.into(),
                ..Default::default()
            });
            (usual, set.log_share(None, &record, 0).percentage)
        };
        assert_eq!(record("customer 42"), (100.0, 100.0));
        assert_eq!(record("customer 43"), (100.0, 0.0));
    }

    #[test]
    fn only_a_boost_for_a_service_and_with_an_end_raises_a_level() {
        let set = |changes: serde_json::Value| {
            let mut boost = serde_json::json!({"owner": "a", "match": {"service": "shop"},
                "samplingPercentage": 100, "boost": true, "level": "debug", "expiresAt": 10});
            for (key, value) in changes.as_object().unwrap() {
                boost[key] = value.clone();
            }
            let set = serde_json::json!({ "policies": { "loud": boost } });
            serde_json::from_value::<PolicySet>(set).unwrap()
        };
        let good = set(serde_json::json!({}));
        assert_eq!(good.validate(), Ok(()));
        assert_eq!(good.raises("shop", 9).len(), 1);
        assert_eq!(good.raises("shop", 10), []);
        assert_eq!(good.raises("stock", 9), []);
        for changes in [
            serde_json::json!({"boost": false}),
            serde_json::json!({"expiresAt": null}),
            serde_json::json!({"match": {"error": true}}),
            serde_json::json!({"level": null, "targets": ["shop"]}),
        ] {
            assert!(set(changes).validate().is_err());
        }
    }

    #[test]
    fn an_expired_policy_stops_matching() {
        let set = set(r#"{"baseline": {"traces": 0}, "policies": {
            "x": {"owner": "a", "match": {"spanName": "x"}, "samplingPercentage": 100, "expiresAt": 10}}}"#);
        let share = |now| set.trace_share(&trace("x", 0), [].iter(), now).percentage;
        assert_eq!((share(9), share(10)), (100.0, 0.0));
    }

    #[test]
    fn a_log_policy_decides_single_records() {
        let set = set(r#"{"baseline": {"logs": 10}, "policies": {
            "noise": {"owner": "a", "decides": "logs", "match": {"bodyContains": "tick"}, "samplingPercentage": 0},
            "warnings": {"owner": "a", "decides": "logs", "match": {"minSeverity": "warn"}, "samplingPercentage": 100}}}"#);
        let policy = |severity, body| set.log_share(None, &record(severity, body), 0).policy;
        assert_eq!(policy("INFO", "a tick"), Some("noise"));
        assert_eq!(policy("ERROR", "a tick"), Some("warnings"));
        assert_eq!(policy("info", "other"), None);
        assert_eq!(set.trace_share(&trace("x", 0), [].iter(), 0).policy, None);
    }

    #[test]
    fn a_trace_policy_can_match_a_log_record() {
        let set = set(r#"{"policies": {
            "x": {"owner": "a", "match": {"spanName": "x", "minSeverity": "error"}, "samplingPercentage": 100}}}"#);
        let policy = |name, severity| {
            let logs = logs(record(severity, ""));
            set.trace_share(&trace(name, 0), logs.iter(), 0).policy
        };
        assert_eq!(policy("x", "error"), Some("x"));
        assert_eq!(policy("x", "info"), None);
        assert_eq!(policy("y", "error"), None);
    }

    #[test]
    fn the_trace_state_follows_the_specification() {
        assert_eq!(trace_state(100.0), "ot=th:0");
        assert_eq!(trace_state(50.0), "ot=th:8");
        assert_eq!(trace_state(25.0), "ot=th:c");
    }

    #[test]
    fn a_record_without_a_trace_gets_the_same_answer_each_time() {
        let mut kept = 0;
        for _ in 0..2_000 {
            let mut record = record("info", "");
            let first = sample_record(&mut record, 25.0);
            assert_eq!(sample_record(&mut record, 25.0), first);
            kept += u32::from(first);
            assert_eq!(find(&record.attributes, THRESHOLD).is_some(), first);
            assert!(!first || sample_record(&mut record, 50.0));
        }
        assert!((350..650).contains(&kept), "{kept} of 2000 at 25%");
    }

    #[test]
    fn policies_that_make_no_sense_are_refused() {
        let everything =
            r#"{"policies": {"x": {"owner": "a", "match": {}, "samplingPercentage": 1}}}"#;
        assert!(set(everything).validate().is_err());
        let spans = r#"{"policies": {
            "x": {"owner": "a", "decides": "logs", "match": {"error": true}, "samplingPercentage": 1}}}"#;
        assert!(set(spans).validate().is_err());
    }

    /// A larger share keeps all that a smaller one keeps, so that raising a share only adds
    /// traces, and services that sample at different shares still keep whole ones.
    #[test]
    fn a_larger_share_rejects_no_more() {
        let share = |step: u64| step as f64 / 1000.0;
        assert_eq!(rejection_threshold(share(0)), RANGE);
        assert_eq!(rejection_threshold(share(100_000)), 0);
        for step in 0..100_000 {
            let (smaller, larger) = (share(step), share(step + 1));
            assert!(rejection_threshold(larger) < rejection_threshold(smaller));
        }
    }
}
