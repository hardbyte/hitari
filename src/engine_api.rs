//! The HTTP API through which the policy service drives an engine.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Path as Segment, Query, Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{Engine, Preview, Recovered, Version};
use crate::policy::{Baseline, PolicySet, now};
use crate::setting;
use crate::tempo::{self, Job, Progress};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Apply {
    /// A version on trial is not saved, as it may be what crashes the engine. Without
    /// another order in this time, the engine goes back to the version before.
    trial_seconds: Option<u64>,
}

struct App {
    engine: Arc<Engine>,
    file: PathBuf,
    /// What was in force before the trial that is going on.
    before_trial: Mutex<Option<Version>>,
    /// Tells the policy service that an engine restarted.
    started: u64,
    raised: Mutex<HashMap<(String, String), Raised>>,
    /// By the version of the policies that they are for.
    look_backs: Mutex<BTreeMap<u64, Arc<Mutex<Progress>>>>,
}

/// The last time that an instance of a service was told to raise its level.
struct Raised {
    at: Instant,
    /// The policies that said so.
    version: u64,
}

/// Services ask every 5 seconds. One that was not heard of for longer than this stopped, or
/// asks another engine now.
const HEARD_OF_FOR: Duration = Duration::from_secs(16);
/// Anyone can ask, under any name.
const MOST_INSTANCES: usize = 10_000;
const LONGEST_INSTANCE: usize = 64;
/// How many look-backs in Tempo to remember.
const LOOK_BACKS: usize = 20;

type Shared = State<Arc<App>>;
type Reply<T> = Result<Json<T>, (StatusCode, String)>;

/// The version to start with: the newest of the engine's own copy and, if there is one, the
/// copy in `FIRST_POLICIES`. So it does not depend on the control plane being up. Without
/// either, it is version 0 with only a baseline.
pub fn load(file: &Path) -> anyhow::Result<Version> {
    let first: PathBuf = setting("FIRST_POLICIES", String::new())?.into();
    let read = |file: &Path| {
        let bytes = std::fs::read(file).ok()?;
        serde_json::from_slice(&bytes)
            .inspect_err(|error| tracing::warn!(%error, "Ignored the saved policies"))
            .ok()
    };
    let saved: [Option<Version>; 2] = [read(file), read(&first)];
    let newest = saved
        .into_iter()
        .flatten()
        .max_by_key(|saved| saved.version);
    Ok(newest.unwrap_or(Version {
        version: 0,
        set: PolicySet {
            baseline: Baseline::from_env()?,
            ..PolicySet::default()
        },
    }))
}

pub fn router(engine: Arc<Engine>, file: PathBuf) -> Router {
    let started = SystemTime::now().duration_since(UNIX_EPOCH);
    let app = App {
        engine,
        file,
        before_trial: Mutex::default(),
        started: started.map_or(0, |elapsed| elapsed.as_millis() as u64),
        raised: Mutex::default(),
        look_backs: Mutex::default(),
    };
    let app = Arc::new(app);
    // Services ask this, and have no token. It says nothing about who asked, or why.
    let levels = Router::new()
        .route("/levels", get(levels))
        .with_state(app.clone());
    Router::new()
        .route("/status", get(status))
        .route("/version", put(apply))
        .route("/preview", post(preview))
        .route("/look-back", post(look_back))
        .route("/look-back/{version}", post(look_back_in_tempo))
        .with_state(app)
        .layer(middleware::from_fn(check_token))
        .route("/ready", get(async || "ready"))
        .merge(levels)
}

/// With `API_TOKEN` set, everything but `/ready` and `/levels` asks for it.
async fn check_token(headers: HeaderMap, request: Request, next: Next) -> Response {
    static TOKEN: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("API_TOKEN").ok());
    let given = headers.get(AUTHORIZATION).map(HeaderValue::as_bytes);
    match &*TOKEN {
        Some(token) if given != Some(format!("Bearer {token}").as_bytes()) => {
            StatusCode::UNAUTHORIZED.into_response()
        }
        _ => next.run(request).await,
    }
}

