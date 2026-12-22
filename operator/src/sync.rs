//! Brings one gateway's engines to what the resources say.
//!
//! What should be in force follows from the resources alone, and what is in force from
//! the ConfigMap. So the operator can stop at any point and go on from there. Changes are
//! rolled out one resource at a time, so that a failure points at one.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use hitari::engine::Version;
use hitari::policy::Policy;
use hitari::service::{Config, Error, Options, Outcome, Service};
use hitari::tempo::Tempo;
use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, PostParams};
use kube::runtime::reflector::{ObjectRef, Store};
use kube::{Api, Client, Resource, ResourceExt};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::boosts::{self, admit, duration, finish, is_in_force, is_over};
use crate::crd::{
    Phase, SamplingAllowance, SamplingBoost, SamplingBoostStatus, SamplingGateway,
    SamplingGatewayStatus, SamplingPolicy,
};
use crate::engines::{self, Images, Saved};

/// How often the engines' own resources are applied, and counts are written.
const REFRESH: Duration = Duration::from_secs(10);
/// A lasting policy that was undone is tried again after this, as the cause may have been
/// somewhere else.
const RETRY_SECONDS: i64 = 600;
/// The longest that one pass over the resources can take.
const PASS_TIMEOUT: Duration = Duration::from_secs(20);
/// The engines get no orders once the API server was away for this long. Kubernetes starts
/// another operator elsewhere after five minutes, and only one of them may give orders.
const ALONE_FOR: Duration = Duration::from_secs(240);

#[derive(Clone)]
pub struct Context {
    pub client: Client,
    pub images: Images,
    pub gateways: Store<SamplingGateway>,
    pub policies: Store<SamplingPolicy>,
    pub allowances: Store<SamplingAllowance>,
    pub boosts: Store<SamplingBoost>,
}

struct Settings {
    trial: Duration,
    wait: Duration,
    retention: Duration,
    max_share: f64,
    tempo: Option<Tempo>,
}

impl Settings {
    fn of(gateway: &SamplingGateway) -> Result<Self, String> {
        let spec = &gateway.spec;
        let settings = Self {
            trial: duration(&spec.trial)?,
            wait: duration(&spec.decision_wait)?,
            retention: duration(&spec.retention)?,
            max_share: spec.max_share,
            tempo: spec.look_back.tempo.clone(),
        };
        if settings.trial <= settings.wait {
            return Err("trial must be longer than decisionWait".into());
        }
        Ok(settings)
    }
}

/// Stands for the baseline where the ID of a policy is expected.
const BASELINE: &str = "baseline";

/// A change that was started and whose outcome is not in a status yet.
#[derive(Clone)]
struct Rolling {
    id: String,
    generation: Option<i64>,
    version: u64,
}

/// What a pass over the resources found.
struct Pass {
    now: Timestamp,
    /// What is in force.
    stable: Version,
    failure: Option<(Rolling, String)>,
    /// The IDs that may be in force.
    wanted: HashSet<String>,
    todo: Vec<Todo>,
}

struct Todo {
    id: String,
    /// `None` for the baseline.
    policy: Option<Policy>,
    options: Options,
    of: Of,
}

enum Of {
    Baseline,
    Policy(Arc<SamplingPolicy>),
    Boost(Arc<SamplingBoost>),
}

impl Pass {
    fn failure_of(&self, id: &str) -> Option<&String> {
        let (rolling, reason) = self.failure.as_ref()?;
        (rolling.id == id).then_some(reason)
    }
}

struct Sync {
    context: Context,
    service: Arc<Service>,
    /// What the service was made with.
    config: (Duration, f64, Option<Tempo>, String),
    saved: Saved,
    /// The version of the ConfigMap that holds it.
    resource_version: Option<String>,
    /// When the API server last took a write of it.
    confirmed: Instant,
    /// Whether another operator saved something else, from which this one has to start over.
    outdated: bool,
    rolling: Option<Rolling>,
    refreshed: Option<(Instant, Option<i64>)>,
    /// The engines that are ready.
    ready: i32,
    counted: Option<Instant>,
    /// Objects that were written, with the version that they had before.
    written: HashMap<String, Option<String>>,
}

