//! Asks the control service what to raise, and tells it what was done.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Shared;
use crate::overrides::{Asked, Override, Report};

const ASK_EVERY: Duration = Duration::from_secs(5);
const NAMESPACE_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";

#[derive(Serialize)]
struct Question<'a> {
    namespace: &'a str,
    service: &'a str,
    instance: &'a str,
    /// The overrides that are in force here.
    overrides: Vec<Report>,
}

#[derive(Deserialize)]
struct Answer {
    overrides: Vec<Asked>,
}

pub fn namespace() -> String {
    std::env::var("POD_NAMESPACE")
        .or_else(|_| std::fs::read_to_string(NAMESPACE_FILE))
        .map(|namespace| namespace.trim().to_owned())
        .unwrap_or_else(|_| "default".into())
}

/// The name of the pod. Elsewhere, something random: each hasher of the standard library
/// starts from random keys.
fn instance() -> String {
    std::env::var("HOSTNAME")
        .unwrap_or_else(|_| format!("{:016x}", RandomState::new().build_hasher().finish()))
}

/// Puts in force what was asked for and is not over. Returns whether that changed anything.
fn apply(shared: &Shared, asked: &mut Vec<Asked>) -> bool {
    let now = now().as_secs();
    asked.retain(|change| change.expires_at > now);
    let before = shared.overrides.load_full();
    if before.iter().map(|change| &change.asked).eq(&*asked) {
        return false;
    }
    let overrides = asked.iter().map(|asked| {
        // One that goes on keeps its counts.
        let same = before.iter().find(|change| change.asked == *asked);
        same.cloned().unwrap_or_else(|| {
            let has_spans = shared.has_spans.load(Relaxed);
            Arc::new(Override::new(asked.clone(), &shared.never, has_spans))
        })
    });
    shared.set(overrides.collect());
    let overrides: Vec<_> = asked.iter().map(|change| &change.name).collect();
    tracing::info!(?overrides, "Changed the level of this service's telemetry");
    true
}

fn now() -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
}

pub fn follow(shared: &Weak<Shared>, url: &str) {
    let instance = instance();
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        // The control service is close by, and not behind a proxy that is meant for the internet.
        .proxy(None)
        .build()
        .new_agent();
    let mut asked: Vec<Asked> = Vec::new();
    let mut reached = true;
    while let Some(shared) = shared.upgrade() {
        // An end doesn't wait for an answer.
        apply(&shared, &mut asked);
        let question = Question {
            namespace: &shared.namespace,
            service: &shared.service,
            instance: &instance,
            overrides: shared.overrides.load().iter().map(|b| b.report()).collect(),
        };
        let reply = agent.post(url).send_json(question);
        match reply.and_then(|mut reply| reply.body_mut().read_json::<Answer>()) {
            Ok(answer) => {
                asked = answer.overrides;
                reached = true;
            }
            // What was asked for before stays, until its end.
            Err(error) => {
                if std::mem::take(&mut reached) {
                    tracing::warn!(%error, "Can't ask about overrides, trying again");
                }
            }
        }
        let is_changed = apply(&shared, &mut asked);
        if reached {
            *shared.answered.lock().unwrap() = true;
            shared.answer.notify_all();
        }
        drop(shared);
        // After a change, it soon tells that it was made.
        let pause = match is_changed {
            true => Duration::from_millis(100),
            false => ASK_EVERY,
        };
        let ends = asked.iter().map(|change| change.expires_at);
        let next_end = ends
            .min()
            .map(|at| Duration::from_secs(at).saturating_sub(now()));
        std::thread::sleep(next_end.unwrap_or(pause).min(pause));
    }
}
