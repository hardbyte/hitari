//! A load generator and a counting destination, for the tests and to compare engines
//! under the same load.
//!
//! Each trace's kind is written into its ID, so the destination knows what it was sent
//! without being told.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{
    ResourceSpans, ScopeSpans, Span, Status as SpanStatus,
};
use serde::Serialize;
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Server};
use tonic::{Request, Response, Status};

use crate::policy::spans;

const SPANS: u64 = 10;
/// The trace ID's first byte: a plain trace, one with an error, or one for customer 42.
const PLAIN: u8 = 1;
const ERROR: u8 = 2;
const CUSTOMER: u8 = 3;

fn attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.into())),
        }),
        ..Default::default()
    }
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

/// What [`generate`] did.
#[derive(Debug, Serialize)]
pub struct Sent {
    pub traces: u64,
    pub lost_batches: u64,
    pub slowest_export_ms: u128,
}

/// Sends traces for some seconds. Like a collector that routes by trace ID, it sends all
/// of a trace to the same one of `targets`.
pub async fn generate(targets: &[String], rate: u64, seconds: u64) -> anyhow::Result<Sent> {
    let clients = targets.iter().map(|target| {
        let channel = Channel::from_shared(target.clone())?.connect_lazy();
        Ok(TraceServiceClient::new(channel))
    });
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
        let mut batches = vec![Vec::new(); clients.len()];
        for _ in 0..rate / 10 {
            let spans = trace(number, at);
            let target = usize::from(spans[0].trace_id[15]) % clients.len();
            batches[target].extend(spans);
            number += 1;
        }
        for (client, batch) in clients.iter().zip(&batches) {
            for spans in batch.chunks(500) {
                tasks.spawn(export(client.clone(), spans.to_vec(), sent.clone()));
            }
        }
    }
    while tasks.join_next().await.is_some() {}
    let sent = Arc::into_inner(sent).expect("the exports are over");
    Ok(sent.into_inner().unwrap())
}

/// Retries for a while before giving up, as an SDK or a collector would.
async fn export(mut client: TraceServiceClient<Channel>, spans: Vec<Span>, sent: Arc<Mutex<Sent>>) {
    let request = ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![attribute("service.name", "shop")],
                ..Default::default()
            }),
            scope_spans: vec![ScopeSpans {
                spans,
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let started = Instant::now();
    for attempt in 0..8 {
        if client.export(request.clone()).await.is_ok() {
            let mut sent = sent.lock().unwrap();
            sent.slowest_export_ms = sent.slowest_export_ms.max(started.elapsed().as_millis());
            return;
        }
        tokio::time::sleep(Duration::from_millis(100 << attempt)).await;
    }
    sent.lock().unwrap().lost_batches += 1;
}

/// Counts the spans it receives for each trace.
#[derive(Clone, Default)]
pub struct Sink(Arc<Mutex<HashMap<Vec<u8>, u64>>>);

/// Whole traces that arrived, by kind, and those with spans missing or repeated.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Arrived {
    pub plain: u64,
    pub errors: u64,
    pub customer: u64,
    pub incomplete: u64,
}

impl Sink {
    pub fn arrived(&self) -> Arrived {
        let mut arrived = Arrived::default();
        for (id, spans) in self.0.lock().unwrap().iter() {
            let count = match (*spans == SPANS, id[0]) {
                (false, _) => &mut arrived.incomplete,
                (true, ERROR) => &mut arrived.errors,
                (true, CUSTOMER) => &mut arrived.customer,
                (true, _) => &mut arrived.plain,
            };
            *count += 1;
        }
        arrived
    }

    pub async fn serve(self, address: SocketAddr) -> anyhow::Result<()> {
        let service = TraceServiceServer::new(self)
            .accept_compressed(CompressionEncoding::Gzip)
            .max_decoding_message_size(usize::MAX);
        Ok(Server::builder()
            .add_service(service)
            .serve(address)
            .await?)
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
            *received.entry(span.trace_id.clone()).or_default() += 1;
        }
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}
