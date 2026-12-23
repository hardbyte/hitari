//! What the control service asks for, and what of it matches.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use crate::State;

/// More conditions than this don't fit in a [`Met`].
const MOST_ATTRIBUTES: usize = 8;

/// Outputs past this many are counted together.
const MOST_OUTPUTS: usize = 8;

/// From the least to the most detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl Level {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "error" => Self::Error,
            "warn" => Self::Warn,
            "info" => Self::Info,
            "debug" => Self::Debug,
            "trace" => Self::Trace,
            _ => return None,
        })
    }
}

/// An override as the control service tells it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    pub name: String,
    level: String,
    /// The starts of the targets to raise. All when empty.
    #[serde(default)]
    pub targets: Vec<String>,
    /// The starts of targets to leave alone.
    #[serde(default)]
    except: Vec<String>,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
    /// Unix seconds.
    pub expires_at: u64,
    /// What only a later control service knows. It may narrow the override, so an override with
    /// such a field is not followed.
    #[serde(flatten)]
    unknown: BTreeMap<String, IgnoredAny>,
}

/// What an override did here since it started.
#[derive(Debug, Serialize)]
pub struct Report {
    pub name: String,
    pub added: u64,
    /// What was over the limit.
    pub skipped: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Which of an override's attributes were found, as bits.
pub type Met = u8;

pub struct Override {
    pub asked: Asked,
    /// None when it can't be followed.
    pub level: Option<Level>,
    /// What to leave alone, by the override and by the service itself.
    never: Vec<String>,
    problem: Option<String>,
    outputs: [Counts; MOST_OUTPUTS],
}

/// What one output, such as the console, got from an override.
#[derive(Default)]
struct Counts {
    added: AtomicU64,
    skipped: AtomicU64,
}

fn starts_with_any(target: &str, starts: &[String]) -> bool {
    starts.iter().any(|start| target.starts_with(start))
}

impl Override {
    pub fn new(asked: Asked, state: &State) -> Self {
        let level = Level::parse(&asked.level);
        let refused = asked
            .targets
            .iter()
            .find(|target| starts_with_any(target, &state.never));
        let problem = if level.is_none() {
            Some(format!("this service knows no level {}", asked.level))
        } else if asked.attributes.len() > MOST_ATTRIBUTES {
            Some(format!("more than {MOST_ATTRIBUTES} attributes"))
        } else if let Some(field) = asked.unknown.keys().next() {
            Some(format!("this service's library is too old for {field}"))
        } else if let Some(target) = refused {
            Some(format!("this service never raises {target}"))
        } else if !state.has_spans.load(Relaxed) && !asked.attributes.is_empty() {
            Some("this service doesn't look for attributes on spans".into())
        } else {
            None
        };
        let by_name: &[String] = match asked.targets.is_empty() {
            true => &state.by_name,
            false => &[],
        };
        Self {
            level: level
                .filter(|_| asked.attributes.len() <= MOST_ATTRIBUTES && asked.unknown.is_empty()),
            never: [&state.never, &asked.except, by_name].concat(),
            problem,
            outputs: Default::default(),
            asked,
        }
    }

    pub(crate) fn count(&self, output: usize, is_added: bool) {
        let counts = &self.outputs[output.min(MOST_OUTPUTS - 1)];
        let count = match is_added {
            true => &counts.added,
            false => &counts.skipped,
        };
        count.fetch_add(1, Relaxed);
    }

    pub fn report(&self) -> Report {
        // The same record usually goes to each output, so they don't add up.
        let most = |count: fn(&Counts) -> &AtomicU64| {
            let counts = self.outputs.iter().map(|c| count(c).load(Relaxed));
            counts.max().unwrap_or(0)
        };
        Report {
            name: self.asked.name.clone(),
            added: most(|counts| &counts.added),
            skipped: most(|counts| &counts.skipped),
            problem: self.problem.clone(),
        }
    }

    /// Whether it is about this target, at some level.
    pub fn is_about(&self, target: &str) -> bool {
        let targets = &self.asked.targets;
        (targets.is_empty() || starts_with_any(target, targets))
            && !starts_with_any(target, &self.never)
    }

    pub fn covers(&self, target: &str, level: Level) -> bool {
        self.level.is_some_and(|most| level <= most) && self.is_about(target)
    }

    pub fn has_attributes(&self) -> bool {
        !self.asked.attributes.is_empty()
    }

    pub fn is_met(&self, met: Met) -> bool {
        met.count_ones() as usize == self.asked.attributes.len()
    }

    /// The attributes for which `is_met` holds, by their name and value.
    pub fn met(&self, is_met: impl Fn(&str, &str) -> bool) -> Met {
        let attributes = self.asked.attributes.iter().take(MOST_ATTRIBUTES);
        attributes
            .enumerate()
            .filter(|(_, (name, value))| is_met(name, value))
            .fold(0, |met, (bit, _)| met | 1 << bit)
    }
}
