//! What the two demo services share. They write to standard output, and export traces and logs
//! when `OTLP_ENDPOINT` is set. All of it gets more detailed when an override asks for it.

use std::time::Duration;

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use hitari_opentelemetry::SpanQueues;
use hitari_tracing::Dial;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_http::{HeaderExtractor, HeaderInjector};
use opentelemetry_otlp::{LogExporter, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{BatchSpanProcessor, Sampler, SdkTracerProvider};
use tracing::Instrument;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{fmt, prelude::*};

/// Reads a setting from the environment.
pub fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

/// Sets up logs and traces. `HITARI_URL` is where to ask about overrides.
pub fn telemetry(service: &'static str) -> anyhow::Result<()> {
    let dial = Dial::new(service, setting("RUST_LOG", "info").parse()?);
    let console = fmt::layer().json().with_filter(dial.logs());
    let endpoint = setting("OTLP_ENDPOINT", "");
    // What overrides add has queues and exporters of its own, so that it can't push out the usual.
    let (traces, logs) = if endpoint.is_empty() {
        (None, None)
    } else {
        let resource = Resource::builder().with_service_name(service).build();
        let spans = || -> anyhow::Result<_> {
            let exporter = SpanExporter::builder().with_tonic();
            let exporter = exporter.with_endpoint(&endpoint).build()?;
            Ok(BatchSpanProcessor::builder(exporter).build())
        };
        let traces = SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .with_resource(resource.clone())
            .with_span_processor(SpanQueues::new(&dial, spans()?, spans()?))
            .build();
        let logs = || -> anyhow::Result<_> {
            let exporter = LogExporter::builder().with_tonic();
            let exporter = exporter.with_endpoint(&endpoint).build()?;
            let provider = SdkLoggerProvider::builder().with_resource(resource.clone());
            Ok(provider.with_batch_exporter(exporter).build())
        };
        (Some(traces), Some((logs()?, logs()?)))
    };
    let export_traces = traces.as_ref().map(|traces| {
        tracing_opentelemetry::layer()
            .with_tracer(traces.tracer(service))
            // `SpanQueues` goes by it.
            .with_level(true)
            .with_filter(dial.traces())
    });
    let (usual, added) = match &logs {
        Some((usual, added)) => (Some(usual), Some(added)),
        None => (None, None),
    };
    let usual = usual.map(OpenTelemetryTracingBridge::new);
    let added = added.map(OpenTelemetryTracingBridge::new);
    tracing_subscriber::registry()
        .with(dial.spans())
        .with(console)
        .with(export_traces)
        .with(usual.map(|layer| layer.with_filter(dial.logs().without_extra())))
        .with(added.map(|layer| layer.with_filter(dial.logs().only_extra())))
        .init();
    let levels = setting("HITARI_URL", "");
    if !levels.is_empty() {
        dial.follow(&levels);
        // Then an override also shows how the service starts.
        dial.wait(Duration::from_secs(1));
    }
    if let Some(traces) = traces {
        opentelemetry::global::set_tracer_provider(traces);
    }
    // It stops exporting when it is dropped.
    std::mem::forget(logs);
    Ok(())
}

/// Puts each request in a span that continues the caller's trace.
pub async fn server_span(request: Request, next: Next) -> Response {
    let parent = TraceContextPropagator::new().extract(&HeaderExtractor(request.headers()));
    let route = request.extensions().get::<MatchedPath>();
    let route = route.map_or("unknown", |route| route.as_str());
    let customer = request.headers().get("x-customer-id");
    let span = tracing::info_span!(
        "request",
        otel.name = format!("{} {route}", request.method()),
        otel.kind = "server",
        otel.status_code = tracing::field::Empty,
        url.path = request.uri().path(),
        customer.id = customer.and_then(|value| value.to_str().ok()),
        http.response.status_code = tracing::field::Empty,
    );
    let _ = span.set_parent(parent);
    let response = next.run(request).instrument(span.clone()).await;
    let status = response.status();
    span.record("http.response.status_code", status.as_u16());
    if status.is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    response
}

/// The current trace context, to send with a request.
pub fn context_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    let context = tracing::Span::current().context();
    TraceContextPropagator::new().inject_context(&context, &mut HeaderInjector(&mut headers));
    headers
}
