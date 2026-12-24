//! What Hītari's libraries share: which overrides are in force in this process, what they
//! cover, how much they may add, and asking the control service about them. How a logger or
//! tracer is changed is up to the library for it.

mod condition;
mod follow;
mod level;
mod overrides;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arc_swap::{ArcSwap, ArcSwapOption, Guard};

pub use condition::{Attribute, Condition, Is, MOST_TESTS, Met, Target, Value};
pub use follow::{Follower, namespace};
pub use level::{Level, Levels};
pub use overrides::{Asked, Cause, Override, Problem, Report};

use overrides::Count;

/// How many records an output gets each second beyond the usual, unless the service says
/// otherwise.
pub const EXTRA_PER_SECOND: u32 = 1000;

/// What an output is for. An override has levels for each, and those of one never change the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Logs,
    /// Spans, and the events that are put on them.
    Traces,
}

/// What is in force in this process.
pub struct State {
    pub service: String,
    /// The Kubernetes namespace whose overrides are about this service.
    pub namespace: String,
    /// The starts of targets that no override changes.
    pub never: Vec<String>,
    /// The starts of targets that only an override that names them changes. They are for libraries
    /// that would use up the limit. Those that carry the telemetry are such: each export makes
    /// them log more, which would be exported too.
    pub by_name: Vec<String>,
    pub extra_per_second: u32,
    /// Whether the library looks for attributes on the spans around a record.
    pub has_spans: AtomicBool,
    /// By [`Signal`]. None when the service has no output for it.
    usual: [ArcSwapOption<String>; 2],
    overrides: ArcSwap<Vec<Arc<Override>>>,
    outputs: AtomicUsize,
    started: Instant,
}

impl State {
    pub fn new(service: impl Into<String>, by_name: &[&str]) -> Self {
        Self {
            service: service.into(),
            namespace: namespace(),
            never: Vec::new(),
            by_name: by_name.iter().map(|&target| target.to_owned()).collect(),
            extra_per_second: EXTRA_PER_SECOND,
            has_spans: AtomicBool::new(false),
            usual: Default::default(),
            overrides: ArcSwap::default(),
            outputs: AtomicUsize::new(0),
            started: Instant::now(),
        }
    }

    /// Milliseconds since this was made. Unlike the time of day, nobody can set this clock.
    pub(crate) fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub fn overrides(&self) -> Guard<Arc<Vec<Arc<Override>>>> {
        self.overrides.load()
    }

    /// Ends all overrides at once, as when a service stops following.
    pub fn end_all(&self) {
        self.overrides.store(Arc::default());
    }

    /// Tells the usual levels, in the syntax of `RUST_LOG`, for whoever wants to change them.
    pub fn set_usual(&self, signal: Signal, levels: String) {
        self.usual[signal as usize].store(Some(Arc::new(levels)));
    }

    /// None when no output is for this.
    pub fn usual(&self, signal: Signal) -> Option<Arc<String>> {
        self.usual[signal as usize].load_full()
    }

    pub fn output(&self, signal: Signal) -> Output {
        Output {
            signal,
            index: self.outputs.fetch_add(1, Relaxed),
            window: AtomicU64::new(0),
        }
    }
}

/// Something that records are written to, such as the console. Each has its own limit.
pub struct Output {
    signal: Signal,
    index: usize,
    /// The second it is about, in the upper half, and how much was let through in it.
    window: AtomicU64,
}

/// What is known of an override's attributes.
#[derive(Clone, Copy)]
pub struct Found {
    /// The tests that are met.
    pub met: Met,
    /// Those that can't be decided. Then an override only applies if its condition holds without.
    pub open: Met,
}

/// Something that may be written.
#[derive(Clone, Copy)]
pub struct Record<'a> {
    pub target: &'a str,
    pub level: Level,
    /// Whether it is written when there are no overrides.
    pub is_usual: bool,
    /// A span, and not an event. An output for logs has spans too, for what they say about its
    /// records.
    pub is_span: bool,
    /// What it would be put on has no room for more beyond the usual.
    pub is_full: bool,
}

impl Output {
    pub fn signal(&self) -> Signal {
        self.signal
    }

    /// Each output of a process has another one.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Whether to write a record. `find` looks for an override's attributes.
    ///
    /// Of the overrides that are about it, the one that asks for the most detail decides. So none
    /// takes away what another one asks for. Without any, it is as usual. What is beyond the
    /// usual has a limit.
    pub fn lets(
        &self,
        state: &State,
        record: Record<'_>,
        find: impl Fn(&Override) -> Found,
    ) -> bool {
        let Record {
            target,
            level,
            is_usual,
            is_span,
            is_full,
        } = record;
        // The spans of an output for logs are written with the records in them, and not by
        // themselves. So nobody asks to be rid of them, and only records are counted.
        let is_context = is_span && self.signal == Signal::Logs;
        if is_context && is_usual {
            return true;
        }
        // Nor are the events on spans, but they do take room.
        let is_counted = is_span == (self.signal == Signal::Traces);
        let overrides = state.overrides();
        let mut holds_back = None;
        for change in overrides.iter() {
            let Some(most) = change.level_for(self.signal, target) else {
                continue;
            };
            let is_wanted = level <= most;
            // It would change nothing.
            if !is_wanted && !is_usual {
                continue;
            }
            // The follower takes it away then, but it could be late, or have failed.
            if change.is_over(state) {
                continue;
            }
            let found = find(change);
            if !change.holds(target, found.met, found.open) {
                continue;
            }
            if !is_wanted {
                holds_back = holds_back.or(Some(change));
                continue;
            }
            if is_usual {
                return true;
            }
            let has_room = !is_full && self.has_room(state);
            if !has_room {
                change.count(self, &Count::Skipped);
            } else if is_counted {
                change.count(self, &Count::Added);
            }
            return has_room;
        }
        if let Some(change) = holds_back {
            if is_counted {
                change.count(self, &Count::Removed);
            }
        }
        is_usual && holds_back.is_none()
    }

    fn has_room(&self, state: &State) -> bool {
        let second = state.started.elapsed().as_secs() << 32;
        let limit = u64::from(state.extra_per_second);
        // Its new name, `try_update`, needs a recent Rust.
        #[allow(deprecated)]
        let taken = self.window.fetch_update(Relaxed, Relaxed, |window| {
            let used = match window >> 32 == second >> 32 {
                true => window & u64::from(u32::MAX),
                false => 0,
            };
            (used < limit).then_some(second | (used + 1))
        });
        taken.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The thread that ends overrides can fail in a way that nothing catches.
    #[test]
    fn an_override_ends_when_nobody_takes_it_away() {
        let state = State::new("shop", &[]);
        let output = state.output(Signal::Logs);
        let change = |level: &str, end| {
            let levels = serde_json::json!([{"target": "", "level": level}]);
            let asked = serde_json::json!({"name": "x", "uid": "x", "logs": levels});
            let asked = serde_json::from_value(asked).unwrap();
            let change = Arc::new(Override::new(asked, end, &state));
            state.overrides.store(Arc::new(vec![change]));
        };
        let lets = |level, is_usual| {
            let record = Record {
                target: "shop",
                level,
                is_usual,
                is_span: false,
                is_full: false,
            };
            output.lets(&state, record, |_| Found { met: 0, open: 0 })
        };
        for (end, is_changed) in [(u64::MAX, true), (0, false)] {
            change("off", end);
            assert_eq!(lets(Level::Error, true), !is_changed);
            change("debug", end);
            assert_eq!(lets(Level::Debug, false), is_changed);
        }
    }
}
