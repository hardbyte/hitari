//! What is let through: the usual, and what overrides change.

use std::sync::Arc;

use hitari_core::{Found, Level, Output, Override, Record, Signal};
use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata};
use tracing_log::NormalizeEvent;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

use crate::Shared;
use crate::search::{Search, level, level_filter, possible};
use crate::spans::around;

/// See [`Dial::logs`](crate::Dial::logs) and [`Dial::traces`](crate::Dial::traces).
pub struct DialFilter {
    shared: Arc<Shared>,
    usual: Targets,
    output: Output,
}

impl DialFilter {
    pub(crate) fn new(shared: Arc<Shared>, signal: Signal, usual: Targets) -> Self {
        // The first is what the service itself writes with.
        if shared.state.usual(signal).is_none() {
            shared.state.set_usual(signal, usual.to_string());
        }
        Self {
            output: shared.state.output(signal),
            shared,
            usual,
        }
    }

    fn is_usual(&self, metadata: &Metadata<'_>) -> bool {
        self.usual.would_enable(metadata.target(), metadata.level())
    }

    fn lets(&self, metadata: &Metadata<'_>, find: impl Fn(&Override) -> Found) -> bool {
        let record = Record {
            target: metadata.target(),
            level: level(*metadata.level()),
            is_usual: self.is_usual(metadata),
            is_span: metadata.is_span(),
        };
        self.output.lets(&self.shared.state, record, find)
    }

    /// In logs, the usual spans say where a record comes from, so they always stay.
    fn is_kept(&self, metadata: &Metadata<'_>) -> bool {
        self.output.signal() == Signal::Logs && metadata.is_span() && self.is_usual(metadata)
    }

    /// The level that an override asks for here.
    fn level_for(&self, change: &Override, target: &str) -> Option<Level> {
        change.level_for(self.output.signal(), target)
    }
}

impl<S> Filter<S> for DialFilter {
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        if self.is_kept(metadata) {
            return Interest::always();
        }
        let is_usual = self.is_usual(metadata);
        let own = level(*metadata.level());
        let overrides = self.shared.state.overrides();
        let mut levels = overrides
            .iter()
            .filter_map(|change| self.level_for(change, metadata.target()));
        // Whether one of them may decide otherwise than the usual level.
        if levels.any(|most| (own <= most) != is_usual) {
            Interest::sometimes()
        } else if is_usual {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        if metadata.is_span() {
            // Its own values are not known when it is made.
            let find = |change: &Override| Found {
                met: around(change),
                open: possible(change, metadata),
            };
            return self.is_kept(metadata) || self.lets(metadata, find);
        }
        // Its values are not known yet, and this is also called to only ask, so
        // `event_enabled` decides.
        let (target, own) = (metadata.target(), level(*metadata.level()));
        let is_possible = |change: &Override| {
            self.level_for(change, target)
                .is_some_and(|most| own <= most)
                && change.may_hold(target, around(change), possible(change, metadata))
        };
        self.is_usual(metadata)
            || self
                .shared
                .state
                .overrides()
                .iter()
                .any(|change| is_possible(change))
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        // Those from the `log` crate come under another target.
        let normalized = event.normalized_metadata();
        let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
        self.lets(metadata, |change| {
            let met = around(change);
            let mut search = Search { change, met };
            if !change.tests().is_empty() {
                event.record(&mut search);
            }
            Found {
                met: search.met,
                open: 0,
            }
        })
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let overrides = self.shared.state.overrides();
        let levels = overrides
            .iter()
            .filter_map(|change| change.levels(self.output.signal())?.most());
        let usual = self.usual.iter().map(|(_, level)| level);
        usual
            .chain(self.usual.default_level())
            .chain(levels.map(level_filter))
            .max()
    }
}