pub async fn run(context: Context, key: ObjectRef<SamplingGateway>) {
    let mut sync = None;
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let Some(gateway) = context.gateways.get(&key) else {
            tracing::info!(gateway = %key, "The gateway is gone");
            return;
        };
        if let Err(error) = step(&context, &gateway, &mut sync).await {
            tracing::warn!(gateway = %key, "{error:#}");
        }
    }
}

async fn step(
    context: &Context,
    gateway: &SamplingGateway,
    sync: &mut Option<Sync>,
) -> anyhow::Result<()> {
    let settings = match Settings::of(gateway) {
        Ok(settings) => settings,
        Err(reason) => {
            let mut status = gateway.status.clone().unwrap_or_default();
            let generation = gateway.metadata.generation;
            set_applied(&mut status.conditions, generation, "Invalid", &reason);
            write(&context.client, gateway, gateway.status.as_ref(), &status).await?;
            // What runs goes on as it is.
            if let Some(sync) = sync {
                sync.service.tick().await;
            }
            return Ok(());
        }
    };
    if sync.is_none() {
        *sync = Some(Sync::start(context, gateway, &settings).await?);
    }
    let current = sync.as_mut().unwrap();
    let result = tokio::time::timeout(PASS_TIMEOUT, async {
        current.refresh(gateway, &settings).await?;
        if current.is_fresh(gateway) {
            current.changes(gateway, &settings).await?;
        }
        current.save(gateway).await
    });
    let mut result = result
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the API server takes too long")));
    // A trial goes on being watched while the API server is away. The exception is a version
    // whose number is not saved, because the next operator would give it out again.
    let is_saved = current.service.last().await == current.saved.last;
    if is_saved && !current.outdated && current.confirmed.elapsed() < ALONE_FOR {
        current.service.tick().await;
        if result.is_ok() {
            result = current.save(gateway).await;
        }
    }
    if current.outdated {
        *sync = None;
    }
    result
}

impl Sync {
    async fn start(
        context: &Context,
        gateway: &SamplingGateway,
        settings: &Settings,
    ) -> anyhow::Result<Self> {
        let client = &context.client;
        let (saved, resource_version) = engines::read(client, gateway).await?;
        let saved = match saved {
            Some(saved) => saved,
            None => {
                // Nothing runs yet that a trial could protect.
                let policies = policies(context, gateway)
                    .into_iter()
                    .map(|policy| (id(&*policy), wanted(&policy)))
                    .filter(|(_, policy)| policy.validate().is_ok());
                engines::first(gateway, policies.collect(), hitari::policy::now())
            }
        };
        let token = engines::token(client, gateway).await?;
        Ok(Self {
            context: context.clone(),
            service: service(gateway, settings, &saved, &token)?,
            config: config(settings, token),
            saved,
            resource_version,
            confirmed: Instant::now(),
            outdated: false,
            rolling: None,
            refreshed: None,
            ready: 0,
            counted: None,
            written: HashMap::new(),
        })
    }

    /// Applies the engines' resources from time to time, and when the gateway changed.
    async fn refresh(
        &mut self,
        gateway: &SamplingGateway,
        settings: &Settings,
    ) -> anyhow::Result<()> {
        let generation = gateway.metadata.generation;
        if let Some((at, seen)) = self.refreshed
            && at.elapsed() < REFRESH
            && seen == generation
        {
            return Ok(());
        }
        let client = &self.context.client;
        let token = engines::token(client, gateway).await?;
        self.write_saved(gateway, self.saved.clone()).await?;
        let client = &self.context.client;
        let images = &self.context.images;
        let wait = settings.wait.as_millis();
        self.ready = engines::deploy(client, gateway, images, &token, wait).await?;
        let config = config(settings, token);
        if config != self.config && self.service.is_idle().await && self.rolling.is_none() {
            self.service = service(gateway, settings, &self.saved, &config.3)?;
            self.config = config;
        }
        self.refreshed = Some((Instant::now(), generation));
        Ok(())
    }

