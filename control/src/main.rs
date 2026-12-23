//! The control service. It checks boosts, tells services about those in force, and writes down
//! what became of them. All that lasts is in the Kubernetes API, so it can be replaced at any
//! time.

use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use hitari_control::boosts::{self, Situation, is_in_force, is_over};
use hitari_control::crd::{LevelAllowance, LevelBoost, LevelBoostStatus};
use hitari_control::levels::{Answer, Instances, Question, Raise};
use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, PostParams, Preconditions};
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Resource, ResourceExt};
use serde::de::DeserializeOwned;

const TICK: Duration = Duration::from_secs(1);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Every instance has asked at least once in this time.
const FIRST_ROUND: Duration = Duration::from_secs(10);

struct Control {
    client: Client,
    boosts: Store<LevelBoost>,
    allowances: Store<LevelAllowance>,
    instances: Instances,
    started: Instant,
    /// How long boosts stay after their end.
    retention: Duration,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(filter.unwrap_or_else(|_| "info".into()))
        .init();
    let retention = std::env::var("RETENTION").unwrap_or_else(|_| "3d".into());
    let retention = humantime::parse_duration(&retention).context("RETENTION")?;
    let client = Client::try_default().await?;
    let control = Arc::new(Control {
        boosts: watch(&client),
        allowances: watch(&client),
        client,
        instances: Instances::default(),
        started: Instant::now(),
        retention,
    });
    // An unread resource must not look like a deleted one.
    control.boosts.wait_until_ready().await?;
    control.allowances.wait_until_ready().await?;

    let app = Router::new()
        .route("/levels", post(levels))
        .route("/ready", get(async || "ready"))
        .layer(DefaultBodyLimit::max(64 << 10))
        .with_state(control.clone());
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    tracing::info!("Started");
    let mut stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        served = async { axum::serve(listener, app).await } => served?,
        () = async { loop {
            control.tick().await;
            tokio::time::sleep(TICK).await;
        } } => {}
        _ = stop.recv() => {}
    }
    Ok(())
}

/// Keeps a copy of all resources of a kind.
fn watch<K>(client: &Client) -> Store<K>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + Debug
        + DeserializeOwned
        + Send
        + Sync
        + 'static,
{
    let (store, writer) = reflector::store();
    let events = watcher(Api::<K>::all(client.clone()), watcher::Config::default());
    let mut events = Box::pin(events.default_backoff().reflect(writer));
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let Err(error) = event {
                tracing::warn!(kind = %K::kind(&()), %error, "Cannot watch");
            }
        }
    });
    store
}

async fn levels(
    State(control): State<Arc<Control>>,
    Json(question): Json<Question>,
) -> Result<Json<Answer>, (StatusCode, &'static str)> {
    let now = Timestamp::now();
    let mut raises = Vec::new();
    for boost in control.boosts.state() {
        let is_about = boost.spec.service == question.service
            && boost.namespace().as_ref() == Some(&question.namespace);
        let Some(status) = &boost.status else {
            continue;
        };
        // Without its allowance it is about to end.
        if is_about
            && is_in_force(status, now)
            && let Some(allowance) = control.allowance(&boost)
            && let Some(expires_at) = &status.expires_at
        {
            raises.push(Raise {
                name: boost.name_any(),
                level: boost.spec.level,
                targets: boost.spec.targets.clone(),
                except: allowance.spec.except.clone(),
                attributes: boost.spec.attributes.clone(),
                expires_at: expires_at.0.as_second(),
            });
        }
    }
    raises.sort_by(|a, b| a.name.cmp(&b.name));
    let heard = control.instances.heard(question);
    heard.map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    Ok(Json(Answer { boosts: raises }))
}

impl Control {
    fn allowance(&self, boost: &LevelBoost) -> Option<Arc<LevelAllowance>> {
        let name = &boost.spec.allowance_ref.name;
        let key = ObjectRef::new(name).within(&boost.namespace()?);
        self.allowances.get(&key)
    }

    async fn tick(&self) {
        self.instances.forget_the_quiet();
        let now = Timestamp::now();
        let mut boosts = self.boosts.state();
        // Who asked first goes first.
        boosts.sort_by_key(|boost| (boost.creation_timestamp(), boost.name_any()));
        let holder = |boost: &LevelBoost| {
            let spec = &boost.spec;
            let allowance = spec.allowance_ref.name.clone();
            (boost.namespace(), allowance, spec.requested_by.clone())
        };
        let mut active: HashMap<_, u32> = HashMap::new();
        for boost in &boosts {
            if boost.status.as_ref().is_some_and(|s| is_in_force(s, now)) {
                *active.entry(holder(boost)).or_default() += 1;
            }
        }
        let mut writes = Vec::new();
        for boost in boosts {
            let old = boost.status.clone().unwrap_or_default();
            if is_over(&old) {
                let ended = old.ended_at.as_ref().map_or(now, |at| at.0);
                if now.duration_since(ended).unsigned_abs() > self.retention {
                    writes.push((boost, None));
                }
                continue;
            }
            let namespace = boost.namespace().unwrap_or_default();
            let seen = || {
                let service = &boost.spec.service;
                self.instances.seen(&namespace, service, &boost.name_any())
            };
            let allowance = self.allowance(&boost);
            let count = active.entry(holder(&boost)).or_default();
            let situation = Situation {
                allowance: allowance.as_ref().map(|allowance| &allowance.spec),
                active: *count,
                seen: (self.started.elapsed() > FIRST_ROUND).then(seen),
                now,
            };
            let next = boosts::next(&boost.spec, &old, &situation);
            if is_in_force(&next, now) && !is_in_force(&old, now) {
                *count += 1;
            }
            if next != old || boost.status.is_none() {
                if next.phase != old.phase {
                    let name = ObjectRef::from_obj(&*boost);
                    let (by, phase) = (&boost.spec.requested_by, next.phase);
                    tracing::info!(boost = %name, by, ?phase, why = next.message);
                }
                writes.push((boost, Some(next)));
            }
        }
        futures::stream::iter(writes)
            .for_each_concurrent(10, |(boost, next)| async move {
                let written = tokio::time::timeout(WRITE_TIMEOUT, self.write(&boost, next));
                let error = match written.await {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "no answer".into(),
                };
                let name = ObjectRef::from_obj(&*boost);
                tracing::warn!(boost = %name, error, "Can't write, trying again");
            })
            .await;
    }

    /// Writes the status, or deletes the boost if there is none.
    async fn write(&self, boost: &LevelBoost, next: Option<LevelBoostStatus>) -> kube::Result<()> {
        let namespace = boost.namespace().unwrap_or_default();
        let api: Api<LevelBoost> = Api::namespaced(self.client.clone(), &namespace);
        let name = boost.name_any();
        let written = match next {
            Some(next) => {
                let mut boost = boost.clone();
                boost.status = Some(next);
                // It carries its resource version, so it can't undo what someone else wrote.
                let params = PostParams::default();
                api.replace_status(&name, &params, &boost).await.map(|_| ())
            }
            None => {
                let params = DeleteParams::default().preconditions(Preconditions {
                    uid: boost.uid(),
                    resource_version: None,
                });
                api.delete(&name, &params).await.map(|_| ())
            }
        };
        match written {
            // The copy here is old, and a newer one is on its way.
            Err(kube::Error::Api(error)) if [404, 409].contains(&error.code) => Ok(()),
            other => other,
        }
    }
}
