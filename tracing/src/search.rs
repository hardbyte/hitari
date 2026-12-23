//! What of `tracing`'s events and spans an override is about.

use std::fmt::{Debug, Display};

use hitari_core::{Level, Met, Override};
use tracing::Metadata;
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;

pub fn level_filter(level: Level) -> LevelFilter {
    match level {
        Level::Off => LevelFilter::OFF,
        Level::Error => LevelFilter::ERROR,
        Level::Warn => LevelFilter::WARN,
        Level::Info => LevelFilter::INFO,
        Level::Debug => LevelFilter::DEBUG,
        Level::Trace => LevelFilter::TRACE,
    }
}

pub fn level(level: tracing::Level) -> Level {
    match level {
        tracing::Level::ERROR => Level::Error,
        tracing::Level::WARN => Level::Warn,
        tracing::Level::INFO => Level::Info,
        tracing::Level::DEBUG => Level::Debug,
        tracing::Level::TRACE => Level::Trace,
    }
}

/// The tests that depend on the fields of something of this kind.
pub fn possible(change: &Override, metadata: &Metadata<'_>) -> Met {
    change.met(|attribute| metadata.fields().field(&attribute.name).is_some())
}

/// Looks for the attributes of an override in the fields of an event or span.
pub struct Search<'a> {
    pub change: &'a Override,
    pub met: Met,
}

impl Search<'_> {
    fn is_about(&self, field: &Field) -> bool {
        let mut tests = self.change.tests().iter();
        tests.any(|test| test.name == field.name())
    }

    fn found(&mut self, field: &Field, value: &str) {
        self.met |= self
            .change
            .met(|attribute| attribute.name == field.name() && attribute.is_met_by(value));
    }

    fn text(&mut self, field: &Field, value: impl Display) {
        if self.is_about(field) {
            self.found(field, &value.to_string());
        }
    }
}

impl Visit for Search<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.found(field, value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if !self.is_about(field) {
            return;
        }
        let value = format!("{value:?}");
        self.found(field, &value);
        // The debug form of text is in quotes.
        if let Some(text) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            self.found(field, &text.replace("\\\"", "\"").replace("\\\\", "\\"));
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.text(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.text(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.text(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.text(field, value);
    }
}
