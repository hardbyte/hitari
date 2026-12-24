//! Holds back the logs and spans of services that send everything, by the same overrides that
//! Hītari's libraries follow inside a service.
//!
//! It keeps nothing: each export goes on without what is held back, and the service hears what the
//! collector answered. So it can run more than once, and beside each service.
//!
//! It knows less than a library does:
//!
//! - A log record doesn't carry the attributes of the spans around it, so a condition only finds
//!   those of the record itself and of its resource.
//! - A span is sent when it ends, after the spans in it. So when one is held back, those in it keep
//!   a parent that never arrives.
//! - OpenTelemetry's spans have no level. One without the attribute `level` counts as `info`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use hitari_core::{Follower, Found, Level, Levels, Output, Override, Record, Signal, State};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::resource::v1::Resource;

/// Resource attributes with the usual levels of a service, in the syntax of `RUST_LOG`. They can
/// be set without a change of code, in `OTEL_RESOURCE_ATTRIBUTES`.
pub const USUAL: [&str; 2] = ["hitari.usual_logs", "hitari.usual_traces"];
/// Each service has a thread that asks for its overrides. The rest gets the usual levels only.
const MOST_SERVICES: usize = 1000;

/// One service, whichever of its instances sent something.
struct Service {
    state: State,
    /// By [`Signal`].
    usual: [Levels; 2],
    outputs: [Output; 2],
}

pub struct Filter {
    /// Where to ask about overrides.
    control: Option<String>,
    /// What this instance is called there.
    instance: String,
    /// For services that don't say.
    usual: Levels,
    services: Mutex<HashMap<[String; 4], Arc<Service>>>,
    pub received: AtomicU64,
    pub held_back: AtomicU64,
}

fn attribute<'a>(attributes: &'a [KeyValue], name: &str) -> Option<&'a AnyValue> {
    let found = attributes.iter().find(|one| one.key == name);
    found.and_then(|one| one.value.as_ref())
}

fn text<'a>(attributes: &'a [KeyValue], name: &str) -> Option<&'a str> {
    match attribute(attributes, name)?.value.as_ref()? {
        any_value::Value::StringValue(text) => Some(text),
        _ => None,
    }
}

/// Which of an override's tests are met.
fn find(change: &Override, attributes: &[&[KeyValue]]) -> Found {
    let met = change.met(|test| {
        let mut found = attributes.iter().filter_map(|a| attribute(a, &test.name));
        found.any(|value| match &value.value {
            Some(any_value::Value::StringValue(text)) => test.is_met_by(text),
            Some(any_value::Value::BoolValue(value)) => test.is_met_by(&value.to_string()),
            Some(any_value::Value::IntValue(value)) => test.is_met_by(&value.to_string()),
            Some(any_value::Value::DoubleValue(value)) => test.is_met_by(&value.to_string()),
            _ => false,
        })
    });
    Found { met, open: 0 }
}

/// None when the record doesn't say.
fn level(severity: i32) -> Option<Level> {
    match severity {
        1..=4 => Some(Level::Trace),
        5..=8 => Some(Level::Debug),
        9..=12 => Some(Level::Info),
        13..=16 => Some(Level::Warn),
        17..=24 => Some(Level::Error),
        _ => None,
    }
}

impl Service {
    fn lets(&self, signal: Signal, target: &str, level: Level, attributes: &[&[KeyValue]]) -> bool {
        let usual = self.usual[signal as usize].of(target);
        let record = Record {
            target,
            level,
            is_usual: usual.is_some_and(|(_, most)| level <= most),
            is_span: signal == Signal::Traces,
        };
        let output = &self.outputs[signal as usize];
        output.lets(&self.state, record, |change| find(change, attributes))
    }
}

impl Filter {
    pub fn new(control: Option<String>, instance: String, usual: Levels) -> Self {
        Self {
            control,
            instance,
            usual,
            services: Mutex::default(),
            received: AtomicU64::new(0),
            held_back: AtomicU64::new(0),
        }
    }

