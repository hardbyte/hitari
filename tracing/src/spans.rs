//! Keeps track of the spans that have attributes which overrides ask for.

use std::cell::RefCell;
use std::sync::Arc;

use hitari_core::{Met, Override};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::registry::LookupSpan;

use crate::Shared;
use crate::search::{Search, possible};

/// What of each override was found on a span and those around it.
#[derive(Clone, Default)]
struct Marks(Vec<(Arc<Override>, Met)>);

/// Another one can get the name of one that is over. What was found is about the old one's tests.
fn is_same(a: &Override, b: &Override) -> bool {
    std::ptr::eq(a, b) || a.asked == b.asked
}

impl Marks {
    fn of(&self, change: &Override) -> Met {
        let mark = self.0.iter().find(|(other, _)| is_same(other, change));
        mark.map_or(0, |(_, met)| *met)
    }

    /// Those of all spans that this thread is in.
    fn around(shared: &Shared) -> Self {
        let overrides = shared.state.overrides();
        let marks = overrides
            .iter()
            .map(|change| (change.clone(), around(change)));
        Self(marks.filter(|(_, met)| *met != 0).collect())
    }

    /// Adds what `visit` finds.
    fn search(&mut self, shared: &Shared, visit: impl Fn(&mut Search<'_>)) {
        for change in shared
            .state
            .overrides()
            .iter()
            .filter(|b| !b.tests().is_empty())
        {
            let before = self.of(change);
            let mut search = Search {
                change,
                met: before,
            };
            visit(&mut search);
            if search.met != before {
                self.0.retain(|(other, _)| !is_same(other, change));
                self.0.push((change.clone(), search.met));
            }
        }
    }
}

thread_local! {
    /// The spans that this thread is in and that are kept track of, innermost last.
    static ENTERED: RefCell<Vec<(Id, Marks)>> = const { RefCell::new(Vec::new()) };
}

/// The override's attributes on the spans that this thread is in. All of them count, as an outer
/// span can get an attribute after an inner one took over what it had.
pub fn around(change: &Override) -> Met {
    ENTERED.with_borrow(|entered| {
        let marks = entered.iter().map(|(_, marks)| marks.of(change));
        marks.fold(0, |all, met| all | met)
    })
}

pub fn layer<S>(shared: Arc<Shared>) -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let wanted = Wanted(shared.clone());
    Spans(shared).with_filter(wanted)
}

struct Spans(Arc<Shared>);

impl<S> Layer<S> for Spans
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        let mut marks = if let Some(parent) = attributes.parent() {
            let parent = context.span(parent);
            parent.and_then(|parent| parent.extensions().get::<Marks>().cloned())
        } else if attributes.is_contextual() {
            Some(Marks::around(&self.0))
        } else {
            None
        }
        .unwrap_or_default();
        marks.search(&self.0, |search| attributes.record(search));
        if let Some(span) = context.span(id) {
            span.extensions_mut().insert(marks);
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        let Some(span) = context.span(id) else {
            return;
        };
        let mut extensions = span.extensions_mut();
        let Some(marks) = extensions.get_mut::<Marks>() else {
            return;
        };
        marks.search(&self.0, |search| values.record(search));
        // The span usually records while it is entered.
        ENTERED.with_borrow_mut(|entered| {
            for (_, entry) in entered.iter_mut().filter(|(entry, _)| entry == id) {
                entry.clone_from(marks);
            }
        });
    }

    fn on_enter(&self, id: &Id, context: Context<'_, S>) {
        let span = context.span(id);
        let marks = span.and_then(|span| span.extensions().get::<Marks>().cloned());
        let entry = (id.clone(), marks.unwrap_or_default());
        ENTERED.with_borrow_mut(|entered| entered.push(entry));
    }

    fn on_exit(&self, id: &Id, _: Context<'_, S>) {
        ENTERED.with_borrow_mut(|entered| {
            if let Some(last) = entered.iter().rposition(|(entry, _)| entry == id) {
                entered.remove(last);
            }
        });
    }
}

/// Only the spans that can have a wanted attribute, and those inside of such spans. The latter
/// carry it to other threads.
struct Wanted(Arc<Shared>);

impl Wanted {
    fn is_idle(&self) -> bool {
        !self
            .0
            .state
            .overrides()
            .iter()
            .any(|b| !b.tests().is_empty())
    }
}

impl<S> Filter<S> for Wanted {
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        match metadata.is_span() && !self.is_idle() {
            true => Interest::sometimes(),
            false => Interest::never(),
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        metadata.is_span()
            && !self.is_idle()
            && (ENTERED.with_borrow(|entered| !entered.is_empty())
                || self
                    .0
                    .state
                    .overrides()
                    .iter()
                    .any(|b| possible(b, metadata) != 0))
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(match self.is_idle() {
            true => LevelFilter::OFF,
            false => LevelFilter::TRACE,
        })
    }
}