fn internal(error: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

fn describe(app: &App) -> Json<Value> {
    let mut raised: HashMap<String, HashMap<String, u64>> = HashMap::new();
    {
        let mut all = app.raised.lock().unwrap();
        all.retain(|_, last| last.at.elapsed() < HEARD_OF_FOR);
        for ((service, instance), last) in &*all {
            let instances = raised.entry(service.clone()).or_default();
            instances.insert(instance.clone(), last.version);
        }
    }
    let look_backs = app.look_backs.lock().unwrap();
    let look_backs: BTreeMap<u64, Progress> = look_backs
        .iter()
        .map(|(version, progress)| (*version, progress.lock().unwrap().clone()))
        .collect();
    Json(json!({
        "started": app.started,
        "version": app.engine.current.load().version,
        "onTrial": app.before_trial.lock().unwrap().is_some(),
        "counters": app.engine.counters,
        "decidedBy": *app.engine.hits.lock().unwrap(),
        "raised": raised,
        "lookBacks": look_backs,
    }))
}

async fn status(State(app): Shared) -> Json<Value> {
    describe(&app)
}

#[derive(Deserialize)]
struct Asking {
    service: String,
    /// Any text that no other instance of the service sends.
    #[serde(default)]
    instance: String,
}

/// What boosts ask of a service itself. A trial doesn't show here, because the service would
/// get another answer from each engine.
async fn levels(State(app): Shared, Query(asking): Query<Asking>) -> Json<Value> {
    let before_trial = app.before_trial.lock().unwrap();
    let current = app.engine.current.load();
    let version = before_trial.as_ref().unwrap_or(&current);
    let Asking { service, instance } = asking;
    let raises = version.set.raises(&service, now());
    // Only services that a boost names are remembered, so callers can't add others.
    if !raises.is_empty() && instance.len() <= LONGEST_INSTANCE {
        let mut raised = app.raised.lock().unwrap();
        let key = (service, instance);
        if raised.len() < MOST_INSTANCES || raised.contains_key(&key) {
            let last = Raised {
                at: Instant::now(),
                version: version.version,
            };
            raised.insert(key, last);
        }
    }
    Json(json!(raises))
}

/// Replies with the status right after the change, for a canary to be measured from.
async fn apply(
    State(app): Shared,
    Query(Apply { trial_seconds }): Query<Apply>,
    Json(version): Json<Version>,
) -> Reply<Value> {
    version
        .set
        .validate()
        .map_err(|error| (StatusCode::UNPROCESSABLE_ENTITY, error))?;
    let mut before = app.before_trial.lock().unwrap();
    if let Some(seconds) = trial_seconds {
        before.get_or_insert_with(|| app.engine.current.load().as_ref().clone());
        tokio::spawn(end_trial(app.clone(), version.version, seconds));
    } else {
        *before = None;
        // A disk that is full must not keep a change from being applied.
        let bytes = serde_json::to_vec(&version).map_err(internal)?;
        let temporary = app.file.with_extension("tmp");
        let saved = std::fs::write(&temporary, bytes);
        let saved = saved.and_then(|()| std::fs::rename(&temporary, &app.file));
        if let Err(error) = saved {
            tracing::warn!(%error, "Could not save the policies for the next start");
        }
    }
    tracing::info!(version = version.version, "Applied policies");
    app.engine.apply(version);
    drop(before);
    Ok(describe(&app))
}

async fn end_trial(app: Arc<App>, version: u64, seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let mut before = app.before_trial.lock().unwrap();
    if app.engine.current.load().version == version
        && let Some(before) = before.take()
    {
        tracing::warn!(
            version,
            "Nobody ended the trial, so the version before is back"
        );
        app.engine.apply(before);
    }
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

/// Starts to look back in Tempo, one at a time. `/status` tells how far it is.
async fn look_back_in_tempo(
    State(app): Shared,
    Segment(version): Segment<u64>,
    Json(job): Json<Job>,
) -> Reply<Value> {
    {
        let mut look_backs = app.look_backs.lock().unwrap();
        let is_busy = look_backs
            .values()
            .any(|progress| !progress.lock().unwrap().done);
        if is_busy {
            return Err((StatusCode::CONFLICT, "another one is going on".into()));
        }
        while look_backs.len() >= LOOK_BACKS {
            look_backs.pop_first();
        }
        let progress = Arc::default();
        look_backs.insert(version, Arc::clone(&progress));
        tokio::spawn(tempo::look_back(app.engine.clone(), job, progress));
    }
    Ok(describe(&app))
}
