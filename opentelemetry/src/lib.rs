//! Gives the spans that Hītari's overrides add a queue of their own.
//!
//! OpenTelemetry's batch processor has room for 2,048 spans, and drops the rest. When the
//! collector is slow, the spans that an override adds can take the place of the usual ones. With
//! [`SpanQueues`] they can't, as each of the two has its own processor and exporter:
//!
//! ```no_run
//! # use hitari_tracing::Dial;
//! # use opentelemetry::trace::TracerProvider;
//! # use opentelemetry_sdk::trace::InMemorySpanExporter;
//! # fn exporter() -> InMemorySpanExporter { InMemorySpanExporter::default() }
//! use hitari_opentelemetry::SpanQueues;
//! use opentelemetry_sdk::trace::{BatchSpanProcessor, SdkTracerProvider};
//! use tracing_subscriber::prelude::*;
//!
//! let dial = Dial::new("shop", "info".parse().unwrap());
//! let usual = BatchSpanProcessor::builder(exporter()).build();
//! let added = BatchSpanProcessor::builder(exporter()).build();
//! let provider = SdkTracerProvider::builder()
//!     .with_span_processor(SpanQueues::new(&dial, usual, added))
//!     .build();
//! let traces = tracing_opentelemetry::layer()
//!     .with_tracer(provider.tracer("shop"))
//!     .with_level(true);
//! tracing_subscriber::registry()
//!     .with(dial.spans())
//!     .with(traces.with_filter(dial.traces()))
//!     .init();
//! ```
//!
//! **The layer needs `with_level(true)`,** as here. The level of a span, and its target, say whether
//! it is a usual one. Without them, all spans count as usual.
//!
//! The spans of both queues are in the same traces. When an added span is dropped, a usual one inside
//! it has a parent that is missing.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use hitari_tracing::Dial;
use opentelemetry::Context;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{Span, SpanData, SpanProcessor};
use tracing::Level;
use tracing_subscriber::filter::Targets;

/// Sends each span to one of two processors once it has ended. See the [crate's
/// documentation](crate).
#[derive(Debug)]
pub struct SpanQueues<U, A> {
    levels: Targets,
    usual: U,
    added: A,
    is_told: AtomicBool,
}

impl<U: SpanProcessor, A: SpanProcessor> SpanQueues<U, A> {
    /// `usual` gets the spans that are made at all times, and `added` those that overrides add.
    pub fn new(dial: &Dial, usual: U, added: A) -> Self {
        Self {
            levels: dial.usual().clone(),
            usual,
            added,
            is_told: AtomicBool::new(false),
        }
    }

    /// For a layer whose filter is from [`Dial::traces_with`], with the same levels.
    #[must_use]
    pub fn with_usual(self, levels: Targets) -> Self {
        Self { levels, ..self }
    }

    fn is_usual(&self, span: &SpanData) -> bool {
        // The layer's own come before the fields of the span, which can have the same names.
        let find = |name| {
            let mut all = span.attributes.iter();
            let found = all.find(|attribute| attribute.key.as_str() == name);
            found.map(|attribute| attribute.value.as_str())
        };
        let level = find("level").and_then(|level| level.parse::<Level>().ok());
        match (level, find("target")) {
            (Some(level), Some(target)) => self.levels.would_enable(&target, &level),
            // Not made by `tracing`.
            (None, None) => true,
            _ => {
                if !self.is_told.swap(true, Relaxed) {
                    tracing::warn!(
                        "Spans that overrides add can push out usual ones: the layer of \
                         tracing-opentelemetry needs with_level(true) and with_target(true)"
                    );
                }
                true
            }
        }
    }
}

impl<U: SpanProcessor, A: SpanProcessor> SpanProcessor for SpanQueues<U, A> {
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
        let usual = self.usual.force_flush();
        usual.and(self.added.force_flush())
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
