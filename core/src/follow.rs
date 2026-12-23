//! Asks the control service what to raise, and tells it what was done.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::State;
use crate::overrides::{Asked, Override, Report};

const ASK_EVERY: Duration = Duration::from_secs(5);
const NAMESPACE_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";

#[derive(Serialize)]
struct Question<'a> {
    namespace: &'a str,
    service: &'a str,
    instance: &'a str,
    /// What is in force here.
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

fn now() -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
}

/// Keeps a [`State`] as the control service wants it. The library calls [`Follower::expire`]
/// and [`Follower::ask`] in turn, does what a change needs, and sleeps for
/// [`Follower::pause`].
pub struct Follower {
    agent: ureq::Agent,
    url: String,
    instance: String,
    asked: Vec<Asked>,
    is_changed: bool,
}

impl Follower {
    /// Takes over what is in force in `state`, and counts from zero.
    pub fn new(state: &State, url: &str, instance: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(2)))
            // The control service is close by, and not behind a proxy that is meant for the
            // internet.
            .proxy(None)
            .build()
            .new_agent();
        let asked: Vec<_> = state.overrides().iter().map(|o| o.asked.clone()).collect();
        let fresh = asked.iter().cloned();
        let fresh = fresh.map(|asked| Arc::new(Override::new(asked, state)));
        state.overrides.store(Arc::new(fresh.collect()));
        Self {
            agent,
            url: format!("{}/overrides", url.trim_end_matches('/')),
            instance,
            asked,
            is_changed: false,
        }
    }

    /// Ends what is over, which doesn't wait for an answer. Returns whether that changed
    /// anything.
    pub fn expire(&mut self, state: &State) -> bool {
        self.is_changed = self.apply(state);
        self.is_changed
    }

    /// Returns whether the answer changed anything. Without an answer, what was asked for
    /// before stays until its end.
    pub fn ask(&mut self, state: &State) -> Result<bool, ureq::Error> {
        let question = Question {
            namespace: &state.namespace,
            service: &state.service,
            instance: &self.instance,
            overrides: state.overrides().iter().map(|o| o.report()).collect(),
        };
        let mut reply = self.agent.post(&self.url).send_json(question)?;
        self.asked = reply.body_mut().read_json::<Answer>()?.overrides;
        self.is_changed = self.apply(state);
        Ok(self.is_changed)
    }

    /// How long to wait before the next round.
    pub fn pause(&self) -> Duration {
        // After a change, it soon tells that it was made.
        let pause = match self.is_changed {
            true => Duration::from_millis(100),
            false => ASK_EVERY,
        };
        let ends = self.asked.iter().map(|asked| asked.expires_at);
        let next_end = ends
            .min()
            .map(|at| Duration::from_secs(at).saturating_sub(now()));
        next_end.unwrap_or(pause).min(pause)
    }

    fn apply(&mut self, state: &State) -> bool {
        let now = now().as_secs();
        self.asked.retain(|asked| asked.expires_at > now);
        let before = state.overrides.load_full();
        if before.iter().map(|o| &o.asked).eq(&self.asked) {
            return false;
        }
        let overrides = self.asked.iter().map(|asked| {
            // One that goes on keeps its counts.
            let same = before.iter().find(|o| o.asked == *asked);
            same.cloned()
                .unwrap_or_else(|| Arc::new(Override::new(asked.clone(), state)))
        });
        state.overrides.store(Arc::new(overrides.collect()));
        true
    }
}
