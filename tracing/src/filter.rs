//! What is let through: the usual, and what overrides change.

use std::sync::Arc;

use hitari_core::{Found, Output, Override, Record};
use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata};
use tracing_log::NormalizeEvent;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

use crate::Shared;
use crate::search::{Search, level, level_filter, possible};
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

    fn lets(&self, metadata: &Metadata<'_>, find: impl Fn(&Override) -> Found) -> bool {
        let record = Record {
            target: metadata.target(),
            level: level(*metadata.level()),
            is_usual: self.is_usual(metadata),
            is_span: metadata.is_span(),
        };
        self.output.lets(&self.shared.state, record, find)
    }

    /// A usual span always stays. Without it, the spans of other services would lose their
    /// place in the trace.
    fn is_kept(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_span() && self.is_usual(metadata)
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
            .filter_map(|change| change.level_for(metadata.target()));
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
            change.level_for(target).is_some_and(|most| own <= most)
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
            .filter_map(|change| change.levels.as_ref()?.most());
        let usual = self.usual.iter().map(|(_, level)| level);
        usual
            .chain(self.usual.default_level())
            .chain(levels.map(level_filter))
            .max()
    }
}
