//! Asks the control service for levels, and tells it what was done.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::overrides::{Asked, Override, Report};
use crate::{Signal, State};

/// The control service can say otherwise, within bounds.
const ASK_EVERY: u64 = 5;
const MOST_OFTEN: u64 = 1;
const LEAST_OFTEN: u64 = 60;
/// The longest that each step of a question takes.
const STEP: Duration = Duration::from_secs(2);
/// An override ends then even if the control service says otherwise.
const LONGEST: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const NAMESPACE_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Question<'a> {
    namespace: &'a str,
    service: &'a str,
    instance: &'a str,
    /// The version of this library.
    version: &'a str,
    /// None when the service has no output for logs that can be changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    usual_logs: Option<&'a String>,
    /// The same for traces.
    #[serde(skip_serializing_if = "Option::is_none")]
    usual_traces: Option<&'a String>,
    /// What is in force here.
    overrides: Vec<Report>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    /// Seconds.
    ask_every: Option<u64>,
    /// Each is read by itself, so that one from a newer control service doesn't stand in the
    /// way of others.
    overrides: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Told {
    /// Seconds from now, as clocks differ between machines.
    ends_in: f64,
    #[serde(flatten)]
    asked: Asked,
}

pub fn namespace() -> String {
    std::env::var("POD_NAMESPACE")
        .or_else(|_| std::fs::read_to_string(NAMESPACE_FILE))
        .map(|namespace| namespace.trim().to_owned())
        .unwrap_or_else(|_| "default".into())
}

/// Keeps a [`State`] as the control service wants it. The library calls [`Follower::expire`]
/// and [`Follower::ask`] in turn, does what a change needs, and sleeps for
/// [`Follower::pause`].
pub struct Follower {
    agent: ureq::Agent,
    url: String,
    instance: String,
    /// With when each ends, by [`State::now`].
    asked: Vec<(Asked, u64)>,
    ask_every: Duration,
    is_changed: bool,
}

impl Follower {
    /// Takes over what is in force in `state`, and counts from zero.
    pub fn new(state: &State, url: &str, instance: String) -> Self {
        let agent = ureq::Agent::config_builder()
            // There is none for all of it, nor for looking up the address. ureq would look it up in
            // a new thread then, and panic when the process has all the threads that it may have.
            .timeout_connect(Some(STEP))
            .timeout_send_request(Some(STEP))
            .timeout_send_body(Some(STEP))
            .timeout_recv_response(Some(STEP))
            .timeout_recv_body(Some(STEP))
            // The control service is close by, and not behind a proxy that is meant for the
            // internet.
            .proxy(None)
            .build()
            .new_agent();
        let overrides = state.overrides();
        let asked = overrides.iter().map(|o| (o.asked.clone(), o.end()));
        let asked: Vec<_> = asked.collect();
        let fresh = asked.iter().cloned();
        let fresh = fresh.map(|(asked, end)| Arc::new(Override::new(asked, end, state)));
        state.overrides.store(Arc::new(fresh.collect()));
        Self {
            agent,
            url: format!("{}/v1/overrides", url.trim_end_matches('/')),
            instance,
            asked,
            ask_every: Duration::from_secs(ASK_EVERY),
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
        let usual = [Signal::Logs, Signal::Traces].map(|signal| state.usual(signal));
        let question = Question {
            namespace: &state.namespace,
            service: &state.service,
            instance: &self.instance,
            version: env!("CARGO_PKG_VERSION"),
            usual_logs: usual[0].as_deref(),
            usual_traces: usual[1].as_deref(),
            overrides: state.overrides().iter().map(|o| o.report(state)).collect(),
        };
        // The time that the answer takes ends an override a little early, and never late.
        let now = state.now();
        let mut reply = self.agent.post(&self.url).send_json(question)?;
        let answer: Answer = reply.body_mut().read_json()?;
        let ask_every = answer.ask_every.unwrap_or(ASK_EVERY);
        self.ask_every = Duration::from_secs(ask_every.clamp(MOST_OFTEN, LEAST_OFTEN));
        let told = answer.overrides.into_iter();
        let told = told.filter_map(|o| serde_json::from_value::<Told>(o).ok());
        let asked = told.map(|Told { ends_in, asked }| {
            let ends_in = (ends_in * 1000.0).clamp(0.0, LONGEST.as_millis() as f64);
            (asked, now + ends_in as u64)
        });
        self.asked = asked.collect();
        self.is_changed = self.apply(state);
        Ok(self.is_changed)
    }

    /// How long to wait before the next round.
    pub fn pause(&self, state: &State) -> Duration {
        // After a change, it soon tells that it was made.
        let pause = match self.is_changed {
            true => Duration::from_millis(100),
            false => self.ask_every,
        };
        let next_end = self.asked.iter().map(|(_, end)| *end).min();
        let next_end = next_end.map(|end| Duration::from_millis(end.saturating_sub(state.now())));
        next_end.unwrap_or(pause).min(pause)
    }

    fn apply(&mut self, state: &State) -> bool {
        let now = state.now();
        self.asked.retain(|(_, end)| *end > now);
        let before = state.overrides.load_full();
        let overrides = self.asked.iter().map(|(asked, end)| {
            // One that goes on keeps its counts.
            let same = before.iter().find(|o| o.asked == *asked);
            if let Some(same) = same {
                same.ends_at(*end);
                return same.clone();
            }
            Arc::new(Override::new(asked.clone(), *end, state))
        });
        let overrides: Vec<_> = overrides.collect();
        if before.len() == overrides.len()
            && before
                .iter()
                .zip(&overrides)
                .all(|(a, b)| Arc::ptr_eq(a, b))
        {
            return false;
        }
        state.overrides.store(Arc::new(overrides));
        true
    }
}
