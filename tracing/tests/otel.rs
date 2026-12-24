//! The same with OpenTelemetry's layers, for a service that writes a lot.

mod common;

use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Control, Output, is, is_in_force, levels, usual};
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{InMemoryLogExporter, LogBatch, LogExporter, SdkLoggerProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use serde_json::json;
use tracing_subscriber::{fmt, prelude::*};

const PER_SECOND: u64 = 20_000;
const SECONDS: u64 = 3;

/// One customer in 100 is wanted, which is well under the limit, among far more than the limit.
#[test]
fn one_customer_of_a_busy_service_comes_through_whole() {
    let control = Control::start();
    let changes = json!({"traces": levels("debug"), "when": is("customer.id", "42")});
    control.change(changes, 60);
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
                .with_filter(dial.traces()),
        )
        .with(OpenTelemetryTracingBridge::new(&logs).with_filter(dial.logs()));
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
    let change = control.until(|change| change["logsAdded"] == wanted * 10);
    // Its spans also hold what was logged in them, which isn't counted twice.
    assert_eq!(change["spansAdded"], wanted);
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
        .with(OpenTelemetryTracingBridge::new(&usual_logs).with_filter(dial.logs().without_extra()))
        .with(OpenTelemetryTracingBridge::new(&extra_logs).with_filter(dial.logs().only_extra()));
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

/// Two layers that export traces don't know each other's spans.
#[test]
#[should_panic(expected = "Only a filter for logs can be split")]
fn a_filter_for_traces_cannot_be_split() {
    let _ = Dial::new("shop", usual()).traces().without_extra();
}

/// A service that writes logs and exports traces, and what comes out of one request.
struct Both {
    logs: Output,
    traces: InMemorySpanExporter,
    control: Control,
    _default: tracing::subscriber::DefaultGuard,
    _dial: Dial,
}

impl Both {
    fn start() -> Self {
        let (control, logs) = (Control::start(), Output::default());
        control.ask_every.store(1, SeqCst);
        let traces = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(traces.clone())
            .build();
        let dial = Dial::new("shop", usual());
        let writer = logs.clone();
        let text = fmt::layer()
            .with_writer(move || writer.clone())
            .without_time()
            .with_level(false)
            .with_target(false)
            .with_ansi(false)
            .with_filter(dial.logs());
        let spans = tracing_opentelemetry::layer().with_tracer(provider.tracer("shop"));
        let subscriber = tracing_subscriber::registry()
            .with(dial.spans())
            .with(text)
            .with(spans.with_filter(dial.traces()));
        let both = Self {
            logs,
            traces,
            control,
            _default: subscriber.set_default(),
            _dial: dial,
        };
        both._dial.follow(&both.control.url);
        both
    }

    fn set(&self, changes: serde_json::Value) {
        *self.control.says.lock().unwrap() = json!([]);
        let start = Instant::now();
        while self.control.asked.lock().unwrap()["overrides"] != json!([]) {
            assert!(start.elapsed() < Duration::from_secs(12));
            std::thread::sleep(Duration::from_millis(20));
        }
        self.control.change(changes, 60);
        self.control.until(is_in_force);
    }

    /// The first word of each line, and each span with the one around it and its events.
    fn request(&self) -> (String, String) {
        self.logs.take();
        self.traces.reset();
        tracing::info_span!(target: "shop", "request").in_scope(|| {
            tracing::info_span!(target: "shop", "handler").in_scope(|| {
                tracing::info!(target: "shop", "info");
                tracing::debug_span!(target: "shop", "query").in_scope(|| {
                    tracing::debug!(target: "shop", "debug");
                    tracing::info_span!(target: "shop", "send").in_scope(|| {});
                });
            });
        });
        let spans = self.traces.get_finished_spans().unwrap();
        let name = |id| {
            let around = spans.iter().find(|s| s.span_context.span_id() == id);
            around.map_or("-", |span| span.name.as_ref())
        };
        let mut said: Vec<_> = spans
            .iter()
            .map(|span| {
                let events: Vec<_> = span.events.iter().map(|e| e.name.as_ref()).collect();
                let around = name(span.parent_span_id);
                format!("{}<{around}[{}]", span.name, events.join(","))
            })
            .collect();
        said.sort();
        let lines = self.logs.take();
        let lines = lines.iter().map(|line| line.trim_end_matches(':'));
        (lines.collect::<Vec<_>>().join(" "), said.join(" "))
    }
}

#[test]
fn levels_for_logs_and_for_traces_never_change_the_other() {
    let service = Both::start();
    let usual_traces = "handler<request[info] request<-[] send<handler[]";
    let none = json!(null);
    let usually = service.request();
    assert_eq!(usually.1, usual_traces);
    let lines = usually.0;

    // The default of the stand-in is logs at debug.
    service.set(json!({}));
    let (logs, traces) = service.request();
    assert_eq!(traces, usual_traces);
    assert_ne!(logs, lines);
    let change = service.control.until(|change| change["logsAdded"] == 1);
    assert_eq!(
        (&change["spansAdded"], &change["skipped"]),
        (&json!(0), &json!(0))
    );

    service.set(json!({"logs": levels("off")}));
    assert_eq!(service.request(), (String::new(), usual_traces.into()));

    service.set(json!({"logs": none, "traces": levels("debug")}));
    let more = "handler<request[info] query<handler[debug] request<-[] send<query[]";
    assert_eq!(service.request(), (lines.clone(), more.into()));
    let change = service.control.until(|change| change["spansAdded"] == 1);
    assert_eq!(
        (&change["logsAdded"], &change["skipped"]),
        (&json!(0), &json!(0))
    );

    service.set(json!({"logs": none, "traces": levels("warn")}));
    assert_eq!(service.request(), (lines.clone(), String::new()));
    service.control.until(|change| change["spansRemoved"] == 3);
    let asked = service.control.asked.lock().unwrap().clone();
    assert_eq!(asked["usualTraces"], "quiet=warn,info");
}

/// The spans in one that is held back belong to the one around it.
#[test]
fn a_span_can_be_held_back_alone() {
    let service = Both::start();
    let only = json!({"traces": levels("shop::noisy=off"), "logs": null});
    service.set(only);
    service.traces.reset();
    tracing::info_span!(target: "shop", "request").in_scope(|| {
        tracing::info_span!(target: "shop::noisy", "loop").in_scope(|| {
            tracing::info_span!(target: "shop", "send").in_scope(|| {});
        });
    });
    let spans = service.traces.get_finished_spans().unwrap();
    let names: Vec<_> = spans.iter().map(|span| span.name.as_ref()).collect();
    assert_eq!(names, ["send", "request"]);
    assert_eq!(spans[0].parent_span_id, spans[1].span_context.span_id());
}

/// OpenTelemetry keeps the first 128 events of a span.
#[test]
fn added_events_take_no_place_of_the_usual_ones_on_a_span() {
    let service = Both::start();
    service.set(json!({"logs": null, "traces": levels("shop=debug")}));
    service.traces.reset();
    tracing::info_span!(target: "shop", "request").in_scope(|| {
        // A span that isn't made. Its events are put on the one around it.
        tracing::debug_span!(target: "other", "quiet").in_scope(|| {
            for _ in 0..200 {
                tracing::debug!(target: "shop", "detail");
            }
        });
        tracing::error!(target: "shop", "failed");
        // The next one has room of its own.
        tracing::info_span!(target: "shop", "inner").in_scope(|| {
            tracing::debug!(target: "shop", "detail");
        });
    });
    let spans = service.traces.get_finished_spans().unwrap();
    let events = |name| {
        let span = spans.iter().find(|span| span.name == name).unwrap();
        span.events
            .iter()
            .map(|e| e.name.as_ref())
            .collect::<Vec<_>>()
    };
    let request = events("request");
    assert_eq!(request.len(), 65);
    assert_eq!(request.last(), Some(&"failed"));
    assert_eq!(events("inner"), ["detail"]);
    service
        .control
        .until(|change| change["skipped"] == 200 - 64);
}
