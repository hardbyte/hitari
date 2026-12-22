//! The HTTP API through which the policy service drives an engine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::engine::{Engine, Preview, Recovered, Version};
use crate::policy::{Baseline, PolicySet};

struct App {
    engine: Arc<Engine>,
    file: PathBuf,
    /// Tells the policy service that an engine restarted.
    started: u64,
}

type Shared = State<Arc<App>>;
type Reply<T> = Result<Json<T>, (StatusCode, String)>;

/// The version saved in `file`, or version 0 with only a baseline. An engine starts from
/// its own copy, so that it does not depend on the policy service being up.
pub fn load(file: &Path, baseline: Baseline) -> Version {
    let saved = std::fs::read(file).ok().and_then(|bytes| {
        serde_json::from_slice(&bytes)
            .inspect_err(|error| tracing::warn!(%error, "Ignored the saved policies"))
            .ok()
    });
    saved.unwrap_or(Version {
        version: 0,
        set: PolicySet {
            baseline,
            ..PolicySet::default()
        },
    })
}

pub fn router(engine: Arc<Engine>, file: PathBuf) -> Router {
    let started = SystemTime::now().duration_since(UNIX_EPOCH);
    let app = App {
        engine,
        file,
        started: started.map_or(0, |elapsed| elapsed.as_millis() as u64),
    };
    Router::new()
        .route("/status", get(status))
        .route("/version", put(apply))
        .route("/preview", post(preview))
        .route("/look-back", post(look_back))
        .with_state(Arc::new(app))
}

fn internal(error: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

fn describe(app: &App) -> Json<Value> {
    Json(json!({
        "started": app.started,
        "version": app.engine.current.load().version,
        "counters": app.engine.counters,
        "decided_by": *app.engine.hits.lock().unwrap(),
    }))
}

async fn status(State(app): Shared) -> Json<Value> {
    describe(&app)
}

/// Replies with the status right after the change, for a canary to be measured from.
async fn apply(State(app): Shared, Json(version): Json<Version>) -> Reply<Value> {
    version
        .set
        .validate()
        .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, error))?;
    let bytes = serde_json::to_vec(&version).map_err(internal)?;
    std::fs::write(&app.file, bytes).map_err(internal)?;
    tracing::info!(version = version.version, "Applied policies");
    app.engine.apply(version);
    Ok(describe(&app))
}

async fn preview(State(app): Shared, Json(set): Json<PolicySet>) -> Reply<Preview> {
    set.validate()
        .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, error))?;
    let preview = tokio::task::spawn_blocking(move || app.engine.preview(&set));
    preview.await.map(Json).map_err(internal)
}

async fn look_back(State(app): Shared) -> Json<Recovered> {
    Json(app.engine.clone().look_back().await)
}
