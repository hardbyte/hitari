//! The same with OpenTelemetry's layers, for a service that writes a lot.

mod common;

use std::time::{Duration, Instant};

use common::{Control, is_in_force, usual};
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::logs::{InMemoryLogExporter, SdkLoggerProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use serde_json::json;
use tracing_subscriber::prelude::*;

const PER_SECOND: u64 = 20_000;
const SECONDS: u64 = 3;

/// One customer in 100 is wanted, which is well under the limit, among far more than the limit.
#[test]
fn one_customer_of_a_busy_service_comes_through_whole() {
    let control = Control::start();
    control.change(json!({"attributes": {"customer.id": "42"}}), 60);
    let dial = Dial::new("shop", usual());
    let (spans, records) = (
        InMemorySpanExporter::default(),
        InMemoryLogExporter::default(),
    );
    let traces = SdkTracerProvider::builder()
        .with_simple_exporter(spans.clone())
        .build();
    let logs = SdkLoggerProvider::builder()
        .with_simple_exporter(records.clone())
        .build();
    let subscriber = tracing_subscriber::registry()
        .with(dial.spans())
        .with(
            tracing_opentelemetry::layer()
                .with_tracer(traces.tracer("shop"))
                .with_filter(dial.filter()),
        )
        .with(OpenTelemetryTracingBridge::new(&logs).with_filter(dial.filter()));
    let _default = subscriber.set_default();
    dial.follow(&control.url);
    control.until(is_in_force);
    spans.reset();
    records.reset();

    // Each request writes 10 records and has one more span than usual.
    let start = Instant::now();
    for request in 0..PER_SECOND * SECONDS / 10 {
        let due = Duration::from_secs_f64((request * 10) as f64 / PER_SECOND as f64);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
        let customer = request % 100;
        tracing::info_span!(target: "shop", "request", customer.id = customer).in_scope(|| {
            tracing::debug_span!(target: "shop", "query").in_scope(|| {
                for _ in 0..10 {
                    tracing::debug!(target: "shop", "detail");
                }
            });
        });
    }
    let wanted = (PER_SECOND * SECONDS / 1000) as usize;
    let records = records.get_emitted_logs().unwrap();
    assert_eq!(records.len(), wanted * 10);
    // They belong to their trace.
    assert!(records.iter().all(|r| r.record.trace_context().is_some()));
    let spans = spans.get_finished_spans().unwrap();
    let queries: Vec<_> = spans.iter().filter(|span| span.name == "query").collect();
    assert_eq!(queries.len(), wanted);
    let request = |id| {
        spans
            .iter()
            .any(|s| s.name == "request" && s.span_context.span_id() == id)
    };
    assert!(queries.iter().all(|query| request(query.parent_span_id)));
    let change = control.until(|change| change["added"] == wanted * 10);
    assert_eq!(change["skipped"], 0);
}
