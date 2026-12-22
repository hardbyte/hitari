//! OTLP over gRPC, on both sides of the small engine.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsService;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceService;
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use tokio::sync::mpsc;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

use crate::engine::{Engine, Full, Kept};

#[derive(Clone)]
pub struct Receiver(pub Arc<Engine>);

#[tonic::async_trait]
impl TraceService for Receiver {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let accepted = self.0.accept_spans(request.into_inner()).await;
        accepted.map_err(refusal)?;
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl LogsService for Receiver {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let accepted = self.0.accept_logs(request.into_inner()).await;
        accepted.map_err(refusal)?;
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

fn refusal(_: Full) -> Status {
    Status::unavailable("too much waits for a decision")
}

/// Sends on what is kept, and drops a batch that fails for several seconds.
pub async fn forward(engine: Arc<Engine>, mut kept: mpsc::Receiver<Kept>, channel: Channel) {
    let traces = TraceServiceClient::new(channel.clone()).max_encoding_message_size(usize::MAX);
    let logs = LogsServiceClient::new(channel).max_encoding_message_size(usize::MAX);
    let mut batch = Vec::new();
    while kept.recv_many(&mut batch, 200).await > 0 {
        let mut spans = ExportTraceServiceRequest::default();
        let mut records = ExportLogsServiceRequest::default();
        for kept in batch.drain(..) {
            spans.resource_spans.extend(kept.spans);
            records.resource_logs.extend(kept.logs);
        }
        let send_spans = async {
            if !spans.resource_spans.is_empty() {
                let export = || {
                    let (mut client, spans) = (traces.clone(), spans.clone());
                    async move { client.export(spans).await.map(drop) }
                };
                retry(&engine, export).await;
            }
        };
        let send_logs = async {
            if !records.resource_logs.is_empty() {
                let export = || {
                    let (mut client, records) = (logs.clone(), records.clone());
                    async move { client.export(records).await.map(drop) }
                };
                retry(&engine, export).await;
            }
        };
        tokio::join!(send_spans, send_logs);
    }
}

async fn retry<F>(engine: &Engine, export: impl Fn() -> F)
where
    F: Future<Output = Result<(), Status>>,
{
    for attempt in 1.. {
        let Err(error) = export().await else {
            return;
        };
        if attempt == 5 {
            engine.counters.forward_failures.fetch_add(1, Relaxed);
            tracing::error!(%error, "Dropped a batch of what was kept");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100 << attempt)).await;
    }
}
