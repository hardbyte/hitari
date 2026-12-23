//! What is let through: the usual, and what overrides add.

use std::sync::Arc;

use hitari_core::{Output, Override};
use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata};
use tracing_log::NormalizeEvent;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

use crate::Shared;
use crate::search::{Search, covers, level_filter, possible};
use crate::spans::around;

/// See [`Dial::filter`](crate::Dial::filter).
pub struct DialFilter {
    shared: Arc<Shared>,
    usual: Targets,
    output: Output,
}

impl DialFilter {
    pub(crate) fn new(shared: Arc<Shared>, usual: Targets) -> Self {
        Self {
            output: shared.state.output(),
            shared,
            usual,
        }
    }

    fn is_usual(&self, metadata: &Metadata<'_>) -> bool {
        self.usual.would_enable(metadata.target(), metadata.level())
    }

    /// Lets something through for the first override that wants it, unless that is over the
    /// limit.
    fn add(&self, metadata: &Metadata<'_>, wants: impl Fn(&Override) -> bool) -> bool {
        // Outputs for logs are asked about spans too, so spans say nothing about what was
        // written.
        let is_counted = !metadata.is_span();
        let state = &self.shared.state;
        self.output
            .add(state, is_counted, |o| covers(o, metadata) && wants(o))
    }
}

impl<S> Filter<S> for DialFilter {
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        let overrides = self.shared.state.overrides();
        if self.is_usual(metadata) {
            Interest::always()
        } else if overrides.iter().any(|change| covers(change, metadata)) {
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
        let overrides = self.shared.state.overrides();
        overrides.iter().any(|change| {
            covers(change, metadata) && change.is_met(around(change) | possible(change, metadata))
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
        let overrides = self.shared.state.overrides();
        let usual = self.usual.iter().map(|(_, level)| level);
        usual
            .chain(self.usual.default_level())
            .chain(overrides.iter().filter_map(|o| o.level).map(level_filter))
            .max()
    }
}
