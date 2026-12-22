//! A service with a `Dial`, and a stand-in for an engine that says what is raised.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hitari_tracing::{Dial, EXTRA};
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::logs::{InMemoryLogExporter, SdkLoggerProvider};
use tracing_subscriber::prelude::*;

struct Engine {
    url: String,
    says: Arc<Mutex<String>>,
    down: Arc<AtomicBool>,
    asked: Arc<Mutex<String>>,
}

impl Engine {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let engine = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            says: Arc::new(Mutex::new("[]".into())),
            down: Arc::default(),
            asked: Arc::default(),
        };
        let (says, down) = (engine.says.clone(), engine.down.clone());
        let asked = engine.asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if down.load(SeqCst) {
                    continue;
                }
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let lines = lines.map_while(Result::ok);
                let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
                asked.lock().unwrap().clone_from(&head[0]);
                let body = says.lock().unwrap().clone();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        engine
    }

    fn raise(&self, level: &str, targets: &str, seconds: u64) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let end = now.as_secs() + seconds;
        *self.says.lock().unwrap() =
            format!(r#"[{{"level":"{level}","targets":[{targets}],"expiresAt":{end}}}]"#);
    }
}

/// The log records of one service: their text, and whether they are marked as extra.
struct Service {
    logs: SdkLoggerProvider,
    exported: InMemoryLogExporter,
    _default: tracing::subscriber::DefaultGuard,
}

impl Service {
    fn start(dial: &Dial) -> Self {
        let exported = InMemoryLogExporter::default();
        let logs = SdkLoggerProvider::builder()
            .with_log_processor(dial.marker())
            .with_simple_exporter(exported.clone())
            .build();
        let export = OpenTelemetryTracingBridge::new(&logs).with_filter(dial.filter());
        let subscriber = tracing_subscriber::registry().with(export);
        Self {
            logs,
            exported,
            _default: subscriber.set_default(),
        }
    }

    /// What comes out when one event of each kind goes in.
    fn records(&self) -> Vec<(String, bool)> {
        self.exported.reset();
        tracing::info!(target: "shop", "info");
        tracing::debug!(target: "shop", "debug");
        tracing::debug!(target: "shop::prices", "prices");
        tracing::trace!(target: "shop", "trace");
        tracing::debug!(target: "h2::client", "transport");
        tracing::debug!(target: "opentelemetry_sdk", "exporter");
        self.logs.force_flush().unwrap();
        let records = self.exported.get_emitted_logs().unwrap();
        let records = records.iter().map(|log| {
            let extra = log
                .record
                .attributes_iter()
                .any(|(key, _)| key.as_str() == EXTRA);
            let body = format!("{:?}", log.record.body().unwrap());
            (body.split('"').nth(1).unwrap().to_owned(), extra)
        });
        records.collect()
    }

    fn until(&self, expected: &[(&str, bool)]) {
        let expected: Vec<_> = expected.iter().map(|(b, e)| (b.to_string(), *e)).collect();
        let start = Instant::now();
        while self.records() != expected {
            let took = start.elapsed();
            assert!(took < Duration::from_secs(12), "{:?}", self.records());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

const USUAL: (&str, bool) = ("info", false);

#[test]
fn a_boost_raises_the_level_and_ends_without_the_engines() {
    let engine = Engine::start();
    let dial = Dial::new("the shop", "info".parse().unwrap());
    let service = Service::start(&dial);
    engine.raise("debug", "", 7);
    let start = Instant::now();
    dial.follow(&engine.url);
    service.until(&[USUAL, ("debug", true), ("prices", true)]);
    let asked = engine.asked.lock().unwrap().clone();
    assert!(
        asked.starts_with("GET /levels?service=the%20shop&instance="),
        "{asked}"
    );
    engine.down.store(true, SeqCst);
    service.until(&[USUAL]);
    assert!(start.elapsed() > Duration::from_secs(5));
}

#[test]
fn a_boost_can_name_the_parts_to_raise() {
    let engine = Engine::start();
    let dial = Dial::new("shop", "info".parse().unwrap());
    let service = Service::start(&dial);
    engine.raise("debug", r#""shop::prices","h2","opentelemetry""#, 60);
    dial.follow(&engine.url);
    service.until(&[USUAL, ("prices", true), ("transport", true)]);
    // It ended early.
    *engine.says.lock().unwrap() = "[]".into();
    service.until(&[USUAL]);
}

#[test]
fn a_boost_lets_through_only_so_much_and_never_less_than_usual() {
    let engine = Engine::start();
    let dial = Dial::new("shop", "info".parse().unwrap()).with_extra_per_second(10);
    let service = Service::start(&dial);
    engine.raise("trace", "", 60);
    dial.follow(&engine.url);
    service.until(&[USUAL, ("debug", true), ("prices", true), ("trace", true)]);
    std::thread::sleep(Duration::from_secs(1));
    service.exported.reset();
    let start = Instant::now();
    for _ in 0..500 {
        tracing::info!(target: "shop", "info");
        tracing::trace!(target: "shop", "trace");
    }
    let records = service.exported.get_emitted_logs().unwrap();
    let extra = |log: &opentelemetry_sdk::logs::in_memory_exporter::LogDataWithResource| {
        log.record
            .attributes_iter()
            .any(|(key, _)| key.as_str() == EXTRA)
    };
    let extra = records.iter().filter(|log| extra(log)).count();
    assert_eq!(records.len() - extra, 500);
    let seconds = start.elapsed().as_secs() as usize + 2;
    assert!((10..=10 * seconds).contains(&extra), "{extra}");
}
