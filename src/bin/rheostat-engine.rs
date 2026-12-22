//! The small engine: OTLP in on 4317, decisions, OTLP out.

use std::path::PathBuf;

use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceServiceServer;
use rheostat::engine::{Config, Engine};
use rheostat::{engine_api, otlp, setting};
use tonic::codec::CompressionEncoding;
use tonic::transport::{Channel, Server};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rheostat::log();
    let forward_to = setting("FORWARD_TO", "http://localhost:4319".to_owned())?;
    let channel = Channel::from_shared(forward_to)?.connect_lazy();
    let file: PathBuf = setting("POLICY_FILE", "engine-policies.json".to_owned())?.into();
    let current = engine_api::load(&file, setting("BASELINE", 5.0)?);
    let (engine, kept) = Engine::start(Config::from_env()?, current);
    tokio::spawn(otlp::forward(engine.clone(), kept, channel));

    let api = tokio::net::TcpListener::bind(setting("API", "0.0.0.0:8080".to_owned())?).await?;
    let router = engine_api::router(engine.clone(), file);
    tokio::spawn(async move { axum::serve(api, router).await });

    let service = TraceServiceServer::new(otlp::Receiver(engine))
        .accept_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(64 << 20);
    Server::builder()
        .add_service(service)
        .serve(setting("LISTEN", "0.0.0.0:4317".to_owned())?.parse()?)
        .await?;
    Ok(())
}
