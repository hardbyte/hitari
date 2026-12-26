//! The life of an override: what it may do, when it waits, and when it is over.

use std::time::Duration;

use hitari_core::{Condition, Levels};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;

use crate::crd::{
    Phase, TelemetryOverridePolicySpec, TelemetryOverrideSpec, TelemetryOverrideStatus,
};
use crate::expression;
use crate::instances::Seen;

/// An override is temporary, whatever a policy says.
const LONGEST: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long one waits for a place among those of the same person.
const WAITS: Duration = Duration::from_secs(15 * 60);

/// Why most overrides end.
pub const OVER: &str = "its time is over";
/// The same, when the control service was away until just before.
pub const OVER_UNCOUNTED: &str = "its time is over, and nobody counted all that it did";

fn duration(text: &str) -> Result<Duration, String> {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("{text}: say the unit too, such as {text}m"));
    }
    let parsed = humantime::parse_duration(text).map_err(|error| format!("{text}: {error}"))?;
    match parsed {
        Duration::ZERO => Err(format!("{text}: it would end at once")),
        _ if parsed > LONGEST => Err(format!("{text}: more than 7 days")),
        _ => Ok(parsed),
    }
}

/// What an override asks of a service.
pub struct Wanted {
    pub logs: Option<Levels>,
    pub traces: Option<Levels>,
    pub when: Option<Condition>,
}

/// The error says why no service can do that.
pub fn read(spec: &TelemetryOverrideSpec) -> Result<Wanted, String> {
    let levels = |name: &str, text: &Option<String>| {
        let levels = text.as_deref().map(str::parse).transpose();
        levels.map_err(|error: String| format!("{name}: {error}"))
    };
    let (logs, traces) = (levels("logs", &spec.logs)?, levels("traces", &spec.traces)?);
    if logs.is_none() && traces.is_none() {
        return Err("say which levels logs or traces go to".into());
    }
    let when = spec.when.as_deref().map(expression::condition).transpose();
    let when = when.map_err(|error| format!("when: {error}"))?;
    Ok(Wanted { logs, traces, when })
}

/// Returns how long the override lasts, or why it is not allowed.
pub fn check(
    spec: &TelemetryOverrideSpec,
    policy: &TelemetryOverridePolicySpec,
) -> Result<Duration, String> {
    let allowed = &spec.policy_ref.name;
    // Without what it says, it could change more than was meant.
    if let Some(field) = spec.unknown.keys().next() {
        return Err(format!("the control service is too old for {field}"));
    }
    if let Some(field) = policy.unknown.keys().next() {
        return Err(format!(
            "the control service is too old for {field} of {allowed}"
        ));
    }
    let Wanted { logs, traces, when } = read(spec)?;
    let levels = || logs.iter().chain(&traces);
    let max = policy.max_level.into();
    if levels()
        .flat_map(Levels::iter)
        .any(|(_, level)| level > max)
    {
        return Err(format!("{allowed} allows no more detail than {max}"));
    }
    if !policy.services.is_empty() && !policy.services.contains(&spec.service) {
        let services = policy.services.join(", ");
        return Err(format!("{allowed} allows only the services {services}"));
    }
    let named = when
        .map(|when| when.targets())
        .transpose()?
        .unwrap_or_default();
    let mut named = levels()
        .flat_map(Levels::names)
        .chain(named.iter().map(String::as_str));
    if let Some(target) = named.find(|target| policy.except.iter().any(|e| target.starts_with(e))) {
        return Err(format!("{allowed} does not allow to change {target}"));
    }
    let max = duration(&policy.duration.max)?;
    let default = &policy.duration.default;
    let asked = duration(spec.duration.as_ref().unwrap_or(default))?;
    if asked > max {
        let max = &policy.duration.max;
        return Err(format!("{allowed} allows at most {max}"));
    }
    Ok(asked)
}

/// Whole seconds, as the API keeps no more.
fn after(now: Timestamp, lasts: Duration) -> Time {
    let end = now.as_second().saturating_add(lasts.as_secs() as i64);
    Time(Timestamp::from_second(end).unwrap_or(now))
}

pub struct Situation<'a> {
    pub policy: Option<&'a TelemetryOverridePolicySpec>,
    /// The overrides that the same person has in force with this policy.
    pub active: u32,
    /// What the service's instances said about it. `None` if they had no time to yet.
    pub seen: Option<Seen>,
    /// Whether the control service runs for so short that it can have missed some of that.
    pub is_new: bool,
    pub now: Timestamp,
}

