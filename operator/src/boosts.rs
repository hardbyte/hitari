//! What a boost may do, and the steps of its life that need no engine.

use std::time::Duration;

use hitari::policy::Policy;
use hitari::tempo::Progress;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;

use crate::crd::{
    ApprovalMode, Phase, SamplingAllowanceSpec, SamplingBoostSpec, SamplingBoostStatus,
};

/// Stands for the end of a boost that has none yet.
pub const SOME_DAY: Time = Time(Timestamp::MAX);

pub fn policy(spec: &SamplingBoostSpec, expires_at: &Time) -> Policy {
    Policy {
        owner: spec.requested_by.clone(),
        reason: spec.reason.clone(),
        decides: spec.decides,
        r#match: spec.r#match.clone(),
        sampling_percentage: spec.sampling_percentage,
        boost: true,
        level: spec.level,
        targets: spec.targets.clone(),
        expires_at: Some(expires_at.0.as_second() as u64),
    }
}

/// Returns how long the boost lasts, or why it is not allowed.
fn check(spec: &SamplingBoostSpec, allowance: &SamplingAllowanceSpec) -> Result<Duration, String> {
    let allowed = &spec.allowance_ref.name;
    policy(spec, &SOME_DAY).validate()?;
    if !allowance.decides.contains(&spec.decides) {
        return Err(format!("{allowed} does not allow boosts for these signals"));
    }
    let max = allowance.max_sampling_percentage;
    if spec.sampling_percentage > max {
        return Err(format!("{allowed} allows to sample at most {max}%"));
    }
    if let Some(level) = spec.level
        && allowance
            .max_level
            .is_none_or(|max| (level as i32) < max as i32)
    {
        return Err(format!("{allowed} does not allow this level"));
    }
    let service = spec.r#match.service.as_ref();
    if !allowance.services.is_empty() && !service.is_some_and(|s| allowance.services.contains(s)) {
        let services = allowance.services.join(", ");
        return Err(format!("{allowed} allows only the services {services}"));
    }
    if spec.look_back && !allowance.look_back {
        return Err(format!("{allowed} does not allow lookBack"));
    }
    if spec.skip_trial && !allowance.skip_trial {
        return Err(format!("{allowed} does not allow skipTrial"));
    }
    let max = duration(&allowance.duration.max)?;
    let asked = spec
        .duration
        .as_ref()
        .unwrap_or(&allowance.duration.default);
    let asked = duration(asked)?;
    if asked > max {
        let max = &allowance.duration.max;
        return Err(format!("{allowed} allows at most {max}"));
    }
    if asked.is_zero() {
        return Err("it would end at once".into());
    }
    Ok(asked)
}

pub fn duration(text: &str) -> Result<Duration, String> {
    humantime::parse_duration(text).map_err(|error| format!("{text}: {error}"))
}

/// The next status of a boost that is not in force yet. `active` counts the boosts of
/// the same allowance that are.
pub fn admit(
    spec: &SamplingBoostSpec,
    status: &SamplingBoostStatus,
    allowance: &SamplingAllowanceSpec,
    active: u32,
    now: Timestamp,
) -> SamplingBoostStatus {
    let mut next = status.clone();
    // The allowance may have changed since the request, so it is checked at each step.
    let lasts = match check(spec, allowance) {
        Ok(lasts) => lasts,
        Err(reason) => return finish(next, Phase::Denied, reason, now),
    };
    if allowance.approval.mode == ApprovalMode::Required {
        match &status.decision {
            Some(decision) if decision.by == spec.requested_by => {
                let reason = "whoever asks can't also decide".into();
                return finish(next, Phase::Denied, reason, now);
            }
            Some(decision) if !decision.approved => {
                let mut reason = format!("denied by {}", decision.by);
                if !decision.reason.is_empty() {
                    reason += &format!(": {}", decision.reason);
                }
                return finish(next, Phase::Denied, reason, now);
            }
            Some(_) => {}
            None => {
                let within = match duration(&allowance.approval.within) {
                    Ok(within) => within,
                    Err(reason) => return finish(next, Phase::Denied, reason, now),
                };
                let decide_by = status.decide_by.clone().unwrap_or(Time(now + within));
                if now >= decide_by.0 {
                    let reason = "nobody decided in time".into();
                    return finish(next, Phase::Denied, reason, now);
                }
                next.phase = Phase::PendingApproval;
                next.message = "someone else must approve it".into();
                next.decide_by = Some(decide_by);
                return next;
            }
        }
    }
    if active >= allowance.max_active {
        let reason = format!("{active} boosts are in force, which is the most allowed");
        return finish(next, Phase::Denied, reason, now);
    }
    next.phase = Phase::Trial;
    next.message = "waits for its trial".into();
    // Whole seconds, as the API keeps no more.
    let end = Timestamp::from_second((now + lasts).as_second()).unwrap_or(now);
    next.expires_at = Some(Time(end));
    next
}

pub fn finish(
    mut status: SamplingBoostStatus,
    phase: Phase,
    message: String,
    now: Timestamp,
) -> SamplingBoostStatus {
    status.phase = phase;
    status.message = message;
    status.ended_at = Some(Time(Timestamp::from_second(now.as_second()).unwrap_or(now)));
    status
}

