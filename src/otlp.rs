//! OTLP over gRPC, on both sides of the small engine.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceService;
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use tokio::sync::mpsc;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};

use crate::engine::{Engine, Trace};

pub struct Receiver(pub Arc<Engine>);

#[tonic::async_trait]
impl TraceService for Receiver {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        match self.0.accept(request.into_inner()).await {
            Ok(()) => Ok(Response::new(ExportTraceServiceResponse::default())),
            Err(_) => Err(Status::unavailable("too many undecided spans")),
        }
    }
}

/// Sends the kept traces on, and drops a batch that fails for several seconds.
pub async fn forward(engine: Arc<Engine>, mut kept: mpsc::Receiver<Trace>, channel: Channel) {
    let client = TraceServiceClient::new(channel).max_encoding_message_size(usize::MAX);
    let mut batch = Vec::new();
    while kept.recv_many(&mut batch, 200).await > 0 {
        let resource_spans = batch.drain(..).flatten().collect();
        let request = ExportTraceServiceRequest { resource_spans };
        let mut attempt = 0;
        while let Err(error) = client.clone().export(request.clone()).await {
            attempt += 1;
            if attempt == 5 {
                engine.counters.forward_failures.fetch_add(1, Relaxed);
                tracing::error!(%error, "Dropped a batch of kept traces");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100 << attempt)).await;
        }
    }
}