/// The next status of an override. It is the same when there is nothing to do.
pub fn next(
    spec: &TelemetryOverrideSpec,
    status: &TelemetryOverrideStatus,
    situation: &Situation,
) -> TelemetryOverrideStatus {
    let now = situation.now;
    let mut next = status.clone();
    if is_over(status) {
        return next;
    }
    let end = |mut next: TelemetryOverrideStatus, phase, message: String| {
        next.phase = phase;
        next.message = message;
        next.waits_until = None;
        next.ended_at = Some(after(now, Duration::ZERO));
        next
    };
    if let Some(by) = &spec.ended_by {
        return end(next, Phase::Ended, format!("ended early by {by}"));
    }
    let is_active = status.phase == Phase::Active;
    // The policy may have changed since the request, so it is checked each time.
    let lasts = match situation.policy {
        Some(policy) => check(spec, policy).map(|lasts| (policy, lasts)),
        None => {
            let policy = &spec.policy_ref.name;
            Err(format!("there is no TelemetryOverridePolicy {policy} here"))
        }
    };
    let (policy, lasts) = match lasts {
        Ok(lasts) => lasts,
        Err(reason) if is_active => return end(next, Phase::Ended, reason),
        Err(reason) => return end(next, Phase::Denied, reason),
    };

    if is_active {
        observe(&mut next, spec, situation.seen.as_ref());
        if !is_in_force(&next, now) {
            let message = match situation.is_new {
                true => OVER_UNCOUNTED,
                false => OVER,
            };
            return end(next, Phase::Ended, message.into());
        }
        return next;
    }

    if situation.active >= policy.max_active_each {
        let (by, active) = (&spec.requested_by, situation.active);
        let message = format!("{by} has {active} overrides in force, which is the most allowed");
        let until = status.waits_until.clone();
        let until = until.unwrap_or_else(|| after(now, WAITS));
        if now >= until.0 {
            return end(next, Phase::Denied, format!("gave up: {message}"));
        }
        next.phase = Phase::Pending;
        next.message = message;
        next.waits_until = Some(until);
        return next;
    }
    next.phase = Phase::Active;
    next.waits_until = None;
    next.expires_at = Some(after(now, lasts));
    next.message = "tells the service".into();
    next
}

/// Takes over what the instances said.
fn observe(next: &mut TelemetryOverrideStatus, spec: &TelemetryOverrideSpec, seen: Option<&Seen>) {
    let Some(seen) = seen else {
        return;
    };
    next.instances = Some(seen.instances);
    next.confirmed = Some(seen.confirmed);
    next.refused = Some(seen.refused);
    next.problem = seen.problem.clone();
    // An instance that stopped takes its counts with it.
    let counts = [
        (&mut next.logs_added, seen.logs_added),
        (&mut next.logs_removed, seen.logs_removed),
        (&mut next.spans_added, seen.spans_added),
        (&mut next.spans_removed, seen.spans_removed),
        (&mut next.skipped, seen.skipped),
    ];
    let mut is_quiet = true;
    for (count, seen) in counts {
        *count = (*count).max(Some(seen));
        is_quiet &= *count == Some(0);
    }
    let service = &spec.service;
    next.message = match (seen.confirmed, seen.instances) {
        (_, 0) if seen.others.is_empty() => {
            format!("no instance of {service} asks for levels in this namespace")
        }
        (_, 0) => {
            let others = seen.others.join(", ");
            format!("no instance of {service} asks for levels in this namespace, only {others}")
        }
        (confirmed, instances) => format!("in force on {confirmed} of {instances} instances"),
    };
    if let Some(problem) = &seen.problem {
        next.message += &format!(", but {problem}");
    } else if seen.confirmed > 0 && is_quiet {
        next.message += ", but it changed nothing yet";
    }
    if let Some(skipped @ 1..) = next.skipped {
        next.message +=
            &format!(", {skipped} records, spans and events on spans were over the limit");
    }
}

pub fn is_in_force(status: &TelemetryOverrideStatus, now: Timestamp) -> bool {
    status.phase == Phase::Active && status.expires_at.as_ref().is_some_and(|at| now < at.0)
}

