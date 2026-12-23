//! What Hītari's libraries share: which overrides are in force in this process, what they
//! cover, how much they may add, and asking the control service about them. How a logger or
//! tracer is raised is up to the library for it.

mod follow;
mod overrides;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use arc_swap::{ArcSwap, Guard};

pub use follow::{Follower, namespace};
pub use overrides::{Asked, Level, Met, Override, Report};

/// How many records an output gets each second beyond the usual, unless the service says
/// otherwise.
pub const EXTRA_PER_SECOND: u32 = 1000;

/// What is in force in this process.
pub struct State {
    pub service: String,
    /// The Kubernetes namespace whose overrides are about this service.
    pub namespace: String,
    /// The starts of targets that no override can raise.
    pub never: Vec<String>,
    /// The starts of targets that only an override that names them raises. They are for libraries
    /// that would use up the limit. Those that carry the telemetry are such: each export makes
    /// them log more, which would be exported too.
    pub by_name: Vec<String>,
    pub extra_per_second: u32,
    /// Whether the library looks for attributes on the spans around a record.
    pub has_spans: AtomicBool,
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
            overrides: ArcSwap::default(),
            outputs: AtomicUsize::new(0),
            started: Instant::now(),
        }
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

impl Output {
    /// Lets a record through for the first override that wants it, unless that is over the
    /// limit. `is_counted` is whether to count it when it is let through.
    pub fn add(&self, state: &State, is_counted: bool, wants: impl Fn(&Override) -> bool) -> bool {
        let overrides = state.overrides();
        overrides.iter().find(|o| wants(o)).is_some_and(|wanted| {
            let has_room = self.has_room(state);
            if is_counted || !has_room {
                wanted.count(self.index, has_room);
            }
            has_room
        })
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
