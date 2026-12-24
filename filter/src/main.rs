//! An OTLP receiver that sends on what [`Filter`] lets through.
//!
//! `LISTEN` is where services send to, `OTLP_ENDPOINT` the collector, `HITARI_URL` the control
//! service, and `USUAL` the levels of services that don't say.

use std::sync::Arc;

use hitari_filter::Filter;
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
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status};

#[derive(Clone)]
struct Receiver {
    filter: Arc<Filter>,
    collector: Channel,
}

#[tonic::async_trait]
impl LogsService for Receiver {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let mut logs = request.into_inner();
        self.filter.logs(&mut logs);
        if logs.resource_logs.is_empty() {
            return Ok(Response::new(Default::default()));
        }
        let mut collector = LogsServiceClient::new(self.collector.clone());
        collector.export(logs).await
    }
}

#[tonic::async_trait]
impl TraceService for Receiver {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        let mut spans = request.into_inner();
        self.filter.spans(&mut spans);
        if spans.resource_spans.is_empty() {
            return Ok(Response::new(Default::default()));
        }
        let mut collector = TraceServiceClient::new(self.collector.clone());
        collector.export(spans).await
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let setting = |name: &str, default: &str| std::env::var(name).unwrap_or(default.to_owned());
    let control = Some(setting("HITARI_URL", "")).filter(|url| !url.is_empty());
    let usual = setting("USUAL", "info").parse();
    let usual = usual.map_err(anyhow::Error::msg)?;
    let instance = setting("HOSTNAME", "hitari-filter");
    let collector = Endpoint::from_shared(setting("OTLP_ENDPOINT", "http://localhost:4317"))?;
    let receiver = Receiver {
        filter: Arc::new(Filter::new(control, instance, usual)),
        collector: collector.connect_lazy(),
    };
    Server::builder()
        .add_service(LogsServiceServer::new(receiver.clone()))
        .add_service(TraceServiceServer::new(receiver))
        .serve(setting("LISTEN", "0.0.0.0:4327").parse()?)
        .await?;
    Ok(())
}
