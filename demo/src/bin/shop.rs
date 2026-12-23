//! `GET /orders/{id}` asks the stock service about each of an order's three items.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Router, middleware};
use hitari_demo::{context_headers, server_span, setting, telemetry};
use tracing::Instrument;

struct Shop {
    client: reqwest::Client,
    stock: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    telemetry("shop")?;
    let shop = Shop {
        client: reqwest::Client::new(),
        stock: setting("STOCK_URL", "http://localhost:3001"),
    };
    tracing::debug!("Starts");
    let app = Router::new()
        .route("/orders/{id}", get(order))
        .layer(middleware::from_fn(server_span))
        .with_state(std::sync::Arc::new(shop));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}

mod prices {
    /// It logs what goes into the price, which is too much to write at all times.
    pub fn price(item: u64) -> u64 {
        let (base, tax) = (100 + item % 7 * 25, 15);
        let price = base + base * tax / 100;
        tracing::debug!(item, price, "Worked out a price");
        tracing::trace!(item, base, tax, "What the price is made of");
        price
    }
}

mod cards {
    /// A module as many services have one: at debug level it logs what nobody should read.
    pub fn pay(total: u64) {
        tracing::debug!(total, card = "4111 1111 1111 1111", "Charges the card");
    }
}

async fn order(
    State(shop): State<std::sync::Arc<Shop>>,
    Path(id): Path<u64>,
) -> Result<String, StatusCode> {
    let mut total = 0;
    for item in id..id + 3 {
        total += prices::price(item);
        let span = tracing::info_span!("GET /stock", otel.kind = "client", item);
        let request = async {
            let request = shop.client.get(format!("{}/stock/{item}", shop.stock));
            request.headers(context_headers()).send().await
        };
        let reply = request.instrument(span).await;
        let reply = reply.map_err(|_| StatusCode::BAD_GATEWAY)?;
        tracing::debug!(item, status = reply.status().as_u16(), "Asked for stock");
        if !reply.status().is_success() {
            tracing::error!(order = id, item, "No answer about the stock");
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    cards::pay(total);
    tracing::info!(order = id, total, "The order is ready");
    Ok(format!("order {id} is ready\n"))
}