pub fn is_over(status: &TelemetryOverrideStatus) -> bool {
    matches!(status.phase, Phase::Ended | Phase::Denied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::{Value, json};

    fn merged(mut base: Value, changes: Value) -> Value {
        for (key, value) in changes.as_object().unwrap() {
            base[key] = value.clone();
        }
        base
    }

    fn policy(changes: Value) -> TelemetryOverridePolicySpec {
        serde_json::from_value(changes).unwrap()
    }

    fn change(changes: Value) -> TelemetryOverrideSpec {
        let base = json!({"requestedBy": "ana", "service": "shop", "logs": "debug"});
        serde_json::from_value(merged(base, changes)).unwrap()
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn step(
        spec: &TelemetryOverrideSpec,
        status: &TelemetryOverrideStatus,
        policy: &TelemetryOverridePolicySpec,
        active: u32,
        now: i64,
    ) -> TelemetryOverrideStatus {
        let situation = Situation {
            policy: Some(policy),
            active,
            seen: None,
            is_new: false,
            now: at(now),
        };
        next(spec, status, &situation)
    }

    fn first(spec: Value, allows: Value) -> TelemetryOverrideStatus {
        let status = TelemetryOverrideStatus::default();
        step(&change(spec), &status, &policy(allows), 0, 1000)
    }

    #[test]
    fn an_override_starts_with_its_end_and_ends_then() {
        let status = first(json!({}), json!({}));
        assert_eq!(status.phase, Phase::Active);
        assert_eq!(status.expires_at, Some(Time(at(1000 + 1800))));
        let spec = change(json!({}));
        let allows = policy(json!({}));
        assert_eq!(step(&spec, &status, &allows, 1, 2799), status);
        let ended = step(&spec, &status, &allows, 1, 2800);
        assert_eq!(ended.phase, Phase::Ended);
        assert_eq!(ended.message, OVER);
        let restarted = Situation {
            policy: Some(&allows),
            active: 1,
            seen: None,
            is_new: true,
            now: at(2800),
        };
        assert_eq!(next(&spec, &status, &restarted).message, OVER_UNCOUNTED);
        assert_eq!(step(&spec, &ended, &allows, 0, 9999), ended);

        let status = first(json!({"duration": "90m"}), json!({}));
        assert_eq!(status.expires_at, Some(Time(at(1000 + 5400))));
        let trace = first(json!({"traces": "trace"}), json!({}));
        assert_eq!(trace.phase, Phase::Active);
    }

    #[test]
    fn someone_can_end_an_override_early() {
        let (spec, allows) = (change(json!({"endedBy": "ben"})), policy(json!({})));
        let active = TelemetryOverrideStatus {
            logs_added: Some(7),
            ..first(json!({}), json!({}))
        };
        for before in [active, TelemetryOverrideStatus::default()] {
            let ended = step(&spec, &before, &allows, 1, 1100);
            assert_eq!(ended.phase, Phase::Ended);
            assert_eq!(ended.message, "ended early by ben");
            assert_eq!(ended.ended_at, Some(Time(at(1100))));
            assert_eq!(ended.logs_added, before.logs_added);
        }
        // Nobody ends what is over.
        let over = step(
            &change(json!({})),
            &first(json!({}), json!({})),
            &allows,
            1,
            2800,
        );
        assert_eq!(step(&spec, &over, &allows, 0, 2801), over);
    }

    #[test]
    fn an_override_outside_its_policy_is_denied() {
        let allows = json!({"services": ["shop"], "except": ["shop::cards"], "maxLevel": "debug",
            "maxActiveEach": 1});
        for (spec, message) in [
            (json!({"logs": "trace"}), "no more detail than debug"),
            (json!({"traces": "trace"}), "no more detail than debug"),
            (json!({"logs": null}), "which levels logs or traces go to"),
            (json!({"service": "stock"}), "only the services shop"),
            (
                json!({"traces": "shop::cards::pay=debug"}),
                "change shop::cards::pay",
            ),
            (
                json!({"when": "target.startsWith('shop::cards')"}),
                "change shop::cards",
            ),
            (json!({"logs": "sqlx=trace"}), "no more detail than debug"),
            (json!({"logs": "loud"}), "logs: there is no level loud"),
            (json!({"traces": "loud"}), "traces: there is no level loud"),
            (
                json!({"when": "a = 1"}),
                "when: it can't be read from character 3",
            ),
            // Whoever wrote these thinks that they matter.
            (json!({"share": 0.1}), "too old for share"),
            (json!({"duration": "9h"}), "at most 8h"),
            (json!({"duration": "100000y"}), "more than 7 days"),
            (json!({"duration": "0s"}), "at once"),
            (json!({"duration": "soon"}), "soon"),
            (json!({"duration": "20"}), "such as 20m"),
        ] {
            let status = first(spec.clone(), allows.clone());
            assert_eq!(status.phase, Phase::Denied, "{spec}");
            assert!(status.message.contains(message), "{}", status.message);
        }
        let status = first(json!({}), json!({"onlyOnMondays": true}));
        assert_eq!(
            status.message,
            "the control service is too old for onlyOnMondays of default"
        );
        let status = first(json!({}), json!({"duration": {"max": "100000y"}}));
        assert_eq!(status.phase, Phase::Denied);
    }

    #[test]
    fn an_override_ends_when_its_policy_goes_or_gets_stricter() {
        let spec = change(json!({}));
        let active = first(json!({}), json!({}));
        let stricter = policy(json!({"maxLevel": "info"}));
        assert_eq!(step(&spec, &active, &stricter, 1, 1001).phase, Phase::Ended);
        let gone = Situation {
            policy: None,
            active: 1,
            seen: None,
            is_new: false,
            now: at(1001),
        };
        assert_eq!(next(&spec, &active, &gone).phase, Phase::Ended);
        let status = next(&spec, &TelemetryOverrideStatus::default(), &gone);
        assert_eq!(status.phase, Phase::Denied);
        assert_eq!(
            status.message,
            "there is no TelemetryOverridePolicy default here"
        );
    }

    #[test]
    fn an_override_waits_for_a_place_and_not_forever() {
        let (spec, allows) = (change(json!({})), policy(json!({})));
        let waiting = step(&spec, &TelemetryOverrideStatus::default(), &allows, 5, 1000);
        assert_eq!(waiting.phase, Phase::Pending);
        assert_eq!(step(&spec, &waiting, &allows, 5, 1010), waiting);
        let active = step(&spec, &waiting, &allows, 4, 1010);
        assert_eq!(active.expires_at, Some(Time(at(1010 + 1800))));
        assert_eq!(active.waits_until, None);
        assert_eq!(step(&spec, &waiting, &allows, 5, 1900).phase, Phase::Denied);
    }

    #[test]
    fn the_message_tells_what_the_instances_did() {
        let spec = change(json!({}));
        let allows = policy(json!({}));
        let active = first(json!({}), json!({}));
        let message = |seen| {
            let situation = Situation {
                policy: Some(&allows),
                active: 1,
                seen: Some(seen),
                is_new: false,
                now: at(1001),
            };
            next(&spec, &active, &situation).message
        };
        let none = Seen {
            others: vec!["store".into()],
            ..Seen::default()
        };
        assert!(message(none).ends_with("in this namespace, only store"));
        let some = Seen {
            instances: 4,
            confirmed: 3,
            skipped: 7,
            problem: Some("this service never changes h2".into()),
            ..Seen::default()
        };
        let quiet = |logs_added| Seen {
            instances: 1,
            confirmed: 1,
            logs_added,
            ..Seen::default()
        };
        let nothing = "in force on 1 of 1 instances, but it changed nothing yet";
        assert_eq!(message(quiet(0)), nothing);
        assert_eq!(message(quiet(1)), "in force on 1 of 1 instances");
        assert_eq!(
            message(some),
            "in force on 3 of 4 instances, but this service never changes h2, \
             7 records, spans and events on spans were over the limit"
        );
    }

    proptest! {
        /// A resource can hold any text and any time. None of it may stop the control service,
        /// which serves everyone.
        #[test]
        fn nothing_in_a_resource_stops_the_control_service(
            asked in "[0-9]{1,20}(ns|ms|s|m|h|d|w|M|y)|.*",
            max in "[0-9]{1,20}(s|h|y)|.*",
            now in -9_000_000_000_i64..250_000_000_000,
            end in proptest::option::of(-9_000_000_000_i64..250_000_000_000),
        ) {
            let spec = change(json!({"duration": asked}));
            let allows = policy(json!({"duration": {"max": max}}));
            let mut status = TelemetryOverrideStatus::default();
            step(&spec, &status, &allows, 9, now);
            status = step(&spec, &status, &allows, 0, now);
            if let Some(expires) = &status.expires_at {
                prop_assert!(expires.0.as_second() - now <= LONGEST.as_secs() as i64);
            }
            status.phase = Phase::Active;
            status.expires_at = end.map(|end| Time(at(end)));
            step(&spec, &status, &allows, 0, now);
        }
    }
}
