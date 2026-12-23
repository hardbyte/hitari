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

use arc_swap::{ArcSwap, Guard};

pub use condition::{Attribute, Condition, Is, MOST_TESTS, Met, Target, Value};
pub use follow::{Follower, namespace};
pub use level::{Level, Levels};
pub use overrides::{Asked, Cause, Override, Problem, Report};

use overrides::Count;

/// How many records an output gets each second beyond the usual, unless the service says
/// otherwise.
pub const EXTRA_PER_SECOND: u32 = 1000;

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
    /// The usual levels, in the syntax of `RUST_LOG`, for whoever wants to change them.
    pub usual: ArcSwap<String>,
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
            usual: ArcSwap::default(),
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

    pub fn output(&self) -> Output {
        Output {
            index: self.outputs.fetch_add(1, Relaxed),
            window: AtomicU64::new(0),
        }
    }
}

/// Something that records are written to, such as the console. Each has its own limit.
pub struct Output {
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
    /// A span, and not a log record. They are counted apart, as an output for logs is asked about
    /// them too.
    pub is_span: bool,
}

impl Output {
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
        } = record;
        let overrides = state.overrides();
        let mut holds_back = None;
        for change in overrides.iter() {
            let Some(most) = change.level_for(target) else {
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
            let has_room = self.has_room(state);
            change.count(
                self.index,
                match has_room {
                    true if is_span => &Count::Span,
                    true => &Count::Added,
                    false => &Count::Skipped,
                },
            );
            return has_room;
        }
        if let Some(change) = holds_back {
            change.count(self.index, &Count::Removed);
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
