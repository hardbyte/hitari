//! What the control service asks for, and what of it matches.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::State;
use crate::condition::{Attribute, Compiled, Condition, Met};
use crate::level::{Level, Levels};

/// What stands in the way when an override asks for more than this knows.
const LIBRARY: &str = concat!("this service's hitari-core ", env!("CARGO_PKG_VERSION"));

/// Outputs past this many are counted together.
const MOST_OUTPUTS: usize = 8;

/// An override as the control service tells it. What it asks for is read later, so that one from a
/// newer control service doesn't stand in the way of others.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    pub name: String,
    /// Unix seconds.
    pub expires_at: u64,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// What an override did here since it started.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub name: String,
    /// Records beyond the usual.
    pub added: u64,
    /// The same for spans. Not each output that is asked about them writes them.
    pub spans: u64,
    /// Usual records that were held back.
    pub removed: u64,
    /// What was over the limit.
    pub skipped: u64,
    /// This service can't follow it, and does nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_refused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub struct Override {
    pub asked: Asked,
    /// None when it can't be followed.
    pub levels: Option<Levels>,
    when: Compiled,
    /// What to leave alone, by the policy and by the service itself.
    never: Vec<String>,
    /// What to leave alone unless it is named.
    by_name: Vec<String>,
    problem: Option<String>,
    outputs: [Counts; MOST_OUTPUTS],
}

/// What one output, such as the console, got from an override.
#[derive(Default)]
struct Counts {
    added: AtomicU64,
    spans: AtomicU64,
    removed: AtomicU64,
    skipped: AtomicU64,
}

pub(crate) enum Count {
    Added,
    Span,
    Removed,
    Skipped,
}

fn starts_with_any(target: &str, starts: &[String]) -> bool {
    starts.iter().any(|start| target.starts_with(start))
}

/// What a library must know to follow an override. It refuses anything else, which could narrow
/// the override.
fn read(asked: &Asked) -> Result<(Levels, Compiled, Vec<String>), String> {
    let mut rest = asked.rest.clone();
    let levels = rest.remove("levels").unwrap_or_default();
    let except = rest.remove("except");
    let when = rest.remove("when");
    if let Some(field) = rest.keys().next() {
        return Err(format!("{LIBRARY} is too old for {field}"));
    }
    let too_old = |what: &str| format!("{LIBRARY} is too old for its {what}");
    let levels = serde_json::from_value(levels).map_err(|_| too_old("levels"))?;
    let when = match when {
        None | Some(Value::Null) => Compiled::always(),
        Some(when) => {
            let when: Condition = serde_json::from_value(when).map_err(|_| too_old("condition"))?;
            Compiled::new(when)?
        }
    };
    let except = except.map(serde_json::from_value).transpose();
    let except = except.map_err(|_| too_old("except"))?.unwrap_or_default();
    Ok((levels, when, except))
}

impl Override {
    pub fn new(asked: Asked, state: &State) -> Self {
        let (levels, when, mut never, mut problem) = match read(&asked) {
            Ok((levels, when, except)) => (Some(levels), when, except, None),
            Err(problem) => (None, Compiled::always(), Vec::new(), Some(problem)),
        };
        never.extend(state.never.iter().cloned());
        if problem.is_none() {
            let names = levels.iter().flat_map(Levels::names);
            let mut names = names.chain(when.names.iter().map(String::as_str));
            problem = if let Some(name) = names.find(|name| starts_with_any(name, &state.never)) {
                Some(format!("this service never changes {name}"))
            } else if !state.has_spans.load(Relaxed) && !when.tests.is_empty() {
                Some("this service doesn't look for attributes on spans".into())
            } else {
                None
            };
        }
        Self {
            asked,
            levels,
            when,
            never,
            by_name: state.by_name.clone(),
            problem,
            outputs: Default::default(),
        }
    }

    pub(crate) fn count(&self, output: usize, what: &Count) {
        let counts = &self.outputs[output.min(MOST_OUTPUTS - 1)];
        let count = match what {
            Count::Added => &counts.added,
            Count::Span => &counts.spans,
            Count::Removed => &counts.removed,
            Count::Skipped => &counts.skipped,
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
            spans: most(|counts| &counts.spans),
            removed: most(|counts| &counts.removed),
            skipped: most(|counts| &counts.skipped),
            is_refused: self.levels.is_none(),
            problem: self.problem.clone(),
        }
    }

    /// The level that it asks for in a target, where its condition holds.
    pub fn level_for(&self, target: &str) -> Option<Level> {
        let (name, level) = self.levels.as_ref()?.of(target)?;
        let is_named = || !name.is_empty() || starts_with_any(target, &self.when.names);
        let is_left_alone = starts_with_any(target, &self.never)
            || starts_with_any(target, &self.by_name) && !is_named();
        (!is_left_alone).then_some(level)
    }

    /// Targets that it names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let names = self.levels.iter().flat_map(Levels::names);
        names.chain(self.when.names.iter().map(String::as_str))
    }

    /// What its condition looks for in attributes.
    pub fn tests(&self) -> &[Attribute] {
        &self.when.tests
    }

    /// Whether its condition holds, whatever the tests in `open` turn out as.
    pub fn holds(&self, target: &str, met: Met, open: Met) -> bool {
        self.when.holds(target, met, open)
    }

    /// Whether its condition can hold, when the tests in `open` are not decided yet.
    pub fn may_hold(&self, target: &str, met: Met, open: Met) -> bool {
        self.when.may_hold(target, met, open)
    }

    /// The tests for which `is_met` holds.
    pub fn met(&self, is_met: impl Fn(&Attribute) -> bool) -> Met {
        let tests = self.when.tests.iter().enumerate();
        tests
            .filter(|(_, test)| is_met(test))
            .fold(0, |met, (bit, _)| met | 1 << bit)
    }
}
