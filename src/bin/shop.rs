//! `GET /orders/{id}` asks the stock service about each of an order's three items.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Router, middleware};
use hitari::{demo, setting};
use tracing::Instrument;

struct Shop {
    client: reqwest::Client,
    stock: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    demo::telemetry("shop")?;
    let shop = Shop {
        client: reqwest::Client::new(),
        stock: setting("STOCK_URL", "http://localhost:3001".to_owned())?,
    };
    let app = Router::new()
        .route("/orders/{id}", get(order))
        .layer(middleware::from_fn(demo::server_span))
        .with_state(std::sync::Arc::new(shop));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// It logs what goes into the price at trace level, which is too much to send at all times.
fn price(item: u64) -> u64 {
    let (base, tax) = (100 + item % 7 * 25, 15);
    let price = base + base * tax / 100;
    tracing::trace!(item, base, tax, price, "Worked out a price");
    price
}

async fn order(
    State(shop): State<std::sync::Arc<Shop>>,
    Path(id): Path<u64>,
) -> Result<String, StatusCode> {
    let mut total = 0;
    for item in id..id + 3 {
        total += price(item);
        let span = tracing::info_span!("GET /stock", otel.kind = "client", item);
        let request = async {
            let request = shop.client.get(format!("{}/stock/{item}", shop.stock));
            request.headers(demo::context_headers()).send().await
        };
        let reply = request.instrument(span).await;
        let reply = reply.map_err(|_| StatusCode::BAD_GATEWAY)?;
        tracing::debug!(item, status = reply.status().as_u16(), "Asked for stock");
        if !reply.status().is_success() {
            tracing::error!(order = id, item, "No answer about the stock");
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    tracing::info!(order = id, total, "The order is ready");
    Ok(format!("order {id} is ready\n"))
}