    /// Whether the stores show what was written last. Acting on older statuses would
    /// repeat steps.
    fn is_fresh(&mut self, gateway: &SamplingGateway) -> bool {
        let context = &self.context;
        let mut seen: HashMap<String, Option<String>> = HashMap::new();
        seen.extend(context.policies.state().iter().map(|o| seen_as(&**o)));
        seen.extend(context.boosts.state().iter().map(|o| seen_as(&**o)));
        seen.extend([seen_as(gateway)]);
        self.written
            .retain(|uid, before| seen.get(uid) == Some(before));
        self.written.is_empty()
    }

    async fn save(&mut self, gateway: &SamplingGateway) -> anyhow::Result<()> {
        let saved = Saved {
            version: self.service.stable().await,
            last: self.service.last().await,
        };
        if saved != self.saved {
            self.write_saved(gateway, saved).await?;
        }
        Ok(())
    }

    async fn write_saved(&mut self, gateway: &SamplingGateway, new: Saved) -> anyhow::Result<()> {
        let client = &self.context.client;
        let version = self.resource_version.as_deref();
        let mut written = engines::save(client, gateway, &new, version).await;
        if let Err(kube::Error::Api(status)) = &written
            && status.code == 409
        {
            // Someone labelled, deleted or broke it, or there is another operator.
            let (found, version) = engines::read(client, gateway).await?;
            if found.is_some_and(|found| found != self.saved && found != new) {
                self.outdated = true;
                anyhow::bail!("another operator changed what is in force");
            }
            written = engines::save(client, gateway, &new, version.as_deref()).await;
        }
        self.resource_version = written.context("cannot save what is in force")?;
        self.saved = new;
        self.confirmed = Instant::now();
        Ok(())
    }

    /// One pass over the resources. It starts one change at most.
    async fn changes(
        &mut self,
        gateway: &SamplingGateway,
        settings: &Settings,
    ) -> anyhow::Result<()> {
        let mut pass = Pass {
            now: Timestamp::now(),
            stable: self.service.stable().await,
            failure: self.failure().await,
            wanted: HashSet::new(),
            todo: Vec::new(),
        };
        self.step_boosts(gateway, settings, &mut pass).await?;
        let mut conditions = self.lasting(gateway, &mut pass).await?;
        // Until here, a write that failed makes the next pass see the failure again.
        if self.service.is_idle().await {
            self.rolling = None;
        }
        self.remove(&pass).await?;

        // The urgent ones first.
        pass.todo.sort_by_key(|todo| !todo.options.now);
        for todo in std::mem::take(&mut pass.todo) {
            if !todo.options.now && !self.service.is_idle().await {
                break;
            }
            if self.begin(gateway, todo, &mut conditions, pass.now).await? {
                break;
            }
        }

        let next = SamplingGatewayStatus {
            observed_generation: gateway.metadata.generation,
            version: Some(self.service.stable().await.version),
            ready_engines: Some(self.ready),
            conditions,
        };
        self.write(gateway, gateway.status.as_ref(), &next).await
    }

    /// Why the last change was undone, if it was.
    async fn failure(&self) -> Option<(Rolling, String)> {
        let rolling = self.rolling.clone()?;
        let entry = self.service.version(rolling.version).await?;
        (entry.outcome == Outcome::RolledBack).then(|| (rolling, entry.reason.unwrap_or_default()))
    }

