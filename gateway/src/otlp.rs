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
use tokio::sync::{Semaphore, mpsc};
use tonic::transport::Channel;
use tonic::{Code, Request, Response, Status};

use crate::engine::{Engine, Full, Kept};

#[derive(Clone)]
pub struct Receiver(pub Arc<Engine>);

#[tonic::async_trait]
impl TraceService for Receiver {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let accepted = self.0.accept_spans(request.into_inner());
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
        let accepted = self.0.accept_logs(request.into_inner());
        accepted.map_err(refusal)?;
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

fn refusal(_: Full) -> Status {
    Status::unavailable("too much waits for a decision")
}

/// The most to put in one export. Receivers take 4 MiB unless configured otherwise.
const BATCH_BYTES: usize = 2 << 20;
/// Exports that go on at the same time.
const EXPORTS: usize = 8;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
const LONGEST_DELAY: Duration = Duration::from_secs(5);

/// Sends on what is kept. While the backend is away it tries again for as long as it
/// takes, and the engine refuses more once its memory is full.
pub async fn forward(
    engine: Arc<Engine>,
    mut kept: mpsc::UnboundedReceiver<Kept>,
    channel: Channel,
) {
    let traces = TraceServiceClient::new(channel.clone()).max_encoding_message_size(usize::MAX);
    let logs = LogsServiceClient::new(channel).max_encoding_message_size(usize::MAX);
    let exports = Arc::new(Semaphore::new(EXPORTS));
    let mut next = None;
    loop {
        let Some(first) = (match next.take() {
            Some(first) => Some(first),
            None => kept.recv().await,
        }) else {
            return;
        };
        let mut bytes = 0;
        let mut spans = ExportTraceServiceRequest::default();
        let mut records = ExportLogsServiceRequest::default();
        let mut taken = Some(first);
        while let Some(kept_one) = taken {
            bytes += kept_one.bytes;
            spans.resource_spans.extend(kept_one.spans);
            records.resource_logs.extend(kept_one.logs);
            taken = kept.try_recv().ok();
            // The size in memory is more than the encoded one, so this errs on the safe side.
            if taken
                .as_ref()
                .is_some_and(|more| bytes + more.bytes > BATCH_BYTES)
            {
                next = taken.take();
            }
        }
        let permit = exports.clone().acquire_owned().await;
        let (engine, traces, logs) = (engine.clone(), traces.clone(), logs.clone());
        tokio::spawn(async move {
            let _permit = permit;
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
            engine.sent(bytes);
        });
    }
}

async fn retry<F>(engine: &Engine, export: impl Fn() -> F)
where
    F: Future<Output = Result<(), Status>>,
{
    let mut delay = Duration::from_millis(100);
    loop {
        let result = tokio::time::timeout(EXPORT_TIMEOUT, export()).await;
        let error = match result {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error,
            Err(_) => Status::deadline_exceeded("the backend did not answer"),
        };
        if !is_temporary(&error) {
            engine.counters.forward_failures.fetch_add(1, Relaxed);
            tracing::error!(%error, "The backend refused a batch, which is dropped");
            return;
        }
        tracing::warn!(%error, ?delay, "Could not forward, and tries again");
        // Spread out, so that engines don't all return at once to a backend that recovers.
        tokio::time::sleep(delay.mul_f64(rand::random_range(0.5..1.0))).await;
        delay = (delay * 2).min(LONGEST_DELAY);
    }
}

/// What the specification calls retryable. A batch that is refused for what is in it would
/// hold up all others, if it was sent again and again.
/// https://opentelemetry.io/docs/specs/otlp/#failures
fn is_temporary(error: &Status) -> bool {
    match error.code() {
        Code::Cancelled
        | Code::DeadlineExceeded
        | Code::Aborted
        | Code::Unavailable
        | Code::DataLoss => true,
        // Too much at once, unless it is the size of the message.
        Code::ResourceExhausted => !error.message().contains("larger than max"),
        // What a client reports for a connection that broke.
        Code::Unknown | Code::Internal => std::error::Error::source(error).is_some(),
        _ => false,
    }
}
