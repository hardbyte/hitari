//! What is let through: the usual, and what overrides add.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata};
use tracing_log::NormalizeEvent;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

use crate::Shared;
use crate::overrides::{Override, Search};
use crate::spans::around;

/// See [`Dial::filter`](crate::Dial::filter).
pub struct DialFilter {
    shared: Arc<Shared>,
    usual: Targets,
    output: usize,
    /// The second it is about, in the upper half, and how much was let through in it.
    window: AtomicU64,
}

impl DialFilter {
    pub(crate) fn new(shared: Arc<Shared>, usual: Targets) -> Self {
        Self {
            output: shared.outputs.fetch_add(1, Relaxed),
            shared,
            usual,
            window: AtomicU64::new(0),
        }
    }

    fn is_usual(&self, metadata: &Metadata<'_>) -> bool {
        self.usual.would_enable(metadata.target(), metadata.level())
    }

    /// Lets something through for the first override that wants it, unless that is over the limit.
    fn add(&self, metadata: &Metadata<'_>, wants: impl Fn(&Override) -> bool) -> bool {
        let overrides = self.shared.overrides.load();
        let change = overrides.iter().find(|b| b.covers(metadata) && wants(b));
        change.is_some_and(|change| {
            let has_room = self.has_room();
            // Outputs for logs are asked about spans too, so spans say nothing about what
            // was written.
            if !(has_room && metadata.is_span()) {
                change.count(self.output, has_room);
            }
            has_room
        })
    }

    fn has_room(&self) -> bool {
        let second = self.shared.started.elapsed().as_secs() << 32;
        let limit = u64::from(self.shared.extra_per_second);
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

impl<S> Filter<S> for DialFilter {
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        let overrides = self.shared.overrides.load();
        if self.is_usual(metadata) {
            Interest::always()
        } else if overrides.iter().any(|change| change.covers(metadata)) {
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        if self.is_usual(metadata) {
            return true;
        }
        if metadata.is_span() {
            return self.add(metadata, |change| change.is_met(around(change)));
        }
        // Its values are not known yet, and this is also called to only ask, so
        // `event_enabled` decides.
        let overrides = self.shared.overrides.load();
        overrides.iter().any(|change| {
            change.covers(metadata) && change.is_met(around(change) | change.possible(metadata))
        })
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        // Those from the `log` crate come under another target.
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        self.is_usual(metadata)
            || self.add(metadata, |change| {
                let met = around(change);
                let mut search = Search { change, met };
                if !change.is_met(met) {
                    event.record(&mut search);
                }
                change.is_met(search.met)
            })
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let overrides = self.shared.overrides.load();
        let usual = self.usual.iter().map(|(_, level)| level);
        usual
            .chain(self.usual.default_level())
            .chain(overrides.iter().map(|change| change.level))
            .max()
    }
}
