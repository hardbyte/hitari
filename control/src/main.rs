//! The control service. It checks overrides, tells services about those in force, and writes down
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
use hitari_control::crd::{
    TelemetryOverride, TelemetryOverridePolicy, TelemetryOverridePolicyStatus,
    TelemetryOverrideStatus,
};
use hitari_control::instances::{Answer, Ask, Instances, Question};
use hitari_control::overrides::{self, Situation, Wanted, is_in_force, is_over};
use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, PostParams, Preconditions};
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::utils::Backoff;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Resource, ResourceExt};
use serde::de::DeserializeOwned;

const TICK: Duration = Duration::from_secs(1);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// In seconds. A connection can die without a sign, such as when a load balancer fails. Until the
/// next one, nothing starts here, and nothing ends early.
const WATCH_AGAIN: u32 = 10;
/// Between questions to a Kubernetes API that fails.
const LONGEST_PAUSE: Duration = Duration::from_secs(5);
/// Every instance has asked at least once in this time.
const FIRST_ROUND: Duration = Duration::from_secs(10);

struct Control {
    client: Client,
    overrides: Store<TelemetryOverride>,
    policies: Store<TelemetryOverridePolicy>,
    instances: Instances,
    started: Instant,
    /// How long overrides stay after their end.
    retention: Duration,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // A panic in one task would leave a service that answers with old data. The profile of this
    // workspace ends the process then, but `cargo install` doesn't use that profile.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        report(panic);
        std::process::abort();
    }));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(filter.unwrap_or_else(|_| "info".into()))
        .init();
    let retention = std::env::var("RETENTION").unwrap_or_else(|_| "3d".into());
    let retention = humantime::parse_duration(&retention).context("RETENTION")?;
    let config = kube::Config::infer().await?;
    // Each has connections of its own. After a failure, a watch would else try all the dead ones
    // that the others left.
    let client = || Client::try_from(config.clone());
    let control = Arc::new(Control {
        overrides: watch(client()?, note_end),
        policies: watch(client()?, |_| ()),
        client: client()?,
        instances: Instances::default(),
        started: Instant::now(),
        retention,
    });
    // An unread resource must not look like a deleted one.
    control.overrides.wait_until_ready().await?;
    control.policies.wait_until_ready().await?;

    let app = Router::new()
        .route("/v1/overrides", post(answer))
        .route("/ready", get(async || "ready"))
        .layer(DefaultBodyLimit::max(64 << 10))
        .with_state(control.clone());
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    tracing::info!("Started");
    let mut stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        served = async { axum::serve(listener, app).await } => served?,
        () = async { loop {
            tokio::join!(control.tick(), control.list_services());
            tokio::time::sleep(TICK).await;
        } } => {}
        _ = stop.recv() => {}
    }
    Ok(())
}

/// Nothing else is left of an override that someone deletes before its end.
fn note_end(change: &TelemetryOverride) {
    let status = change.status.clone().unwrap_or_default();
    if !is_over(&status) {
        let name = ObjectRef::from_obj(change);
        let (made_by, reason) = (&change.spec.requested_by, &change.spec.reason);
        tracing::info!("override" = %name, made_by, reason, "Ended early");
    }
}

/// The usual pauses grow to a minute, and start over only after two. That is meant for thousands of
/// clients that return at once after an outage, and there is one control service.
#[derive(Default)]
struct Soon(watcher::DefaultBackoff);

impl Iterator for Soon {
    type Item = Duration;

    fn next(&mut self) -> Option<Duration> {
        self.0.next().map(|pause| pause.min(LONGEST_PAUSE))
    }
}

impl Backoff for Soon {
    fn reset(&mut self) {
        self.0.reset();
    }
}

/// Keeps a copy of all resources of a kind, and calls `gone` with each that is deleted.
fn watch<K>(client: Client, gone: fn(&K)) -> Store<K>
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
    let config = watcher::Config::default().timeout(WATCH_AGAIN);
    let events = watcher(Api::<K>::all(client), config);
    let mut events = Box::pin(events.backoff(Soon::default()).reflect(writer));
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            match event {
                Ok(watcher::Event::Delete(resource)) => gone(&resource),
                Ok(_) => {}
                Err(error) => tracing::warn!(kind = %K::kind(&()), %error, "Cannot watch"),
            }
        }
    });
    store
}

async fn answer(
    State(control): State<Arc<Control>>,
    Json(question): Json<Question>,
) -> Result<Json<Answer>, (StatusCode, &'static str)> {
    let now = Timestamp::now();
    let mut asks = Vec::new();
    for change in control.overrides.state() {
        let is_about = change.spec.service == question.service
            && change.namespace().as_ref() == Some(&question.namespace);
        let Some(status) = &change.status else {
            continue;
        };
        // Without its policy it is about to end.
        if is_about
            && change.spec.ended_by.is_none()
            && is_in_force(status, now)
            && let Some(policy) = control.policy(&change)
            && let Some(expires_at) = &status.expires_at
            && let Ok(Wanted { logs, traces, when }) = overrides::read(&change.spec)
        {
            asks.push(Ask {
                name: change.name_any(),
                uid: change.uid().unwrap_or_default(),
                logs,
                traces,
                except: policy.spec.except.clone(),
                when,
                ends_in: expires_at.0.duration_since(now).as_secs_f64(),
            });
        }
    }
    asks.sort_by(|a, b| a.name.cmp(&b.name));
    let heard = control.instances.heard(question);
    heard.map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    Ok(Json(Answer::new(asks)))
}

