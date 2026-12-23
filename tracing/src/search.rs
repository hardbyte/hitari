//! What of `tracing`'s events and spans an override is about.

use std::fmt::{Debug, Display};

use hitari_core::{Level, Met, Override};
use tracing::Metadata;
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;

pub fn level_filter(level: Level) -> LevelFilter {
    match level {
        Level::Error => LevelFilter::ERROR,
        Level::Warn => LevelFilter::WARN,
        Level::Info => LevelFilter::INFO,
        Level::Debug => LevelFilter::DEBUG,
        Level::Trace => LevelFilter::TRACE,
    }
}

fn level(level: tracing::Level) -> Level {
    match level {
        tracing::Level::ERROR => Level::Error,
        tracing::Level::WARN => Level::Warn,
        tracing::Level::INFO => Level::Info,
        tracing::Level::DEBUG => Level::Debug,
        tracing::Level::TRACE => Level::Trace,
    }
}

pub fn covers(change: &Override, metadata: &Metadata<'_>) -> bool {
    change.covers(metadata.target(), level(*metadata.level()))
}

/// The attributes that something of this kind may have.
pub fn possible(change: &Override, metadata: &Metadata<'_>) -> Met {
    change.met(|name, _| metadata.fields().field(name).is_some())
}

/// Looks for the attributes of an override in the fields of an event or span.
pub struct Search<'a> {
    pub change: &'a Override,
    pub met: Met,
}

impl Search<'_> {
    fn found(&mut self, field: &Field, is_value: impl Fn(&str) -> bool) {
        let met = |name: &str, value: &str| field.name() == name && is_value(value);
        self.met |= self.change.met(met);
    }

    fn text(&mut self, field: &Field, found: impl Display) {
        self.found(field, |value| found.to_string() == value);
    }
}

impl Visit for Search<'_> {
    fn record_str(&mut self, field: &Field, found: &str) {
        self.found(field, |value| found == value);
    }

    fn record_debug(&mut self, field: &Field, found: &dyn Debug) {
        // The debug form of text is in quotes.
        self.found(field, |value| {
            let found = format!("{found:?}");
            found == value || found == format!("{value:?}")
        });
    }

    fn record_i64(&mut self, field: &Field, found: i64) {
        self.text(field, found);
    }

    fn record_u64(&mut self, field: &Field, found: u64) {
        self.text(field, found);
    }

    fn record_bool(&mut self, field: &Field, found: bool) {
        self.text(field, found);
    }
}
