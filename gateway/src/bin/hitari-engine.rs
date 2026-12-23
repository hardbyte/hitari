//! The small engine: OTLP in on 4317, decisions, OTLP out.

use std::path::PathBuf;
use std::time::Duration;

use hitari_gateway::engine::{Config, Engine};
use hitari_gateway::{engine_api, otlp, setting};
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsServiceServer;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceServiceServer;
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Server};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    hitari_gateway::log();
    let forward_to = setting("FORWARD_TO", "http://localhost:4319".to_owned())?;
    // A backend that vanished without closing its connection is noticed by its silence.
    let channel = Channel::from_shared(forward_to)?
        .connect_timeout(Duration::from_secs(5))
        .http2_keep_alive_interval(Duration::from_secs(10))
        .keep_alive_timeout(Duration::from_secs(5))
        .connect_lazy();
    let file: PathBuf = setting("POLICY_FILE", "engine-policies.json".to_owned())?.into();
    let current = engine_api::load(&file)?;
    let (engine, kept) = Engine::start(Config::from_env()?, current);
    tokio::spawn(otlp::forward(engine.clone(), kept, channel));

    let api = tokio::net::TcpListener::bind(setting("API", "0.0.0.0:8080".to_owned())?).await?;
    let router = engine_api::router(engine.clone(), file);
    tokio::spawn(async move { axum::serve(api, router).await });

    let receiver = otlp::Receiver(engine);
    let traces = TraceServiceServer::new(receiver.clone())
        .accept_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(64 << 20);
    let logs = LogsServiceServer::new(receiver)
        .accept_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(64 << 20);
    Server::builder()
        .add_service(traces)
        .add_service(logs)
        .serve(setting("LISTEN", "0.0.0.0:4317".to_owned())?.parse()?)
        .await?;
    Ok(())
}
