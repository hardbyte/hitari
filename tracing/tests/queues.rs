//! What overrides add to traces takes no room of the usual spans.

#[path = "common/apart.rs"]
mod apart;
mod common;

use std::sync::{Arc, Mutex};

use apart::Apart;
use common::{Control, is_in_force, levels, usual};
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{
    BatchSpanProcessor, InMemorySpanExporter, SdkTracerProvider, SpanData, SpanExporter,
};
use serde_json::json;
use tracing_subscriber::prelude::*;

/// A collector that takes nothing until it is let go.
#[derive(Clone, Debug, Default)]
struct Stuck {
    gate: Arc<Mutex<()>>,
    kept: InMemorySpanExporter,
}

impl SpanExporter for Stuck {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        drop(self.gate.lock().unwrap());
        self.kept.export(batch).await
    }
}

/// The queue has room for 2,048 spans.
#[test]
fn added_spans_have_a_queue_of_their_own_and_are_in_the_same_traces() {
    const REQUESTS: usize = 700;
    let control = Control::start();
    control.change(json!({"logs": null, "traces": levels("debug")}), 60);
    let dial = Dial::new("shop", usual()).with_extra_per_second(1_000_000);
    let (to_usual, to_added) = (Stuck::default(), Stuck::default());
    let queue = |to: &Stuck| BatchSpanProcessor::builder(to.clone()).build();
    let provider = SdkTracerProvider::builder()
        .with_span_processor(Apart {
            is_usual: usual(),
            usual: queue(&to_usual),
            added: queue(&to_added),
        })
        .build();
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("shop"))
        .with_level(true);
    let subscriber = tracing_subscriber::registry()
        .with(dial.spans())
        .with(layer.with_filter(dial.traces()));
    let _default = subscriber.set_default();
    dial.follow(&control.url);
    control.until(is_in_force);

    let stuck = (to_usual.gate.lock().unwrap(), to_added.gate.lock().unwrap());
    for _ in 0..REQUESTS {
        tracing::info_span!(target: "shop", "request", level = "gold").in_scope(|| {
            tracing::debug_span!(target: "shop", "query").in_scope(|| {
                tracing::info_span!(target: "shop", "send").in_scope(|| {});
                for _ in 0..5 {
                    tracing::debug_span!(target: "shop", "row").in_scope(|| {});
                }
            });
        });
    }
    drop(stuck);
    provider.force_flush().unwrap();
    let usual = to_usual.kept.get_finished_spans().unwrap();
    let added = to_added.kept.get_finished_spans().unwrap();
    let count = |spans: &[SpanData], name| spans.iter().filter(|s| s.name == name).count();
    assert_eq!(count(&usual, "request"), REQUESTS);
    assert_eq!(count(&usual, "send"), REQUESTS);
    assert_eq!(usual.len(), 2 * REQUESTS);
    assert!(
        added.len() >= 2_048 && added.len() < 6 * REQUESTS,
        "{}",
        added.len()
    );
    // An added span is in the usual one, and a usual one in the added one.
    let id = |span: &SpanData| span.span_context.span_id();
    let queries: Vec<_> = added.iter().filter(|s| s.name == "query").collect();
    assert!(!queries.is_empty());
    for query in queries {
        let request = usual
            .iter()
            .find(|s| id(s) == query.parent_span_id)
            .unwrap();
        assert_eq!(request.name, "request");
        assert_eq!(
            request.span_context.trace_id(),
            query.span_context.trace_id()
        );
        assert!(
            usual
                .iter()
                .any(|s| s.name == "send" && s.parent_span_id == id(query))
        );
    }
}

/// A span has room for 128 events. This one shows what is wrong today.
#[test]
#[should_panic(expected = "the usual event is there")]
fn added_events_take_no_place_of_the_usual_ones_on_a_span() {
    let control = Control::start();
    control.change(json!({"logs": null, "traces": levels("debug")}), 60);
    let dial = Dial::new("shop", usual());
    let kept = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(kept.clone())
        .build();
    let layer = tracing_opentelemetry::layer().with_tracer(provider.tracer("shop"));
    let subscriber = tracing_subscriber::registry().with(layer.with_filter(dial.traces()));
    let _default = subscriber.set_default();
    dial.follow(&control.url);
    control.until(is_in_force);
    kept.reset();
    tracing::info_span!(target: "shop", "request").in_scope(|| {
        for _ in 0..200 {
            tracing::debug!(target: "shop", "detail");
        }
        tracing::error!(target: "shop", "failed");
    });
    let spans = kept.get_finished_spans().unwrap();
    let has_it = spans[0].events.iter().any(|e| e.name == "failed");
    assert!(has_it, "the usual event is there");
}
