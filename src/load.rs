//! A load generator and a counting destination, for the tests and to compare engines
//! under the same load.
//!
//! Each trace's kind is written into its ID, so the destination knows what it was sent
//! without being told.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::{
    LogsService, LogsServiceServer,
};
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    ResourceSpans, ScopeSpans, Span, Status as SpanStatus,
};
use serde::Serialize;
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Server};
use tonic::{Request, Response, Status};

use crate::policy::{records, spans};

const SPANS: u64 = 10;
/// Log records with each trace. The last one is an error if the trace is.
const RECORDS: u64 = 3;
/// Traces for each log record without one.
const LOOSE: u64 = 10;
/// The trace ID's first byte: a plain trace, one with an error, or one for customer 42.
const PLAIN: u8 = 1;
const ERROR: u8 = 2;
const CUSTOMER: u8 = 3;

fn text(value: &str) -> Option<AnyValue> {
    Some(AnyValue {
        value: Some(any_value::Value::StringValue(value.into())),
    })
}

fn attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: text(value),
        ..Default::default()
    }
}

fn shop() -> Option<Resource> {
    Some(Resource {
        attributes: vec![attribute("service.name", "shop")],
        ..Default::default()
    })
}

/// Bytes 1 to 4 hold the second it was made, 5 to 8 the number, and the rest is random.
fn trace(number: u64, at: SystemTime) -> Vec<Span> {
    let kind = match number % 100 {
        0 => ERROR,
        1 => CUSTOMER,
        _ => PLAIN,
    };
    let nanos = at.duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    let mixed = (number ^ nanos).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93);
    let mut id = vec![kind];
    id.extend(((nanos / 1_000_000_000) as u32).to_be_bytes());
    id.extend((number as u32).to_be_bytes());
    id.extend(&(mixed ^ mixed >> 29).to_be_bytes()[..7]);
    (0..SPANS)
        .map(|index| Span {
            trace_id: id.clone(),
            span_id: (number * SPANS + index + 1).to_be_bytes().to_vec(),
            parent_span_id: if index == 0 {
                Vec::new()
            } else {
                (number * SPANS + index).to_be_bytes().to_vec()
            },
            name: if index == 0 {
                "GET /books/{id}".into()
            } else {
                format!("step-{index}")
            },
            start_time_unix_nano: nanos - 20_000_000,
            end_time_unix_nano: nanos,
            attributes: vec![
                attribute("customer.id", if kind == CUSTOMER { "42" } else { "7" }),
                attribute("http.request.method", "GET"),
                attribute("url.path", &format!("/books/{number}")),
                attribute(
                    "db.query.text",
                    "SELECT id, title, author FROM books WHERE id = $1",
                ),
                attribute("server.address", "db.example.internal"),
            ],
            status: (kind == ERROR && index == SPANS - 1).then(|| SpanStatus {
                code: 2,
                message: "failed".into(),
            }),
            ..Default::default()
        })
        .collect()
}

fn trace_records(trace: &[Span]) -> impl Iterator<Item = LogRecord> {
    let kind = trace[0].trace_id[0];
    (1..=RECORDS).map(move |index| {
        let is_error = kind == ERROR && index == RECORDS;
        let (severity_text, body) = match is_error {
            true => ("ERROR", "could not read the book"),
            false => ("INFO", "read the book"),
        };
        LogRecord {
            time_unix_nano: trace[0].end_time_unix_nano,
            severity_text: severity_text.into(),
            body: text(body),
            trace_id: trace[0].trace_id.clone(),
            span_id: trace[0].span_id.clone(),
            attributes: vec![attribute("code.namespace", "shop::books")],
            ..Default::default()
        }
    })
}

/// What [`generate`] did.
#[derive(Debug, Serialize)]
pub struct Sent {
    pub traces: u64,
    pub lost_batches: u64,
    pub slowest_export_ms: u128,
}