    /// Takes the boosts a step further.
    async fn step_boosts(
        &mut self,
        gateway: &SamplingGateway,
        settings: &Settings,
        pass: &mut Pass,
    ) -> anyhow::Result<()> {
        let hits = self.service.hits().await;
        // Counts change all the time, and are not worth a write each second.
        let count = self.counted.is_none_or(|at| at.elapsed() >= REFRESH);
        if count {
            self.counted = Some(Instant::now());
        }
        let mine = boosts(&self.context, gateway);
        let mut active: HashMap<String, u32> = HashMap::new();
        for (boost, _) in &mine {
            if is_in_force(&status(boost), pass.now) {
                let allowance = boost.spec.allowance_ref.name.clone();
                *active.entry(allowance).or_default() += 1;
            }
        }
        for (boost, allowance) in mine {
            let id = id(&*boost);
            let old = status(&boost);
            if is_over(&old) {
                let ended = old.ended_at.map_or(pass.now, |at| at.0);
                if pass.now.duration_since(ended).unsigned_abs() > settings.retention {
                    let api: Api<SamplingBoost> = api(&self.context.client, &*boost);
                    let params = DeleteParams::default();
                    api.delete(&boost.name_any(), &params).await?;
                }
                continue;
            }
            if matches!(old.phase, Phase::Pending | Phase::PendingApproval) {
                let active = active.entry(allowance.name_any()).or_default();
                let mut next = admit(&boost.spec, &old, &allowance.spec, *active, pass.now);
                if next.phase == Phase::Trial {
                    *active += 1;
                }
                if next.phase == Phase::PendingApproval && next.preview.is_none() {
                    // For whoever decides. It may have to wait for the engines to start.
                    let mut set = pass.stable.set.clone();
                    let policy = boosts::policy(&boost.spec, &boosts::SOME_DAY);
                    set.policies.insert(id, policy);
                    next.preview = self.service.preview(&set).await.ok();
                }
                self.write(&*boost, boost.status.as_ref(), &next).await?;
                continue;
            }

            let spec = &boost.spec;
            let mut next = old.clone();
            let applied = pass.stable.set.policies.contains_key(&id);
            let matched = hits.get(&id).copied().or(old.matched);
            if !is_in_force(&old, pass.now) {
                next.matched = matched;
                let (phase, message) = match applied || old.phase == Phase::Active {
                    true => (Phase::Ended, "its time is over"),
                    false => (Phase::Failed, "its time was over before its trial"),
                };
                next = finish(next, phase, message.into(), pass.now);
            } else if applied {
                pass.wanted.insert(id);
                next.phase = Phase::Active;
                let version = old.version.unwrap_or(pass.stable.version);
                if count {
                    next.matched = matched;
                    if let (Some(_), Some(service)) = (spec.level, &spec.r#match.service) {
                        let raised = self.service.raised(service, version).await;
                        next.instances = raised.or(old.instances);
                    }
                }
                let look_back = self.service.look_back(version).await;
                if count || look_back.as_ref().is_some_and(|look_back| look_back.done) {
                    next.from_tempo = look_back.or(old.from_tempo);
                }
                next.message = boosts::in_force(&next, spec);
                let entry = self.service.version(version).await;
                next.version = Some(version);
                next.recovered = entry.and_then(|entry| entry.recovered).or(old.recovered);
            } else if let Some(reason) = pass.failure_of(&id) {
                next = finish(next, Phase::Failed, reason.clone(), pass.now);
            } else {
                pass.wanted.insert(id.clone());
                pass.todo.push(Todo {
                    policy: old
                        .expires_at
                        .as_ref()
                        .map(|end| boosts::policy(&boost.spec, end)),
                    id,
                    options: Options {
                        look_back: boost.spec.look_back,
                        now: boost.spec.skip_trial,
                        ..Options::default()
                    },
                    of: Of::Boost(boost),
                });
                continue;
            }
            self.write(&*boost, boost.status.as_ref(), &next).await?;
        }
        Ok(())
    }

