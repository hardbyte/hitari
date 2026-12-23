//! What is let through: the usual, and what boosts add.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata};
use tracing_log::NormalizeEvent;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

use crate::Shared;
use crate::boost::{Boost, Search};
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

    /// Lets something through for the first boost that wants it, unless that is over the limit.
    fn add(&self, metadata: &Metadata<'_>, wants: impl Fn(&Boost) -> bool) -> bool {
        let boosts = self.shared.boosts.load();
        let boost = boosts.iter().find(|b| b.covers(metadata) && wants(b));
        boost.is_some_and(|boost| {
            let has_room = self.has_room();
            // Outputs for logs are asked about spans too, so spans say nothing about what
            // was written.
            if !(has_room && metadata.is_span()) {
                boost.count(self.output, has_room);
            }
            has_room
        })
    }

    fn has_room(&self) -> bool {
        let second = self.shared.started.elapsed().as_secs() << 32;
        let limit = u64::from(self.shared.extra_per_second);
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
        let boosts = self.shared.boosts.load();
        if self.is_usual(metadata) {
            Interest::always()
        } else if boosts.iter().any(|boost| boost.covers(metadata)) {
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
            return self.add(metadata, |boost| boost.is_met(around(boost)));
        }
        // Its values are not known yet, and this is also called to only ask, so
        // `event_enabled` decides.
        let boosts = self.shared.boosts.load();
        boosts.iter().any(|boost| {
            boost.covers(metadata) && boost.is_met(around(boost) | boost.possible(metadata))
        })
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        // Those from the `log` crate come under another target.
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        self.is_usual(metadata)
            || self.add(metadata, |boost| {
                let met = around(boost);
                let mut search = Search { boost, met };
                if !boost.is_met(met) {
                    event.record(&mut search);
                }
                boost.is_met(search.met)
            })
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let boosts = self.shared.boosts.load();
        let usual = self.usual.iter().map(|(_, level)| level);
        usual
            .chain(self.usual.default_level())
            .chain(boosts.iter().map(|boost| boost.level))
            .max()
    }
}
