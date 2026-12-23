//! The life of a boost: what it may do, when it waits, and when it is over.

use std::time::Duration;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;

use crate::crd::{ApprovalMode, LevelAllowanceSpec, LevelBoostSpec, LevelBoostStatus, Phase};
use crate::levels::Seen;

/// A boost is temporary, whatever an allowance says.
const LONGEST: Duration = Duration::from_secs(7 * 24 * 3600);

fn duration(text: &str) -> Result<Duration, String> {
    let parsed = humantime::parse_duration(text).map_err(|error| format!("{text}: {error}"))?;
    match parsed {
        Duration::ZERO => Err(format!("{text}: it would end at once")),
        _ if parsed > LONGEST => Err(format!("{text}: more than 7 days")),
        _ => Ok(parsed),
    }
}

/// Returns how long the boost lasts, or why it is not allowed.
fn check(spec: &LevelBoostSpec, allowance: &LevelAllowanceSpec) -> Result<Duration, String> {
    let allowed = &spec.allowance_ref.name;
    if spec.level < allowance.max_level {
        let max = allowance.max_level;
        return Err(format!("{allowed} allows no more detail than {max}"));
    }
    if !allowance.services.is_empty() && !allowance.services.contains(&spec.service) {
        let services = allowance.services.join(", ");
        return Err(format!("{allowed} allows only the services {services}"));
    }
    let refused = |target: &&String| allowance.except.iter().any(|e| target.starts_with(e));
    if let Some(target) = spec.targets.iter().find(refused) {
        return Err(format!("{allowed} does not allow to raise {target}"));
    }
    let max = duration(&allowance.duration.max)?;
    let default = &allowance.duration.default;
    let asked = duration(spec.duration.as_ref().unwrap_or(default))?;
    if asked > max {
        let max = &allowance.duration.max;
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
    pub allowance: Option<&'a LevelAllowanceSpec>,
    /// The boosts that the same person has in force with this allowance.
    pub active: u32,
    /// What the service's instances said about it. `None` if they had no time to yet.
    pub seen: Option<Seen>,
    pub now: Timestamp,
}

/// The next status of a boost. It is the same when there is nothing to do.
pub fn next(
    spec: &LevelBoostSpec,
    status: &LevelBoostStatus,
    situation: &Situation,
) -> LevelBoostStatus {
    let now = situation.now;
    let mut next = status.clone();
    if is_over(status) {
        return next;
    }
    let end = |mut next: LevelBoostStatus, phase, message: String| {
        next.phase = phase;
        next.message = message;
        next.waits_until = None;
        next.ended_at = Some(after(now, Duration::ZERO));
        next
    };
    let is_active = status.phase == Phase::Active;
    // The allowance may have changed since the request, so it is checked each time.
    let lasts = match situation.allowance {
        Some(allowance) => check(spec, allowance).map(|lasts| (allowance, lasts)),
        None => {
            let allowance = &spec.allowance_ref.name;
            Err(format!("there is no LevelAllowance {allowance} here"))
        }
    };
    let (allowance, lasts) = match lasts {
        Ok(lasts) => lasts,
        Err(reason) if is_active => return end(next, Phase::Ended, reason),
        Err(reason) => return end(next, Phase::Denied, reason),
    };

    if is_active {
        observe(&mut next, spec, situation.seen.as_ref());
        if !is_in_force(&next, now) {
            return end(next, Phase::Ended, "its time is over".into());
        }
        return next;
    }

    let wait = |mut next: LevelBoostStatus, phase, message: String| {
        let within = match duration(&allowance.approval.within) {
            Ok(within) => within,
            Err(reason) => return end(next, Phase::Denied, reason),
        };
        // Waiting for approval and waiting for a place count apart.
        let before = status.waits_until.clone().filter(|_| status.phase == phase);
        let until = before.unwrap_or_else(|| after(now, within));
        if now >= until.0 {
            let reason = match phase {
                Phase::PendingApproval => "nobody decided in time".into(),
                _ => format!("gave up: {message}"),
            };
            return end(next, Phase::Denied, reason);
        }
        next.phase = phase;
        next.message = message;
        next.waits_until = Some(until);
        next
    };
    if allowance.approval.mode == ApprovalMode::Required {
        match &status.decision {
            Some(decision) if decision.by == spec.requested_by => {
                return end(next, Phase::Denied, "whoever asks can't also decide".into());
            }
            Some(decision) if !decision.approved => {
                let mut reason = format!("denied by {}", decision.by);
                if !decision.reason.is_empty() {
                    reason += &format!(": {}", decision.reason);
                }
                return end(next, Phase::Denied, reason);
            }
            Some(_) => {}
            None => {
                let message = "someone else must approve it".into();
                return wait(next, Phase::PendingApproval, message);
            }
        }
    }
    if situation.active >= allowance.max_active_each {
        let (by, active) = (&spec.requested_by, situation.active);
        let message = format!("{by} has {active} boosts in force, which is the most allowed");
        return wait(next, Phase::Pending, message);
    }
    next.phase = Phase::Active;
    next.waits_until = None;
    next.expires_at = Some(after(now, lasts));
    next.message = "tells the service".into();
    next
}

/// Takes over what the instances said.
fn observe(next: &mut LevelBoostStatus, spec: &LevelBoostSpec, seen: Option<&Seen>) {
    let Some(seen) = seen else {
        return;
    };
    next.instances = Some(seen.instances);
    next.raised = Some(seen.raised);
    // An instance that stopped takes its counts with it.
    next.added = next.added.max(Some(seen.added));
    next.skipped = next.skipped.max(Some(seen.skipped));
    let service = &spec.service;
    next.message = match (seen.raised, seen.instances) {
        (_, 0) if seen.others.is_empty() => {
            format!("no instance of {service} asks for levels in this namespace")
        }
        (_, 0) => {
            let others = seen.others.join(", ");
            format!("no instance of {service} asks for levels in this namespace, only {others}")
        }
        (raised, instances) => format!("raised on {raised} of {instances} instances"),
    };
    if let Some(problem) = &seen.problem {
        next.message += &format!(", but {problem}");
    }
    if let Some(skipped @ 1..) = next.skipped {
        next.message += &format!(", {skipped} records and spans were over the limit");
    }
}

pub fn is_in_force(status: &LevelBoostStatus, now: Timestamp) -> bool {
    status.phase == Phase::Active && status.expires_at.as_ref().is_some_and(|at| now < at.0)
}

pub fn is_over(status: &LevelBoostStatus) -> bool {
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

    fn allowance(changes: Value) -> LevelAllowanceSpec {
        serde_json::from_value(changes).unwrap()
    }

    fn boost(changes: Value) -> LevelBoostSpec {
        let base = json!({"requestedBy": "ana", "reason": "checkout is slow", "service": "shop"});
        serde_json::from_value(merged(base, changes)).unwrap()
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn step(
        spec: &LevelBoostSpec,
        status: &LevelBoostStatus,
        allowance: &LevelAllowanceSpec,
        active: u32,
        now: i64,
    ) -> LevelBoostStatus {
        let situation = Situation {
            allowance: Some(allowance),
            active,
            seen: None,
            now: at(now),
        };
        next(spec, status, &situation)
    }

    fn first(spec: Value, allows: Value) -> LevelBoostStatus {
        let status = LevelBoostStatus::default();
        step(&boost(spec), &status, &allowance(allows), 0, 1000)
    }

    #[test]
    fn a_boost_starts_with_its_end_and_ends_then() {
        let status = first(json!({}), json!({}));
        assert_eq!(status.phase, Phase::Active);
        assert_eq!(status.expires_at, Some(Time(at(1000 + 1800))));
        let spec = boost(json!({}));
        let allows = allowance(json!({}));
        assert_eq!(step(&spec, &status, &allows, 1, 2799), status);
        let ended = step(&spec, &status, &allows, 1, 2800);
        assert_eq!(ended.phase, Phase::Ended);
        assert_eq!(step(&spec, &ended, &allows, 0, 9999), ended);

        let status = first(json!({"duration": "90m"}), json!({}));
        assert_eq!(status.expires_at, Some(Time(at(1000 + 5400))));
        let trace = json!({"maxLevel": "trace"});
        assert_eq!(first(json!({"level": "trace"}), trace).phase, Phase::Active);
    }

    #[test]
    fn a_boost_outside_its_allowance_is_denied() {
        let allows = json!({"services": ["shop"], "except": ["shop::cards"]});
        for (spec, message) in [
            (json!({"level": "trace"}), "no more detail than debug"),
            (json!({"service": "stock"}), "only the services shop"),
            (
                json!({"targets": ["shop::cards::pay"]}),
                "raise shop::cards::pay",
            ),
            (json!({"duration": "9h"}), "at most 8h"),
            (json!({"duration": "100000y"}), "more than 7 days"),
            (json!({"duration": "0s"}), "at once"),
            (json!({"duration": "soon"}), "soon"),
        ] {
            let status = first(spec.clone(), allows.clone());
            assert_eq!(status.phase, Phase::Denied, "{spec}");
            assert!(status.message.contains(message), "{}", status.message);
        }
        let status = first(json!({}), json!({"duration": {"max": "100000y"}}));
        assert_eq!(status.phase, Phase::Denied);
    }

    #[test]
    fn a_boost_ends_when_its_allowance_goes_or_gets_stricter() {
        let spec = boost(json!({}));
        let active = first(json!({}), json!({}));
        let stricter = allowance(json!({"maxLevel": "info"}));
        assert_eq!(step(&spec, &active, &stricter, 1, 1001).phase, Phase::Ended);
        let gone = Situation {
            allowance: None,
            active: 1,
            seen: None,
            now: at(1001),
        };
        assert_eq!(next(&spec, &active, &gone).phase, Phase::Ended);
        let status = next(&spec, &LevelBoostStatus::default(), &gone);
        assert_eq!(status.phase, Phase::Denied);
        assert_eq!(status.message, "there is no LevelAllowance default here");
    }

    #[test]
    fn a_boost_waits_for_a_place_and_not_forever() {
        let (spec, allows) = (boost(json!({})), allowance(json!({})));
        let waiting = step(&spec, &LevelBoostStatus::default(), &allows, 5, 1000);
        assert_eq!(waiting.phase, Phase::Pending);
        assert_eq!(step(&spec, &waiting, &allows, 5, 1010), waiting);
        let active = step(&spec, &waiting, &allows, 4, 1010);
        assert_eq!(active.expires_at, Some(Time(at(1010 + 1800))));
        assert_eq!(active.waits_until, None);
        assert_eq!(step(&spec, &waiting, &allows, 5, 1900).phase, Phase::Denied);
    }

    #[test]
    fn the_message_tells_what_the_instances_did() {
        let spec = boost(json!({}));
        let allows = allowance(json!({}));
        let active = first(json!({}), json!({}));
        let message = |seen| {
            let situation = Situation {
                allowance: Some(&allows),
                active: 1,
                seen: Some(seen),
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
            raised: 3,
            skipped: 7,
            problem: Some("this service never raises h2".into()),
            ..Seen::default()
        };
        assert_eq!(
            message(some),
            "raised on 3 of 4 instances, but this service never raises h2, \
             7 records and spans were over the limit"
        );
    }

    #[test]
    fn approval_comes_from_someone_else_and_in_time() {
        let allows = allowance(json!({"approval": {"mode": "Required"}}));
        let spec = boost(json!({}));
        let next = |status: &_, now| step(&spec, status, &allows, 0, now);

        let waiting = next(&LevelBoostStatus::default(), 1000);
        assert_eq!(waiting.phase, Phase::PendingApproval);
        assert_eq!(next(&waiting, 1010), waiting);
        assert_eq!(next(&waiting, 1000 + 900).phase, Phase::Denied);

        let decided = |approved: bool, by: &str| {
            let decision = json!({ "approved": approved, "by": by });
            let mut status = waiting.clone();
            status.decision = Some(serde_json::from_value(decision).unwrap());
            next(&status, 1060)
        };
        assert_eq!(decided(true, "ana").phase, Phase::Denied);
        assert_eq!(decided(false, "ben").phase, Phase::Denied);
        let approved = decided(true, "ben");
        assert_eq!(approved.phase, Phase::Active);
        // The time runs from the approval.
        assert_eq!(approved.expires_at, Some(Time(at(1060 + 1800))));
    }

    proptest! {
        /// A resource can hold any text and any time. None of it may stop the control service,
        /// which serves everyone.
        #[test]
        fn nothing_in_a_resource_stops_the_control_service(
            asked in "[0-9]{1,20}(ns|ms|s|m|h|d|w|M|y)|.*",
            max in "[0-9]{1,20}(s|h|y)|.*",
            within in "[0-9]{1,20}(s|h|y)|.*",
            now in -9_000_000_000_i64..250_000_000_000,
            end in proptest::option::of(-9_000_000_000_i64..250_000_000_000),
        ) {
            let spec = boost(json!({"duration": asked}));
            let mode = if now % 2 == 0 { "Required" } else { "Automatic" };
            let allows = allowance(json!({
                "duration": {"max": max},
                "approval": {"mode": mode, "within": within},
            }));
            let mut status = LevelBoostStatus::default();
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
