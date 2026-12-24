//! A collector for the measurements in `bench/`. It counts what arrives, and can be slow.
//!
//! `POST /delay/{milliseconds}` makes each answer take so long, and `GET /` gives the counts.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::*;
use opentelemetry_proto::tonic::collector::logs::v1::*;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::*;
use opentelemetry_proto::tonic::collector::trace::v1::*;
use prost::Message;
use serde_json::{Value, json};
use tonic::{Request, Response, Status};

#[derive(Default)]
struct Seen {
    delay: u64,
    bytes: usize,
    /// By severity, and by target.
    logs: BTreeMap<i32, u64>,
    targets: BTreeMap<String, u64>,
    spans: HashSet<Vec<u8>>,
    parents: Vec<Vec<u8>>,
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Seen>>);

impl Sink {
    async fn wait(&self) {
        let delay = self.0.lock().unwrap().delay;
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

#[tonic::async_trait]
impl LogsService for Sink {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        self.wait().await;
        let mut seen = self.0.lock().unwrap();
        seen.bytes += request.get_ref().encoded_len();
        for scope in request
            .into_inner()
            .resource_logs
            .into_iter()
            .flat_map(|r| r.scope_logs)
        {
            let target = scope.scope.map(|scope| scope.name).unwrap_or_default();
            *seen.targets.entry(target).or_default() += scope.log_records.len() as u64;
            for record in scope.log_records {
                *seen.logs.entry(record.severity_number).or_default() += 1;
            }
        }
        Ok(Response::new(Default::default()))
    }
}

#[tonic::async_trait]
impl TraceService for Sink {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.wait().await;
        let mut seen = self.0.lock().unwrap();
        seen.bytes += request.get_ref().encoded_len();
        let groups = request.into_inner().resource_spans.into_iter();
        for span in groups.flat_map(|r| r.scope_spans).flat_map(|s| s.spans) {
            seen.spans.insert(span.span_id);
            if !span.parent_span_id.is_empty() {
                seen.parents.push(span.parent_span_id);
            }
        }
        Ok(Response::new(Default::default()))
    }
}

async fn counts(State(sink): State<Sink>) -> axum::Json<Value> {
    let seen = sink.0.lock().unwrap();
    let lost = seen
        .parents
        .iter()
        .filter(|parent| !seen.spans.contains(*parent));
    axum::Json(json!({
        "bytes": seen.bytes, "logs": seen.logs, "targets": seen.targets,
        "spans": seen.spans.len(), "children": seen.parents.len(), "orphans": lost.count(),
    }))
}

#[tokio::main]
async fn main() {
    let sink = Sink::default();
    let app = axum::Router::new()
        .route("/", get(counts))
        .route(
            "/delay/{ms}",
            post(async |State(sink): State<Sink>, Path(ms): Path<u64>| {
                sink.0.lock().unwrap().delay = ms;
            }),
        )
        .with_state(sink.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:4318")
        .await
        .unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let server = tonic::transport::Server::builder()
        .add_service(LogsServiceServer::new(sink.clone()))
        .add_service(TraceServiceServer::new(sink));
    server
        .serve("127.0.0.1:4317".parse().unwrap())
        .await
        .unwrap();
}
