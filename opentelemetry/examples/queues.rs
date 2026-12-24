//! A busy service whose collector is slow, for `bench/run.sh`: `queues <none|shared|apart> <port>`.
//! `none` is without an override, and `shared` with one queue for all spans.

use std::time::{Duration, Instant};

use hitari_opentelemetry::SpanQueues;
use hitari_tracing::Dial;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{SpanExporter, WithExportConfig};
use opentelemetry_sdk::trace::{BatchSpanProcessor, SdkTracerProvider};
use tracing_subscriber::prelude::*;

const SECONDS: usize = 40;
const REQUESTS_PER_SECOND: usize = 100;
const REQUESTS: usize = SECONDS * REQUESTS_PER_SECOND;
/// For each request.
const USUAL: usize = 4;
const ADDED: usize = 10;

#[tokio::main]
async fn main() {
    let args: Vec<_> = std::env::args().collect();
    let (mode, endpoint) = (args[1].clone(), format!("http://127.0.0.1:{}", args[2]));
    let queue = || {
        let exporter = SpanExporter::builder().with_tonic();
        let exporter = exporter.with_endpoint(&endpoint).build().unwrap();
        BatchSpanProcessor::builder(exporter).build()
    };
    let dial = Dial::new("shop", "info".parse().unwrap());
    let provider = SdkTracerProvider::builder();
    let provider = match mode.as_str() {
        "apart" => provider.with_span_processor(SpanQueues::new(&dial, queue(), queue())),
        _ => provider.with_span_processor(queue()),
    };
    let provider = provider.build();
    let tracer = provider.tracer("shop");
    let work = tokio::task::spawn_blocking(move || {
        let layer = tracing_opentelemetry::layer().with_tracer(tracer);
        // What a filter would let through while an override is in force.
        let subscriber = tracing_subscriber::registry().with(layer.with_level(true));
        let _default = subscriber.set_default();
        let text = "x".repeat(500);
        let start = Instant::now();
        for request in 0..REQUESTS {
            let due = Duration::from_secs_f64(request as f64 / REQUESTS_PER_SECOND as f64);
            std::thread::sleep(due.saturating_sub(start.elapsed()));
            for _ in 0..USUAL {
                tracing::info_span!(target: "shop", "usual-span", text).in_scope(|| {});
            }
            for _ in 0..if mode == "none" { 0 } else { ADDED } {
                tracing::debug_span!(target: "shop", "added-span", text).in_scope(|| {});
            }
        }
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let most = status
            .lines()
            .find(|line| line.starts_with("VmHWM"))
            .unwrap();
        let most = most.trim_start_matches("VmHWM:").trim().to_owned();
        println!(
            "{mode}: made {} usual spans, most memory {most}",
            USUAL * REQUESTS
        );
        provider
            .shutdown_with_timeout(Duration::from_secs(30))
            .unwrap();
    });
    work.await.unwrap();
}
