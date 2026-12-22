//! Policies: small independent rules that say which finished traces to keep.
//!
//! A trace is kept at the highest `keep` of the policies that match it, or at the
//! set's `baseline` when none does. The result does not depend on their order.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, Span};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicySet {
    /// Percentage of the traces that no policy matches.
    pub baseline: f64,
    #[serde(default)]
    pub policies: BTreeMap<String, Policy>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Who asked for it and why, for whoever finds it later.
    pub owner: String,
    #[serde(default)]
    pub reason: String,
    pub r#match: Match,
    /// Percentage of matching traces to keep.
    pub keep: f64,
    /// Unix seconds. The policy stops matching at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Every condition must hold. The span conditions must hold on one same span;
/// `min_duration_ms` is about the whole trace.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Match {
    pub service: Option<String>,
    pub span_name: Option<String>,
    pub error: Option<bool>,
    pub attributes: BTreeMap<String, String>,
    pub min_duration_ms: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct Decision<'a> {
    pub keep: bool,
    pub percentage: f64,
    /// The policy that set the percentage, or `None` for the baseline.
    pub policy: Option<&'a str>,
}

impl PolicySet {
    /// Keeps `baseline` percent of all traces.
    pub fn keep_only(baseline: f64) -> Self {
        Self {
            baseline,
            policies: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        check_percentage("baseline", self.baseline)?;
        for (id, policy) in &self.policies {
            check_percentage(id, policy.keep)?;
            let m = &policy.r#match;
            if m.service.is_none()
                && m.span_name.is_none()
                && m.error.is_none()
                && m.attributes.is_empty()
                && m.min_duration_ms.is_none()
            {
                return Err(format!("{id}: matches every trace, use `baseline` instead"));
            }
        }
        Ok(())
    }

    pub fn decide(&self, trace_id: &[u8], trace: &[ResourceSpans], now: u64) -> Decision<'_> {
        let (percentage, policy) = self
            .policies
            .iter()
            .filter(|(_, policy)| policy.expires_at.is_none_or(|at| now < at))
            .filter(|(_, policy)| policy.r#match.matches(trace))
            .map(|(id, policy)| (policy.keep, Some(id.as_str())))
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap_or((self.baseline, None));
        Decision {
            keep: randomness(trace_id) >= rejection_threshold(percentage),
            percentage,
            policy,
        }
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
    fn matches(&self, trace: &[ResourceSpans]) -> bool {
        if let Some(min) = self.min_duration_ms
            && duration_ns(trace) < min * 1_000_000
        {
            return false;
        }
        trace.iter().any(|group| {
            let service = group
                .resource
                .as_ref()
                .and_then(|resource| find(&resource.attributes, "service.name"));
            if self.service.is_some() && service != self.service {
                return false;
            }
            spans(group).any(|span| self.matches_span(span))
        })
    }

    fn matches_span(&self, span: &Span) -> bool {
        // OTLP status code 2 is ERROR.
        let is_error = span.status.as_ref().is_some_and(|status| status.code == 2);
        self.span_name
            .as_ref()
            .is_none_or(|name| *name == span.name)
            && self.error.is_none_or(|error| error == is_error)
            && self
                .attributes
                .iter()
                .all(|(key, value)| find(&span.attributes, key).as_ref() == Some(value))
    }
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
    let value = attributes.iter().find(|attribute| attribute.key == key)?;
    Some(match value.value.as_ref()?.value.as_ref()? {
        any_value::Value::StringValue(text) => text.clone(),
        any_value::Value::BoolValue(flag) => flag.to_string(),
        any_value::Value::IntValue(number) => number.to_string(),
        any_value::Value::DoubleValue(number) => number.to_string(),
        _ => return None,
    })
}

// OpenTelemetry's consistent probability sampling: a trace is kept when the low 56
// bits of its ID reach a threshold. Every engine reaches the same decision for the
// same trace and policy, and `ot=th:` in the trace state tells later stages how many
// traces a kept one stands for.
// https://opentelemetry.io/docs/specs/otel/trace/tracestate-probability-sampling/

const RANGE: u64 = 1 << 56;

fn randomness(trace_id: &[u8]) -> u64 {
    trace_id
        .iter()
        .skip(9)
        .fold(0, |bits, byte| bits << 8 | u64::from(*byte))
}

fn rejection_threshold(percentage: f64) -> u64 {
    ((1.0 - percentage / 100.0) * RANGE as f64) as u64
}

pub fn trace_state(percentage: f64) -> String {
    let digits = format!("{:014x}", rejection_threshold(percentage));
    let digits = digits.trim_end_matches('0');
    format!("ot=th:{}", if digits.is_empty() { "0" } else { digits })
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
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

    const ID: [u8; 16] = [7; 16];

    #[test]
    fn the_highest_matching_keep_wins_and_the_baseline_is_the_fallback() {
        let set = set(r#"{"baseline": 0, "policies": {
            "health": {"owner": "a", "match": {"span_name": "health"}, "keep": 0},
            "errors": {"owner": "a", "match": {"error": true}, "keep": 100}}}"#);
        assert_eq!(
            set.decide(&ID, &trace("health", 2), 0).policy,
            Some("errors")
        );
        assert_eq!(
            set.decide(&ID, &trace("health", 1), 0).policy,
            Some("health")
        );
        assert_eq!(set.decide(&ID, &trace("other", 1), 0).policy, None);
    }

    #[test]
    fn an_expired_policy_stops_matching() {
        let set = set(r#"{"baseline": 0, "policies": {
            "x": {"owner": "a", "match": {"span_name": "x"}, "keep": 100, "expires_at": 10}}}"#);
        assert!(set.decide(&ID, &trace("x", 0), 9).keep);
        assert!(!set.decide(&ID, &trace("x", 0), 10).keep);
    }

    #[test]
    fn the_trace_state_follows_the_specification() {
        assert_eq!(trace_state(100.0), "ot=th:0");
        assert_eq!(trace_state(50.0), "ot=th:8");
        assert_eq!(trace_state(25.0), "ot=th:c");
    }

    #[test]
    fn a_policy_that_matches_everything_is_refused() {
        let set =
            set(r#"{"baseline": 1, "policies": {"x": {"owner": "a", "match": {}, "keep": 1}}}"#);
        assert!(set.validate().is_err());
    }
}