/// The message of an active boost.
pub fn in_force(status: &SamplingBoostStatus, spec: &SamplingBoostSpec) -> String {
    let mut message = "in force on every engine".to_owned();
    if let (Some(0), Some(service)) = (status.instances, &spec.r#match.service) {
        message += &format!(", but no instance of {service} asks for its level");
    }
    match &status.from_tempo {
        Some(Progress { done: false, .. }) => message += ", and looks back in Tempo",
        Some(Progress {
            problem: Some(problem),
            ..
        }) => message += &format!(". Looking back in Tempo stopped early: {problem}"),
        _ => {}
    }
    message
}

pub fn is_in_force(status: &SamplingBoostStatus, now: Timestamp) -> bool {
    matches!(status.phase, Phase::Trial | Phase::Active)
        && status.expires_at.as_ref().is_some_and(|at| now < at.0)
}

pub fn is_over(status: &SamplingBoostStatus) -> bool {
    matches!(status.phase, Phase::Ended | Phase::Denied | Phase::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn merged(mut base: Value, changes: Value) -> Value {
        for (key, value) in changes.as_object().unwrap() {
            base[key] = value.clone();
        }
        base
    }

    fn allowance(changes: Value) -> SamplingAllowanceSpec {
        let base = json!({
            "gatewayRef": { "name": "main" },
            "decides": ["traces"],
            "services": ["shop"],
            "maxSamplingPercentage": 50,
            "approval": { "mode": "Automatic" },
        });
        serde_json::from_value(merged(base, changes)).unwrap()
    }

    fn boost(changes: Value) -> SamplingBoostSpec {
        let base = json!({
            "allowanceRef": { "name": "debug" },
            "requestedBy": "ana",
            "reason": "checkout is slow",
            "match": { "service": "shop" },
            "samplingPercentage": 50,
        });
        serde_json::from_value(merged(base, changes)).unwrap()
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn admitted(spec: Value, allows: Value) -> SamplingBoostStatus {
        let status = SamplingBoostStatus::default();
        admit(&boost(spec), &status, &allowance(allows), 0, at(1000))
    }

    #[test]
    fn a_boost_within_its_allowance_goes_to_trial_with_an_end() {
        let status = admitted(json!({}), json!({}));
        assert_eq!(status.phase, Phase::Trial);
        assert_eq!(status.expires_at, Some(Time(at(1000 + 3600))));
        let status = admitted(json!({ "duration": "90m" }), json!({}));
        assert_eq!(status.expires_at, Some(Time(at(1000 + 5400))));
        let debug = json!({ "maxLevel": "debug" });
        let status = admitted(json!({ "level": "debug" }), debug.clone());
        assert_eq!(status.phase, Phase::Trial);
        let status = admitted(json!({ "level": "trace" }), debug);
        assert_eq!(status.phase, Phase::Denied);
    }

    #[test]
    fn a_boost_outside_its_allowance_is_denied() {
        for (spec, message) in [
            (json!({ "decides": "logs" }), "signals"),
            (json!({ "samplingPercentage": 60 }), "at most 50%"),
            (
                json!({ "match": { "service": "stock" } }),
                "only the services shop",
            ),
            (
                json!({ "match": { "error": true } }),
                "only the services shop",
            ),
            (json!({ "match": {} }), "matches everything"),
            (json!({ "level": "debug" }), "this level"),
            (json!({ "targets": ["shop"] }), "without a level"),
            (json!({ "lookBack": true }), "lookBack"),
            (json!({ "skipTrial": true }), "skipTrial"),
            (json!({ "duration": "5h" }), "at most 4h"),
            (json!({ "duration": "soon" }), "soon"),
        ] {
            let status = admitted(spec.clone(), json!({}));
            assert_eq!(status.phase, Phase::Denied, "{spec}");
            assert!(status.message.contains(message), "{}", status.message);
        }
        let none = SamplingBoostStatus::default();
        let status = admit(&boost(json!({})), &none, &allowance(json!({})), 5, at(0));
        assert_eq!(status.phase, Phase::Denied);
    }

    #[test]
    fn an_active_boost_tells_when_no_service_takes_up_its_level() {
        let spec = boost(json!({ "level": "debug" }));
        let message = |instances| {
            let status = SamplingBoostStatus {
                instances,
                ..SamplingBoostStatus::default()
            };
            in_force(&status, &spec)
        };
        assert!(message(Some(0)).contains("no instance of shop"));
        assert_eq!(message(Some(2)), "in force on every engine");
        assert_eq!(message(None), "in force on every engine");
    }

    #[test]
    fn approval_comes_from_someone_else_and_in_time() {
        // The default asks for approval.
        let allows = allowance(json!({ "approval": {} }));
        let spec = boost(json!({}));
        let next = |status: &_, now| admit(&spec, status, &allows, 0, at(now));

        let waiting = next(&SamplingBoostStatus::default(), 1000);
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
        assert_eq!(approved.phase, Phase::Trial);
        // The time runs from the approval.
        assert_eq!(approved.expires_at, Some(Time(at(1060 + 3600))));
    }
}
