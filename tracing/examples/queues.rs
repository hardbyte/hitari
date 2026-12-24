//! How many usual spans are lost with a slow collector: `queues <none|shared|room|apart> <ms>`.

#[path = "../tests/common/apart.rs"]
mod apart;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use apart::Apart;
use opentelemetry::trace::TracerProvider;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{
    BatchSpanProcessor, SdkTracerProvider, Span, SpanData, SpanExporter, SpanProcessor,
};
use tracing_subscriber::{filter::Targets, prelude::*};

const REQUESTS: usize = 100;
const USUAL: usize = 4;
const ADDED: usize = 10;

/// Answers late, and counts the spans that it got.
#[derive(Clone, Debug, Default)]
struct Slow {
    delay: Duration,
    usual: Arc<AtomicUsize>,
    added: Arc<AtomicUsize>,
    waiting: Arc<AtomicUsize>,
}

impl SpanExporter for Slow {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let added = batch.iter().filter(|s| s.name == "added").count();
        if added > 0 {
            let _ = self
                .waiting
                .fetch_update(SeqCst, SeqCst, |w| Some(w.saturating_sub(added)));
        }
        std::thread::sleep(self.delay);
        self.usual.fetch_add(batch.len() - added, SeqCst);
        self.added.fetch_add(added, SeqCst);
        Ok(())
    }
}

/// Lets added spans take half of a queue that they share.
#[derive(Debug)]
struct Room(Arc<AtomicUsize>, Arc<BatchSpanProcessor>);

impl SpanProcessor for Room {
    fn on_start(&self, _: &mut Span, _: &opentelemetry::Context) {}
    fn on_end(&self, span: SpanData) {
        if self.0.fetch_add(1, SeqCst) < 1_024 {
            self.1.on_end(span);
        } else {
            self.0.fetch_sub(1, SeqCst);
        }
    }
    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }
    fn shutdown_with_timeout(&self, _: Duration) -> OTelSdkResult {
        Ok(())
    }
}

#[derive(Debug)]
struct Shared(Arc<BatchSpanProcessor>);

impl SpanProcessor for Shared {
    fn on_start(&self, _: &mut Span, _: &opentelemetry::Context) {}
    fn on_end(&self, span: SpanData) {
        self.0.on_end(span);
    }
    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }
}

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let (mode, delay) = (args[1].as_str(), args[2].parse().unwrap());
    let slow = Slow {
        delay: Duration::from_millis(delay),
        ..Slow::default()
    };
    let queue = || BatchSpanProcessor::builder(slow.clone()).build();
    let is_usual: Targets = "info".parse().unwrap();
    let provider = SdkTracerProvider::builder();
    let provider = match mode {
        "apart" => provider.with_span_processor(Apart {
            is_usual,
            usual: queue(),
            added: queue(),
        }),
        "room" => {
            let one = Arc::new(queue());
            let added = Room(slow.waiting.clone(), one.clone());
            provider.with_span_processor(Apart {
                is_usual,
                usual: Shared(one),
                added,
            })
        }
        _ => provider.with_span_processor(queue()),
    };
    let provider = provider.build();
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("shop"))
        .with_level(true);
    let _default = tracing_subscriber::registry().with(layer).set_default();
    let requests = REQUESTS * 40;
    let start = Instant::now();
    for request in 0..requests {
        let due = Duration::from_secs_f64(request as f64 / REQUESTS as f64);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
        for _ in 0..USUAL {
            tracing::info_span!("usual").in_scope(|| {});
        }
        for _ in 0..if mode == "none" { 0 } else { ADDED } {
            tracing::debug_span!("added").in_scope(|| {});
        }
    }
    provider
        .shutdown_with_timeout(Duration::from_secs(30))
        .unwrap();
    let lost = |got: &AtomicUsize, of: usize| match of {
        0 => 0.0,
        of => 100.0 * (1.0 - got.load(SeqCst) as f64 / of as f64),
    };
    let added = if mode == "none" { 0 } else { requests * ADDED };
    println!(
        "{mode:7} {delay:5} ms  usual lost {:5.1}%  added lost {:5.1}%",
        lost(&slow.usual, requests * USUAL),
        lost(&slow.added, added)
    );
}
