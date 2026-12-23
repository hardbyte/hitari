//! The same with OpenTelemetry's layers, for a service that writes a lot.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Control, is, is_in_force, usual};
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{InMemoryLogExporter, LogBatch, LogExporter, SdkLoggerProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use serde_json::json;
use tracing_subscriber::prelude::*;

const PER_SECOND: u64 = 20_000;
const SECONDS: u64 = 3;

/// One customer in 100 is wanted, which is well under the limit, among far more than the limit.
#[test]
fn one_customer_of_a_busy_service_comes_through_whole() {
    let control = Control::start();
    control.change(json!({"when": is("customer.id", "42")}), 60);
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

/// A collector that takes nothing until it is let go.
#[derive(Clone, Debug, Default)]
struct Stuck {
    gate: Arc<Mutex<()>>,
    kept: InMemoryLogExporter,
}

impl LogExporter for Stuck {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        drop(self.gate.lock().unwrap());
        self.kept.export(batch).await
    }
}

/// OpenTelemetry's queue has room for 2,048 records, and drops the rest.
#[test]
fn what_an_override_adds_takes_no_place_of_the_usual_in_a_queue_of_its_own() {
    const USUAL: usize = 1_500;
    let control = Control::start();
    control.change(json!({}), 60);
    let dial = Dial::new("shop", usual());
    let (usual, extra) = (Stuck::default(), Stuck::default());
    let provider = |exporter: &Stuck| {
        let provider = SdkLoggerProvider::builder();
        provider.with_batch_exporter(exporter.clone()).build()
    };
    let (usual_logs, extra_logs) = (provider(&usual), provider(&extra));
    let subscriber = tracing_subscriber::registry()
        .with(
            OpenTelemetryTracingBridge::new(&usual_logs).with_filter(dial.filter().without_extra()),
        )
        .with(OpenTelemetryTracingBridge::new(&extra_logs).with_filter(dial.filter().only_extra()));
    let _default = subscriber.set_default();
    dial.follow(&control.url);
    control.until(is_in_force);
    for logs in [&usual_logs, &extra_logs] {
        logs.force_flush().unwrap();
    }
    usual.kept.reset();
    extra.kept.reset();

    let stuck = (usual.gate.lock().unwrap(), extra.gate.lock().unwrap());
    for _ in 0..USUAL {
        tracing::info!(target: "shop", "usual");
        tracing::debug!(target: "shop", "extra");
    }
    drop(stuck);
    let levels = |logs: &SdkLoggerProvider, exporter: &Stuck| {
        logs.force_flush().unwrap();
        let records = exporter.kept.get_emitted_logs().unwrap();
        let levels = records.iter().map(|r| r.record.severity_text());
        levels.collect::<Vec<_>>()
    };
    assert_eq!(levels(&usual_logs, &usual), [Some("INFO"); USUAL]);
    let extra = levels(&extra_logs, &extra);
    assert!(extra.len() >= 1_000, "{}", extra.len());
    assert!(extra.iter().all(|level| *level == Some("DEBUG")));
}
