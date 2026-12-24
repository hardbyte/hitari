//! A processor of spans that gives those that overrides add a queue of their own.

use std::time::Duration;

use opentelemetry::Context;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Span, SpanData, SpanProcessor};
use tracing::Level;
use tracing_subscriber::filter::Targets;

/// Both kinds come from one layer, so they are in the same traces. Each goes to a processor of its
/// own once it has ended. It needs the attributes `level` and `target` of `tracing-opentelemetry`.
#[derive(Debug)]
pub struct Apart<U, A> {
    pub is_usual: Targets,
    pub usual: U,
    pub added: A,
}

impl<U, A> Apart<U, A> {
    fn is_usual(&self, span: &SpanData) -> bool {
        // The layer's own come before the fields of the span, which can have the same names.
        let find = |name| {
            let mut all = span.attributes.iter();
            let found = all.find(|a| a.key.as_str() == name);
            found.map(|a| a.value.as_str())
        };
        let level = find("level").and_then(|level| level.parse::<Level>().ok());
        match (level, find("target")) {
            (Some(level), Some(target)) => self.is_usual.would_enable(&target, &level),
            // Such as one that is made without `tracing`.
            _ => true,
        }
    }
}

impl<U: SpanProcessor, A: SpanProcessor> SpanProcessor for Apart<U, A> {
    fn on_start(&self, span: &mut Span, context: &Context) {
        self.usual.on_start(span, context);
        self.added.on_start(span, context);
    }

    fn on_end(&self, span: SpanData) {
        match self.is_usual(&span) {
            true => self.usual.on_end(span),
            false => self.added.on_end(span),
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.usual.force_flush().and(self.added.force_flush())
    }

    /// The usual ones first, as a service that stops may not have the time for both.
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        let usual = self.usual.shutdown_with_timeout(timeout);
        usual.and(self.added.shutdown_with_timeout(timeout))
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.usual.set_resource(resource);
        self.added.set_resource(resource);
    }
}
