//! A service with a `Dial`, and a stand-in for the control service.
#![allow(dead_code)] // Each test file uses a part.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hitari_tracing::Dial;
use serde_json::{Value, json};
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{filter::Targets, fmt, fmt::FormatFields};

fn now() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_secs_f64()
}

pub struct Control {
    pub url: String,
    pub says: Arc<Mutex<Value>>,
    pub down: Arc<AtomicBool>,
    /// In seconds.
    pub ask_every: Arc<AtomicU64>,
    pub asked: Arc<Mutex<Value>>,
}

impl Control {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let control = Self {
            url: format!("http://{}/", listener.local_addr().unwrap()),
            says: Arc::new(Mutex::new(json!([]))),
            down: Arc::default(),
            ask_every: Arc::new(5.into()),
            asked: Arc::default(),
        };
        let (says, down) = (control.says.clone(), control.down.clone());
        let asked = control.asked.clone();
        let ask_every = control.ask_every.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if down.load(SeqCst) {
                    continue;
                }
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                *asked.lock().unwrap() = serde_json::from_slice(&body).unwrap();
                let mut overrides = says.lock().unwrap().clone();
                for change in overrides.as_array_mut().unwrap() {
                    let ends_at = change.as_object_mut().unwrap().remove("endsAt").unwrap();
                    change["endsIn"] = json!(ends_at.as_f64().unwrap() - now());
                    change["uid"] = change["name"].clone();
                }
                let body =
                    json!({"askEvery": ask_every.load(SeqCst), "overrides": overrides}).to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        control
    }

    pub fn change(&self, changes: Value, seconds: u64) {
        let mut change = json!({"name": "loud", "logs": levels("debug"),
            "endsAt": now() + seconds as f64});
        for (key, value) in changes.as_object().unwrap() {
            change[key] = value.clone();
        }
        *self.says.lock().unwrap() = json!([change]);
    }

    /// What the service says about the override, once that is so.
    pub fn until(&self, holds: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let asked = self.asked.lock().unwrap().clone();
            let change = asked["overrides"].as_array().and_then(|all| all.first());
            if let Some(change) = change.filter(|change| holds(change)) {
                return change.clone();
            }
            assert!(start.elapsed() < Duration::from_secs(12), "{asked}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Levels as the control service tells them.
pub fn levels(text: &str) -> Value {
    let levels = text.split(',').map(|part| {
        let (target, level) = part.split_once('=').unwrap_or(("", part));
        json!({"target": target, "level": level})
    });
    levels.collect()
}

/// A condition as the control service tells it.
pub fn is(name: &str, value: impl Into<Value>) -> Value {
    json!({"attribute": {"name": name, "is": "equal", "value": value.into()}})
}

/// What a layer wrote.
#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Output {
    /// The first word of each message since the last call.
    pub fn take(&self) -> Vec<String> {
        let text = String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap();
        let words = text.lines().filter_map(|line| line.split(' ').next());
        words.map(str::to_owned).collect()
    }
}

pub struct Service {
    pub dial: Dial,
    pub output: Output,
    _default: Option<DefaultGuard>,
}

pub fn usual() -> Targets {
    "info,quiet=warn".parse().unwrap()
}

impl Service {
    pub fn start(control: &Control) -> Self {
        Self::with(Dial::new("the shop", usual()), control)
    }

    pub fn with(dial: Dial, control: &Control) -> Self {
        Self::build(dial, control, false, None)
    }

    /// For a test that has a process of its own.
    pub fn global(control: &Control) -> Self {
        Self::global_with(control, None)
    }

    pub fn global_dial(dial: Dial, control: &Control) -> Self {
        Self::build(dial, control, true, None)
    }

    pub fn global_with(control: &Control, extra: Option<Fails>) -> Self {
        Self::build(Dial::new("shop", usual()), control, true, extra)
    }

    fn build(dial: Dial, control: &Control, is_global: bool, extra: Option<Fails>) -> Self {
        let output = Output::default();
        let service = Self {
            _default: {
                let writer = output.clone();
                let text = fmt::layer()
                    .with_writer(move || writer.clone())
                    .with_ansi(false)
                    .with_level(false)
                    .with_target(false)
                    .without_time()
                    .event_format(Bare)
                    .with_filter(dial.logs());
                let subscriber = tracing_subscriber::registry().with(dial.spans()).with(text);
                let subscriber = subscriber.with(extra);
                match is_global {
                    true => {
                        subscriber.init();
                        None
                    }
                    false => Some(subscriber.set_default()),
                }
            },
            dial,
            output,
        };
        service.dial.follow(&control.url);
        service
    }

    pub fn until_it_writes(&self, wanted: &[&str]) {
        let start = Instant::now();
        while self.writes() != wanted {
            assert!(start.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// What comes out when one event of each kind goes in.
    pub fn writes(&self) -> Vec<String> {
        self.output.take();
        tracing::info!(target: "shop", "info");
        tracing::debug!(target: "shop", "debug");
        tracing::debug!(target: "shop::prices", "prices");
        tracing::trace!(target: "shop", "trace");
        tracing::debug!(target: "h2::client", "transport");
        tracing::debug!(target: "opentelemetry_sdk", "exporter");
        tracing::trace!(target: "tokio::task::waker", "runtime");
        self.output.take()
    }
}

/// A layer that can't cope with what the library itself logs.
pub struct Fails;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Fails {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        assert_ne!(event.metadata().target(), "hitari_tracing::follow");
    }
}

/// Writes only the message.
pub struct Bare;

impl<S, N> fmt::FormatEvent<S, N> for Bare
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &fmt::FmtContext<'_, S, N>,
        mut writer: fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        context.format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

pub fn is_in_force(change: &Value) -> bool {
    change["uid"] == "loud"
}
