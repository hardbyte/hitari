//! A service for the measurements in `bench/`. Each request writes one usual log record, two usual
//! spans with a detailed one between them, and `DETAIL` records at `debug`.
//!
//! `MODE` is `library`, `everything`, `with-attributes` to copy those of spans to records, `two-queues` for a queue of its own for what is
//! below `info`, or `none` for no telemetry.

use axum::extract::State;
use axum::http::HeaderMap;
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_appender_tracing::layer::{OpenTelemetryTracingBridge, TracingSpanAttributes};
use opentelemetry_otlp::{LogExporter, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{debug, debug_span, info, info_span};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, Targets, filter_fn};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;

fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn logs(endpoint: &str, resource: &Resource) -> SdkLoggerProvider {
    let exporter = LogExporter::builder().with_tonic().with_endpoint(endpoint);
    SdkLoggerProvider::builder()
        .with_resource(resource.clone())
        .with_batch_exporter(exporter.build().unwrap())
        .build()
}

/// The level goes with each span, as nothing in the pipeline knows it otherwise.
fn spans<S>(traces: &SdkTracerProvider) -> impl Layer<S> + use<S>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    let tracer = traces.tracer("shop");
    tracing_opentelemetry::layer()
        .with_level(true)
        .with_tracer(tracer)
}

fn work(detail: usize, customer: &str) -> u64 {
    let request = info_span!("request", customer.id = customer);
    let _request = request.enter();
    let mut total = 0;
    {
        let prices = debug_span!("prices");
        let _prices = prices.enter();
        for item in 0..detail as u64 {
            let price = 100 + std::hint::black_box(item) % 7 * 25;
            debug!(item, price, currency = "NZD", "Worked out a price");
            total += price;
        }
        let stock = info_span!("GET /stock", otel.kind = "client");
        let _stock = stock.enter();
    }
    info!(total, "The order is ready");
    total
}

#[tokio::main]
async fn main() {
    let mode = setting("MODE", "library");
    let endpoint = setting("OTLP_ENDPOINT", "http://127.0.0.1:4317");
    let resource = Resource::builder().with_service_name("shop").build();
    let exporter = SpanExporter::builder()
        .with_tonic()
        .with_endpoint(&endpoint);
    let traces = SdkTracerProvider::builder()
        .with_resource(resource.clone())
        .with_batch_exporter(exporter.build().unwrap())
        .build();
    let usual = logs(&endpoint, &resource);
    let extra = logs(&endpoint, &resource);
    let registry = tracing_subscriber::registry();
    // Such as `debug,h2=off`.
    let all: Targets = setting(
        "ALL",
        "debug,h2=off,hyper=off,tonic=off,tower=off,opentelemetry=off",
    )
    .parse()
    .unwrap();
    match mode.as_str() {
        "library" => {
            let dial = Dial::new("shop", "info".parse().unwrap());
            registry
                .with(dial.spans())
                .with(OpenTelemetryTracingBridge::new(&usual).with_filter(dial.logs()))
                .with(spans(&traces).with_filter(dial.traces()))
                .init();
            dial.follow(&setting("HITARI_URL", "http://127.0.0.1:8080"));
            dial.wait(std::time::Duration::from_secs(1));
        }
        "everything" => registry
            .with(OpenTelemetryTracingBridge::new(&usual).with_filter(all.clone()))
            .with(spans(&traces).with_filter(all))
            .init(),
        // Then a condition finds the attributes of the spans around a record in the pipeline too.
        "with-attributes" => {
            let copied = TracingSpanAttributes::allowlist(["customer.id"]);
            let bridge = OpenTelemetryTracingBridge::builder(&usual);
            let bridge = bridge.with_tracing_span_attributes(copied).build();
            registry
                .with(bridge.with_filter(all.clone()))
                .with(spans(&traces).with_filter(all))
                .init();
        }
        "two-queues" => {
            let extra = OpenTelemetryTracingBridge::new(&extra);
            let is_extra = filter_fn(|metadata| *metadata.level() > tracing::Level::INFO);
            registry
                .with(OpenTelemetryTracingBridge::new(&usual).with_filter(LevelFilter::INFO))
                .with(extra.with_filter(is_extra).with_filter(all.clone()))
                .with(spans(&traces).with_filter(all))
                .init();
        }
        _ => {}
    }
    let detail = setting("DETAIL", "10").parse().unwrap();
    let app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(async |State(detail): State<usize>, headers: HeaderMap| {
                let customer = headers.get("x-customer-id").and_then(|c| c.to_str().ok());
                work(detail, customer.unwrap_or("1")).to_string()
            }),
        )
        .with_state(detail);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}