impl Control {
    fn policy(&self, change: &TelemetryOverride) -> Option<Arc<TelemetryOverridePolicy>> {
        let name = &change.spec.policy_ref.name;
        let key = ObjectRef::new(name).within(&change.namespace()?);
        self.policies.get(&key)
    }

    /// Writes down which services can be changed, for whoever has to choose one.
    async fn list_services(&self) {
        if self.started.elapsed() <= FIRST_ROUND {
            return;
        }
        let running = self.instances.running();
        let writes = self.policies.state().into_iter().filter_map(|policy| {
            let services = running.allowed(&policy.namespace()?, &policy.spec.services);
            let next = TelemetryOverridePolicyStatus { services };
            (policy.status.clone().unwrap_or_default() != next).then_some((policy, next))
        });
        futures::stream::iter(writes)
            .for_each_concurrent(10, |(policy, next)| async move {
                let namespace = policy.namespace().unwrap_or_default();
                let api: Api<TelemetryOverridePolicy> =
                    Api::namespaced(self.client.clone(), &namespace);
                let mut policy = TelemetryOverridePolicy::clone(&policy);
                policy.status = Some(next);
                let (name, params) = (policy.name_any(), PostParams::default());
                let written = api.replace_status(&name, &params, &policy);
                let error = match tokio::time::timeout(WRITE_TIMEOUT, written).await {
                    Ok(Ok(_)) => return,
                    // The copy here is old, and a newer one is on its way.
                    Ok(Err(kube::Error::Api(e))) if [404, 409].contains(&e.code) => return,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "no answer".into(),
                };
                let policy = ObjectRef::from_obj(&policy);
                tracing::warn!(%policy, error, "Can't write, trying again");
            })
            .await;
    }

    async fn tick(&self) {
        self.instances.forget_the_quiet();
        let now = Timestamp::now();
        let mut overrides = self.overrides.state();
        // Who asked first goes first.
        overrides.sort_by_key(|change| (change.creation_timestamp(), change.name_any()));
        let holder = |change: &TelemetryOverride| {
            let spec = &change.spec;
            let policy = spec.policy_ref.name.clone();
            (change.namespace(), policy, spec.requested_by.clone())
        };
        let mut active: HashMap<_, u32> = HashMap::new();
        for change in &overrides {
            if change.status.as_ref().is_some_and(|s| is_in_force(s, now)) {
                *active.entry(holder(change)).or_default() += 1;
            }
        }
        let mut writes = Vec::new();
        for change in overrides {
            let old = change.status.clone().unwrap_or_default();
            if is_over(&old) {
                let ended = old.ended_at.as_ref().map_or(now, |at| at.0);
                if now.duration_since(ended).unsigned_abs() > self.retention {
                    writes.push((change, None));
                }
                continue;
            }
            let namespace = change.namespace().unwrap_or_default();
            let seen = || {
                let service = &change.spec.service;
                let uid = change.uid().unwrap_or_default();
                self.instances.seen(&namespace, service, &uid)
            };
            let policy = self.policy(&change);
            let count = active.entry(holder(&change)).or_default();
            let situation = Situation {
                policy: policy.as_ref().map(|policy| &policy.spec),
                active: *count,
                seen: (self.started.elapsed() > FIRST_ROUND).then(seen),
                // An instance says nothing about an override once it is over.
                is_new: self.started.elapsed() <= 2 * FIRST_ROUND,
                now,
            };
            let next = overrides::next(&change.spec, &old, &situation);
            if is_in_force(&next, now) && !is_in_force(&old, now) {
                *count += 1;
            }
            if next != old || change.status.is_none() {
                if next.phase != old.phase {
                    let name = ObjectRef::from_obj(&*change);
                    let (by, phase) = (&change.spec.requested_by, next.phase);
                    tracing::info!("override" = %name, by, ?phase, why = next.message);
                }
                writes.push((change, Some(next)));
            }
        }
        futures::stream::iter(writes)
            .for_each_concurrent(10, |(change, next)| async move {
                let written = tokio::time::timeout(WRITE_TIMEOUT, self.write(&change, next));
                let error = match written.await {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "no answer".into(),
                };
                let name = ObjectRef::from_obj(&*change);
                tracing::warn!("override" = %name, error, "Can't write, trying again");
            })
            .await;
    }

    /// Writes the status, or deletes the override if there is none.
    async fn write(
        &self,
        change: &TelemetryOverride,
        next: Option<TelemetryOverrideStatus>,
    ) -> kube::Result<()> {
        let namespace = change.namespace().unwrap_or_default();
        let api: Api<TelemetryOverride> = Api::namespaced(self.client.clone(), &namespace);
        let name = change.name_any();
        let written = match next {
            Some(next) => {
                let mut change = change.clone();
                change.status = Some(next);
                // It carries its resource version, so it can't undo what someone else wrote.
                let params = PostParams::default();
                api.replace_status(&name, &params, &change)
                    .await
                    .map(|_| ())
            }
            None => {
                let params = DeleteParams::default().preconditions(Preconditions {
                    uid: change.uid(),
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