    /// Compares the lasting policies and the baseline with what is in force. Returns the
    /// gateway's conditions.
    async fn lasting(
        &mut self,
        gateway: &SamplingGateway,
        pass: &mut Pass,
    ) -> anyhow::Result<Vec<Condition>> {
        for object in policies(&self.context, gateway) {
            let (id, policy) = (id(&*object), wanted(&object));
            pass.wanted.insert(id.clone());
            let mut next = object.status.clone().unwrap_or_default();
            let generation = object.metadata.generation;
            let conditions = &mut next.conditions;
            if pass.stable.set.policies.get(&id) == Some(&policy) {
                set_applied(conditions, generation, "Applied", "in force");
            } else if let Err(reason) = policy.validate() {
                set_applied(conditions, generation, "Invalid", &reason);
            } else if let Some(reason) = pass.failure_of(&id) {
                // It may have been edited since.
                let tried = pass
                    .failure
                    .as_ref()
                    .and_then(|(tried, _)| tried.generation);
                set_applied(conditions, tried, "RolledBack", reason);
            } else if !is_held(conditions, generation, pass.now) {
                pass.todo.push(Todo {
                    id,
                    policy: Some(policy),
                    options: Options::default(),
                    of: Of::Policy(object),
                });
                continue;
            }
            self.write(&*object, object.status.as_ref(), &next).await?;
        }

        let status = gateway.status.clone().unwrap_or_default();
        let mut conditions = status.conditions;
        let generation = gateway.metadata.generation;
        if pass.stable.set.baseline == gateway.spec.baseline {
            set_applied(&mut conditions, generation, "Applied", "in force");
        } else if let Some(reason) = pass.failure_of(BASELINE) {
            let tried = pass
                .failure
                .as_ref()
                .and_then(|(tried, _)| tried.generation);
            set_applied(&mut conditions, tried, "RolledBack", reason);
        } else if !is_held(&conditions, generation, pass.now) {
            pass.todo.push(Todo {
                id: BASELINE.into(),
                policy: None,
                // Whoever owns the gateway may keep as much as they like.
                options: Options {
                    force: true,
                    ..Options::default()
                },
                of: Of::Baseline,
            });
        }
        Ok(conditions)
    }

    /// Removes what is no longer wanted from every engine at once. There is no trial, as
    /// what is left was in force before, or is the baseline.
    async fn remove(&mut self, pass: &Pass) -> anyhow::Result<()> {
        let gone = |id: &String| id != BASELINE && !pass.wanted.contains(id);
        let on_trial = self.rolling.as_ref().is_some_and(|r| gone(&r.id));
        let ids: Vec<_> = pass
            .stable
            .set
            .policies
            .keys()
            .filter(|id| gone(id))
            .collect();
        if ids.is_empty() && !on_trial {
            return Ok(());
        }
        tracing::info!(?ids, on_trial, "Removes policies");
        let options = Options {
            force: true,
            now: true,
            ..Options::default()
        };
        let removed = self.service.change("removal".into(), options, |set| {
            set.policies.retain(|id, _| !gone(id));
            Ok(())
        });
        removed
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        self.rolling = None;
        Ok(())
    }

    /// Starts a change and tells so in its status. Returns whether it started.
    async fn begin(
        &mut self,
        gateway: &SamplingGateway,
        todo: Todo,
        conditions: &mut Vec<Condition>,
        now: Timestamp,
    ) -> anyhow::Result<bool> {
        let Todo {
            id,
            policy,
            options,
            of,
        } = todo;
        let changed = self.service.change(id.clone(), options, |set| {
            match policy {
                Some(policy) => _ = set.policies.insert(id.clone(), policy),
                None => set.baseline = gateway.spec.baseline,
            }
            Ok(())
        });
        let changed = changed.await;
        let (reason, message) = match &changed {
            Ok(_) => ("Trial", "runs on one engine first".to_owned()),
            Err(Error::Unavailable(error)) => ("Waiting", error.clone()),
            Err(Error::Invalid(error) | Error::Refused(error)) => ("Refused", error.clone()),
            Err(error) => anyhow::bail!("cannot start {id}: {error:?}"),
        };
        if let Ok(changed) = &changed {
            tracing::info!(id, version = changed.version, "Started a change");
            self.rolling = Some(Rolling {
                id,
                generation: match &of {
                    Of::Baseline => gateway.metadata.generation,
                    Of::Policy(object) => object.metadata.generation,
                    Of::Boost(object) => object.metadata.generation,
                },
                version: changed.version,
            });
        }
        match of {
            Of::Baseline => {
                set_applied(conditions, gateway.metadata.generation, reason, &message);
            }
            Of::Policy(object) => {
                let mut next = object.status.clone().unwrap_or_default();
                let generation = object.metadata.generation;
                set_applied(&mut next.conditions, generation, reason, &message);
                self.write(&*object, object.status.as_ref(), &next).await?;
            }
            Of::Boost(object) => {
                let mut next = status(&object);
                match &changed {
                    Err(Error::Unavailable(_)) => next.message = message,
                    Err(_) => next = finish(next, Phase::Failed, message, now),
                    Ok(changed) => {
                        next.message = message;
                        next.version = Some(changed.version);
                        next.preview = Some(changed.preview.clone());
                    }
                }
                self.write(&*object, object.status.as_ref(), &next).await?;
            }
        }
        Ok(changed.is_ok())
    }

