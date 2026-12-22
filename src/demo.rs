//! What the two demo services share: every span is exported, and trace context travels
//! with each request.

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::TracerProvider;
use opentelemetry_http::{HeaderExtractor, HeaderInjector};
use opentelemetry_otlp::{SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
use tracing::Instrument;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::prelude::*;

use crate::setting;

/// Sets up tracing. Nothing about sampling is decided here, so it never needs to change.
pub fn trace(service: &'static str) -> anyhow::Result<()> {
    let exporter = SpanExporter::builder()
        .with_tonic()
        .with_endpoint(setting(
            "OTLP_ENDPOINT",
            "http://localhost:4317".to_owned(),
        )?)
        .build()?;
    let provider = SdkTracerProvider::builder()
        .with_sampler(Sampler::AlwaysOn)
        .with_resource(Resource::builder().with_service_name(service).build())
        .with_batch_exporter(exporter)
        .build();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env();
    tracing_subscriber::registry()
        .with(filter.unwrap_or("info,opentelemetry=warn,h2=warn,tonic=warn".into()))
        .with(tracing_opentelemetry::layer().with_tracer(provider.tracer(service)))
        .init();
    opentelemetry::global::set_tracer_provider(provider);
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