/// Sends traces and logs for some seconds. Like a collector that routes by trace ID, it sends all
/// of a trace to the same one of `targets`.
pub async fn generate(targets: &[String], rate: u64, seconds: u64) -> anyhow::Result<Sent> {
    let clients = targets
        .iter()
        .map(|target| Ok(Channel::from_shared(target.clone())?.connect_lazy()));
    let clients = clients.collect::<anyhow::Result<Vec<_>>>()?;
    let sent = Arc::new(Mutex::new(Sent {
        traces: rate * seconds,
        lost_batches: 0,
        slowest_export_ms: 0,
    }));
    let mut ticks = tokio::time::interval(Duration::from_millis(100));
    let mut tasks = tokio::task::JoinSet::new();
    let mut number = 0;
    while number < rate * seconds {
        ticks.tick().await;
        let at = SystemTime::now();
        let mut batches = vec![(Vec::new(), Vec::new()); clients.len()];
        for _ in 0..rate / 10 {
            let spans = trace(number, at);
            let target = usize::from(spans[0].trace_id[15]) % clients.len();
            batches[target].1.extend(trace_records(&spans));
            if number % LOOSE == 0 {
                batches[target].1.push(LogRecord {
                    severity_text: "INFO".into(),
                    body: text("heartbeat"),
                    ..Default::default()
                });
            }
            batches[target].0.extend(spans);
            number += 1;
        }
        for (client, (spans, records)) in clients.iter().zip(&batches) {
            // Logs often arrive first, because SDKs send spans when they end.
            for records in records.chunks(500) {
                let client = LogsServiceClient::new(client.clone());
                let request = ExportLogsServiceRequest {
                    resource_logs: vec![ResourceLogs {
                        resource: shop(),
                        scope_logs: vec![ScopeLogs {
                            log_records: records.to_vec(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                };
                let export = move || {
                    let (mut client, request) = (client.clone(), request.clone());
                    async move { client.export(request).await.is_ok() }
                };
                tasks.spawn(retry(export, sent.clone()));
            }
            for spans in spans.chunks(500) {
                let client = TraceServiceClient::new(client.clone());
                let request = ExportTraceServiceRequest {
                    resource_spans: vec![ResourceSpans {
                        resource: shop(),
                        scope_spans: vec![ScopeSpans {
                            spans: spans.to_vec(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                };
                let export = move || {
                    let (mut client, request) = (client.clone(), request.clone());
                    async move { client.export(request).await.is_ok() }
                };
                tasks.spawn(retry(export, sent.clone()));
            }
        }
    }
    while tasks.join_next().await.is_some() {}
    let sent = Arc::into_inner(sent).expect("the exports are over");
    Ok(sent.into_inner().unwrap())
}

/// Retries for a while before giving up, as an SDK or a collector would.
async fn retry<F: Future<Output = bool>>(export: impl Fn() -> F, sent: Arc<Mutex<Sent>>) {
    let started = Instant::now();
    for attempt in 0..8 {
        if export().await {
            let mut sent = sent.lock().unwrap();
            sent.slowest_export_ms = sent.slowest_export_ms.max(started.elapsed().as_millis());
            return;
        }
        tokio::time::sleep(Duration::from_millis(100 << attempt)).await;
    }
    sent.lock().unwrap().lost_batches += 1;
}

/// Counts the spans and log records it receives for each trace. The records without a
/// trace are under an empty ID.
#[derive(Clone, Default)]
pub struct Sink(Arc<Mutex<HashMap<Vec<u8>, Received>>>);

#[derive(Clone, Copy, Default)]
struct Received {
    spans: u64,
    records: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Arrived {
    /// Whole traces, by kind.
    pub plain: u64,
    pub errors: u64,
    pub customer: u64,
    /// Traces with spans or log records missing or repeated.
    pub incomplete: u64,
    /// Log records of plain traces, whether or not the spans arrived.
    pub plain_logs: u64,
    /// Log records without a trace.
    pub loose_logs: u64,
}

impl Sink {
    pub fn arrived(&self) -> Arrived {
        let mut arrived = Arrived::default();
        for (id, received) in self.0.lock().unwrap().iter() {
            let Some(kind) = id.first() else {
                arrived.loose_logs = received.records;
                continue;
            };
            if *kind == PLAIN {
                arrived.plain_logs += received.records;
            }
            match (received.spans, received.records, *kind) {
                (0, 0..=RECORDS, _) => {}
                (SPANS, RECORDS, ERROR) => arrived.errors += 1,
                (SPANS, RECORDS, CUSTOMER) => arrived.customer += 1,
                (SPANS, RECORDS, _) => arrived.plain += 1,
                _ => arrived.incomplete += 1,
            }
        }
        arrived
    }

    pub async fn serve(self, address: SocketAddr) -> anyhow::Result<()> {
        let traces = TraceServiceServer::new(self.clone())
            .accept_compressed(CompressionEncoding::Gzip)
            .max_decoding_message_size(usize::MAX);
        let logs = LogsServiceServer::new(self)
            .accept_compressed(CompressionEncoding::Gzip)
            .max_decoding_message_size(usize::MAX);
        let server = Server::builder().add_service(traces).add_service(logs);
        Ok(server.serve(address).await?)
    }
}

#[tonic::async_trait]
impl TraceService for Sink {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let mut received = self.0.lock().unwrap();
        for span in request.into_inner().resource_spans.iter().flat_map(spans) {
            received.entry(span.trace_id.clone()).or_default().spans += 1;
        }
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl LogsService for Sink {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let mut received = self.0.lock().unwrap();
        for record in request.into_inner().resource_logs.iter().flat_map(records) {
            let trace = received.entry(record.trace_id.clone()).or_default();
            trace.records += 1;
        }
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}