    async fn write<K, S>(&mut self, object: &K, old: Option<&S>, new: &S) -> anyhow::Result<()>
    where
        K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
            + Clone
            + std::fmt::Debug
            + Serialize
            + DeserializeOwned,
        S: Serialize + PartialEq,
    {
        if write(&self.context.client, object, old, new).await? {
            let (uid, before) = seen_as(object);
            self.written.insert(uid, before);
        }
        Ok(())
    }
}

fn config(settings: &Settings, token: String) -> (Duration, f64, Option<Tempo>, String) {
    let tempo = settings.tempo.clone();
    (settings.trial, settings.max_share, tempo, token)
}

fn service(
    gateway: &SamplingGateway,
    settings: &Settings,
    saved: &Saved,
    token: &str,
) -> anyhow::Result<Arc<Service>> {
    let config = Config {
        engines: engines::address(gateway),
        canary: settings.trial,
        max_share: settings.max_share,
        file: None,
        tempo: settings.tempo.clone(),
        token: Some(token.to_owned()),
        last: saved.last,
    };
    Service::load(config, saved.version.clone())
}

/// Resources of different kinds can have the same name.
fn id<K: Resource<DynamicType = ()>>(object: &K) -> String {
    let kind = match &*K::kind(&()) {
        "SamplingPolicy" => "policy",
        _ => "boost",
    };
    format!("{kind}/{}", object.name_any())
}

fn wanted(policy: &SamplingPolicy) -> Policy {
    policy.spec.policy(&policy.name_any())
}

fn status(boost: &SamplingBoost) -> SamplingBoostStatus {
    boost.status.clone().unwrap_or_default()
}

fn policies(context: &Context, gateway: &SamplingGateway) -> Vec<Arc<SamplingPolicy>> {
    let (name, namespace) = (gateway.name_any(), gateway.namespace());
    let mut policies = context.policies.state();
    policies
        .retain(|policy| policy.namespace() == namespace && policy.spec.gateway_ref.name == name);
    policies
}

/// The gateway's boosts, oldest first, with their allowances.
fn boosts(
    context: &Context,
    gateway: &SamplingGateway,
) -> Vec<(Arc<SamplingBoost>, Arc<SamplingAllowance>)> {
    let namespace = gateway.namespace().unwrap_or_default();
    let mut mine: Vec<_> = context
        .boosts
        .state()
        .into_iter()
        .filter(|boost| boost.namespace().as_ref() == Some(&namespace))
        .filter_map(|boost| {
            let name = &boost.spec.allowance_ref.name;
            let allowance = context
                .allowances
                .get(&ObjectRef::new(name).within(&namespace))?;
            (allowance.spec.gateway_ref.name == gateway.name_any()).then_some((boost, allowance))
        })
        .collect();
    mine.sort_by_key(|(boost, _)| (boost.creation_timestamp(), boost.name_any()));
    mine
}

