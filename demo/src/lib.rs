//! What the two demo services share. They write to standard output, and export traces and logs
//! when `OTLP_ENDPOINT` is set. All of it gets more detailed when an override asks for it.

use std::time::Duration;

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use hitari_tracing::Dial;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_http::{HeaderExtractor, HeaderInjector};
use opentelemetry_otlp::{LogExporter, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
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
    let console = fmt::layer().json().with_filter(dial.filter());
    let endpoint = setting("OTLP_ENDPOINT", "");
    let (traces, logs) = if endpoint.is_empty() {
        (None, None)
    } else {
        let resource = Resource::builder().with_service_name(service).build();
        let spans = SpanExporter::builder().with_tonic();
        let traces = SdkTracerProvider::builder()
            .with_sampler(Sampler::AlwaysOn)
            .with_resource(resource.clone())
            .with_batch_exporter(spans.with_endpoint(&endpoint).build()?)
            .build();
        let records = LogExporter::builder().with_tonic();
        let logs = SdkLoggerProvider::builder()
            .with_resource(resource)
            .with_batch_exporter(records.with_endpoint(&endpoint).build()?)
            .build();
        (Some(traces), Some(logs))
    };
    let export_traces = traces.as_ref().map(|traces| {
        tracing_opentelemetry::layer()
            .with_tracer(traces.tracer(service))
            .with_filter(dial.filter())
    });
    let export_logs = logs
        .as_ref()
        .map(|logs| OpenTelemetryTracingBridge::new(logs).with_filter(dial.filter()));
    tracing_subscriber::registry()
        .with(dial.spans())
        .with(console)
        .with(export_traces)
        .with(export_logs)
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
