//! `GET /stock/{item}`. One request in 50 is slow and one in 100 fails.

use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Router, middleware};
use hitari_demo::{server_span, telemetry};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    telemetry("stock")?;
    tracing::debug!("Starts");
    let app = Router::new()
        .route("/stock/{item}", get(stock))
        .layer(middleware::from_fn(server_span));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:3001").await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn stock(Path(item): Path<u64>) -> Result<String, StatusCode> {
    query(item).await;
    match rand::random_range(0..100) {
        0 => {
            tracing::error!(item, "Lost the connection to the database");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
        _ => Ok(format!("{item} is in stock\n")),
    }
}

#[tracing::instrument(name = "SELECT stock", fields(otel.kind = "client"))]
async fn query(item: u64) {
    let slow = rand::random_range(0..50) == 0;
    tokio::time::sleep(Duration::from_millis(if slow { 800 } else { 5 })).await;
}