/// Tells about resources that belong to no gateway.
pub async fn orphans(context: &Context) -> anyhow::Result<()> {
    let client = &context.client;
    let has_gateway = |name: &str, namespace: Option<String>| {
        let key = ObjectRef::new(name).within(&namespace.unwrap_or_default());
        context.gateways.get(&key).is_some()
    };
    for policy in context.policies.state() {
        let name = &policy.spec.gateway_ref.name;
        if !has_gateway(name, policy.namespace()) {
            let mut next = policy.status.clone().unwrap_or_default();
            let message = format!("there is no SamplingGateway {name}");
            let generation = policy.metadata.generation;
            set_applied(&mut next.conditions, generation, "NoGateway", &message);
            write(client, &*policy, policy.status.as_ref(), &next).await?;
        }
    }
    let now = Timestamp::now();
    for boost in context.boosts.state() {
        let old = status(&boost);
        let name = &boost.spec.allowance_ref.name;
        let namespace = boost.namespace();
        let key = ObjectRef::new(name).within(namespace.as_deref().unwrap_or_default());
        let allowance = context.allowances.get(&key);
        let message = match allowance {
            None => format!("there is no SamplingAllowance {name}"),
            Some(allowance) => {
                let gateway = &allowance.spec.gateway_ref.name;
                if has_gateway(gateway, namespace) {
                    continue;
                }
                format!("there is no SamplingGateway {gateway}")
            }
        };
        // The others may be on their way, when all are created at the same time.
        let age = boost
            .creation_timestamp()
            .map(|at| now.duration_since(at.0));
        if is_over(&old) || age.is_none_or(|age| age.as_secs() < 30) {
            continue;
        }
        let phase = match old.phase {
            Phase::Pending | Phase::PendingApproval => Phase::Denied,
            _ => Phase::Failed,
        };
        let next = finish(old, phase, message, now);
        write(client, &*boost, boost.status.as_ref(), &next).await?;
    }
    Ok(())
}

/// Whether what was tried failed, and it is too early to try again.
fn is_held(conditions: &[Condition], generation: Option<i64>, now: Timestamp) -> bool {
    conditions.iter().any(|condition| {
        condition.type_ == "Applied"
            && matches!(&*condition.reason, "RolledBack" | "Refused")
            && condition.observed_generation == generation
            && now.as_second() - condition.last_transition_time.0.as_second() < RETRY_SECONDS
    })
}

fn set_applied(
    conditions: &mut Vec<Condition>,
    generation: Option<i64>,
    reason: &str,
    message: &str,
) {
    let status = if reason == "Applied" { "True" } else { "False" };
    let old = conditions.iter().position(|c| c.type_ == "Applied");
    let old = old.map(|index| conditions.remove(index));
    let since = old
        .filter(|old| old.reason == reason && old.observed_generation == generation)
        .map(|old| old.last_transition_time);
    let now = Timestamp::now();
    let now = Time(Timestamp::from_second(now.as_second()).unwrap_or(now));
    conditions.push(Condition {
        type_: "Applied".into(),
        status: status.into(),
        reason: reason.into(),
        message: message.into(),
        observed_generation: generation,
        last_transition_time: since.unwrap_or(now),
    });
}

/// Returns whether the object changed. It fails when the object is newer than `object`.
async fn write<K, S>(client: &Client, object: &K, old: Option<&S>, new: &S) -> anyhow::Result<bool>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + std::fmt::Debug
        + Serialize
        + DeserializeOwned,
    S: Serialize + PartialEq,
{
    if old == Some(new) {
        return Ok(false);
    }
    let mut value = serde_json::to_value(object)?;
    value["status"] = serde_json::to_value(new)?;
    let value: K = serde_json::from_value(value)?;
    let name = object.name_any();
    let written = api::<K>(client, object)
        .replace_status(&name, &PostParams::default(), &value)
        .await
        .with_context(|| format!("cannot write the status of {} {name}", K::kind(&())))?;
    Ok(written.resource_version() != object.resource_version())
}

fn seen_as<K: Resource<DynamicType = ()>>(object: &K) -> (String, Option<String>) {
    (object.uid().unwrap_or_default(), object.resource_version())
}

fn api<K>(client: &Client, object: &K) -> Api<K>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>,
{
    Api::namespaced(client.clone(), &object.namespace().unwrap_or_default())
}
