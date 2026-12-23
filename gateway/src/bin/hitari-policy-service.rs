//! The API that people, alerts and agents use to change what is kept.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use hitari_gateway::engine::{Preview, Version};
use hitari_gateway::policy::{Baseline, Decides, Policy, PolicySet};
use hitari_gateway::service::{Changed, Config, Entry, Error, Options, Service};
use hitari_gateway::setting;
use serde_json::{Value, json};

type Shared = State<Arc<Service>>;
type Reply<T> = Result<Json<T>, (StatusCode, Json<Value>)>;

fn refusal(error: Error) -> (StatusCode, Json<Value>) {
    let (status, error) = match error {
        Error::Invalid(error) => (StatusCode::UNPROCESSABLE_ENTITY, error),
        Error::Refused(error) => (StatusCode::CONFLICT, error),
        Error::NotFound(error) => (StatusCode::NOT_FOUND, error),
        Error::Unavailable(error) => (StatusCode::SERVICE_UNAVAILABLE, error),
        Error::Internal(error) => (StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    (status, Json(json!({ "error": error })))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    hitari_gateway::log();
    let tempo = std::env::var("LOOK_BACK_TEMPO").ok();
    let tempo = tempo
        .map(|tempo| serde_json::from_str(&tempo))
        .transpose()?;
    let config = Config {
        engines: setting("ENGINES", "localhost:8080".to_owned())?,
        canary: Duration::from_secs(setting("CANARY_SECONDS", 10)?),
        max_share: setting("MAX_SHARE", 0.5)?,
        file: Some(setting("POLICY_FILE", "policies.json".to_owned())?.into()),
        tempo,
        token: std::env::var("API_TOKEN").ok(),
        last: 0,
    };
    let first = Version {
        version: 1,
        set: PolicySet {
            baseline: Baseline::from_env()?,
            ..PolicySet::default()
        },
    };
    let service = Service::load(config, first)?;
    tokio::spawn(service.clone().run());

    let app = Router::new()
        .route("/policies", get(current))
        .route("/policies/{id}", put(set_policy).delete(remove_policy))
        .route("/baseline/{signal}/{percentage}", put(set_baseline))
        .route("/preview", post(preview))
        .route("/versions", get(versions))
        .route("/versions/{version}/restore", post(restore))
        .with_state(service);
    let listener =
        tokio::net::TcpListener::bind(setting("API", "0.0.0.0:8090".to_owned())?).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn current(State(service): Shared) -> Json<Value> {
    Json(service.current().await)
}

async fn set_policy(
    State(service): Shared,
    Path(id): Path<String>,
    Query(options): Query<Options>,
    Json(policy): Json<Policy>,
) -> Reply<Changed> {
    let change = format!("{} set {id}: {}", policy.owner, policy.reason);
    let edit = |set: &mut PolicySet| {
        set.policies.insert(id, policy);
        Ok(())
    };
    let changed = service.change(change, options, edit).await;
    changed.map(Json).map_err(refusal)
}

async fn remove_policy(
    State(service): Shared,
    Path(id): Path<String>,
    Query(options): Query<Options>,
) -> Reply<Changed> {
    let edit = |set: &mut PolicySet| match set.policies.remove(&id) {
        Some(_) => Ok(()),
        None => Err(Error::NotFound(format!("no policy {id}"))),
    };
    let changed = service.change(format!("removed {id}"), options, edit).await;
    changed.map(Json).map_err(refusal)
}

async fn set_baseline(
    State(service): Shared,
    Path((signal, percentage)): Path<(Decides, f64)>,
    Query(options): Query<Options>,
) -> Reply<Changed> {
    let edit = |set: &mut PolicySet| {
        match signal {
            Decides::Traces => set.baseline.traces = percentage,
            Decides::Logs => set.baseline.logs = percentage,
        }
        Ok(())
    };
    let changed = service
        .change(format!("baseline {signal:?} {percentage}"), options, edit)
        .await;
    changed.map(Json).map_err(refusal)
}

async fn preview(State(service): Shared, Json(set): Json<PolicySet>) -> Reply<Preview> {
    service.preview(&set).await.map(Json).map_err(refusal)
}

async fn versions(State(service): Shared) -> Json<Vec<Entry>> {
    Json(service.versions().await)
}

async fn restore(State(service): Shared, Path(version): Path<u64>) -> Reply<Changed> {
    service.restore(version).await.map(Json).map_err(refusal)
}