    fn service(&self, resource: Option<&Resource>) -> Arc<Service> {
        let attributes = resource.map_or(&[][..], |resource| &resource.attributes);
        let of = |name| text(attributes, name).unwrap_or_default().to_owned();
        let key = [
            of("k8s.namespace.name"),
            of("service.name"),
            of(USUAL[0]),
            of(USUAL[1]),
        ];
        let mut services = self.services.lock().unwrap();
        if let Some(service) = services.get(&key) {
            return service.clone();
        }
        let usual = [&key[2], &key[3]].map(|levels| levels.parse().unwrap_or(self.usual.clone()));
        // Nothing needs the exclusions of the libraries, as what carries the telemetry isn't here.
        let mut state = State::new(key[1].clone(), &[]);
        if !key[0].is_empty() {
            state.namespace.clone_from(&key[0]);
        }
        for signal in [Signal::Logs, Signal::Traces] {
            let levels = usual[signal as usize].iter().map(|(target, level)| {
                let start = if target.is_empty() { "" } else { "=" };
                format!("{target}{start}{level}")
            });
            state.set_usual(signal, levels.collect::<Vec<_>>().join(","));
        }
        let outputs = [Signal::Logs, Signal::Traces].map(|signal| state.output(signal));
        let service = Arc::new(Service {
            state,
            usual,
            outputs,
        });
        if services.len() < MOST_SERVICES {
            services.insert(key, service.clone());
            if let Some(control) = &self.control {
                follow(service.clone(), control, self.instance.clone());
            }
        }
        service
    }

    fn count(&self, received: usize, kept: usize) {
        self.received.fetch_add(received as u64, Relaxed);
        self.held_back.fetch_add((received - kept) as u64, Relaxed);
    }

    pub fn logs(&self, request: &mut ExportLogsServiceRequest) {
        for group in &mut request.resource_logs {
            let service = self.service(group.resource.as_ref());
            let resource = group.resource.as_ref().map_or(&[][..], |r| &r.attributes);
            for scope in &mut group.scope_logs {
                let before = scope.log_records.len();
                let target = scope.scope.as_ref().map_or("", |scope| &scope.name);
                scope.log_records.retain(|record| {
                    // As the specification has it for a logger's least severity.
                    let Some(level) = level(record.severity_number) else {
                        return true;
                    };
                    let attributes = [&record.attributes[..], resource];
                    service.lets(Signal::Logs, target, level, &attributes)
                });
                self.count(before, scope.log_records.len());
            }
            group
                .scope_logs
                .retain(|scope| !scope.log_records.is_empty());
        }
        request
            .resource_logs
            .retain(|group| !group.scope_logs.is_empty());
    }

    pub fn spans(&self, request: &mut ExportTraceServiceRequest) {
        for group in &mut request.resource_spans {
            let service = self.service(group.resource.as_ref());
            let resource = group.resource.as_ref().map_or(&[][..], |r| &r.attributes);
            for scope in &mut group.scope_spans {
                let before = scope.spans.len();
                let name = scope.scope.as_ref().map_or("", |scope| &scope.name);
                scope.spans.retain(|span| {
                    // The tracer's name is the same for all spans that come from `tracing`.
                    let target = text(&span.attributes, "target").unwrap_or(name);
                    let level = text(&span.attributes, "level").and_then(|l| l.parse().ok());
                    let level = level.unwrap_or(Level::Info);
                    let attributes = [&span.attributes[..], resource];
                    service.lets(Signal::Traces, target, level, &attributes)
                });
                self.count(before, scope.spans.len());
            }
            group.scope_spans.retain(|scope| !scope.spans.is_empty());
        }
        request
            .resource_spans
            .retain(|group| !group.scope_spans.is_empty());
    }
}

/// Asks about the overrides of a service for as long as this runs.
fn follow(service: Arc<Service>, control: &str, instance: String) {
    let mut follower = Follower::new(&service.state, control, instance);
    let thread = std::thread::Builder::new().name("hitari-filter".into());
    let started = thread.spawn(move || {
        loop {
            follower.expire(&service.state);
            if let Err(error) = follower.ask(&service.state) {
                tracing::debug!(%error, "No answer from the control service");
            }
            std::thread::sleep(follower.pause(&service.state));
        }
    });
    if let Err(error) = started {
        tracing::warn!(%error, "Overrides can't change the levels of a service");
    }
}
