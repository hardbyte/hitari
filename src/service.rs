//! The control plane. It owns the numbered policy sets and brings the engines to them.
//!
//! `rollout` decides what each engine should run. This asks the engines for their state,
//! sends them what they should run, and saves the versions. Traces are spread over the
//! engines by trace ID, so each one sees a fair sample of all traffic.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::join_all;
use reqwest::Client;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::engine::{Hits, Preview, Recovered, Version};
use crate::policy::{Baseline, PolicySet, now};
pub use crate::rollout::{Entry, Options, Outcome};
use crate::rollout::{Report, Rollouts, Saved};
use crate::tempo::{Job, Progress, Tempo};

pub struct Config {
    /// `host:port` of the engines, separated by commas. Every address that a host
    /// resolves to is an engine.
    pub engines: String,
    /// How long a change stays on the canary. It should be longer than the engines'
    /// decision wait.
    pub canary: Duration,
    /// The largest share, from 0 to 1, that a change may keep without `force`. It holds for
    /// traces and for log records apart, and gives way to a baseline that is higher.
    pub max_share: f64,
    /// Where the versions are saved. The operator saves them itself.
    pub file: Option<PathBuf>,
    /// Where to look back further than the engines' memory.
    pub tempo: Option<Tempo>,
    /// What the engines ask for as `API_TOKEN`.
    pub token: Option<String>,
    /// New versions get a higher number than this, for an owner that saves them itself. An
    /// engine could otherwise have another version with the same number.
    pub last: u64,
}

const PREVIEW_TIMEOUT: Duration = Duration::from_secs(10);
const ORDER_TIMEOUT: Duration = Duration::from_secs(3);
/// The most time that a tick counts for in a trial.
const MOST_BETWEEN_TICKS: Duration = Duration::from_secs(3);

/// The instances of each service that were told to raise their level a moment ago, with the
/// version of the policies that said so.
type Raised = HashMap<String, HashMap<String, u64>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    started: u64,
    version: u64,
    on_trial: bool,
    counters: Counters,
    decided_by: Hits,
    #[serde(default)]
    raised: Raised,
    #[serde(default)]
    look_backs: BTreeMap<u64, Progress>,
    /// The largest shares of traces and of log records that a trial may keep. The control
    /// plane sets them.
    #[serde(skip)]
    limits: [f64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counters {
    traces_kept: u64,
    traces_dropped: u64,
    logs_kept: u64,
    logs_dropped: u64,
    #[serde(flatten)]
    others: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug)]
pub enum Error {
    /// The change is wrong.
    Invalid(String),
    /// The change is understood, but not allowed now.
    Refused(String),
    NotFound(String),
    /// An engine did not answer, so try again later.
    Unavailable(String),
    Internal(String),
}

#[derive(Debug, Serialize)]
pub struct Changed {
    pub version: u64,
    pub outcome: Outcome,
    pub preview: Preview,
}

/// A look-back in Tempo, which one engine does for all.
struct LookBack {
    job: Job,
    /// How long no engine has told about it, since it was started.
    unheard: Option<Duration>,
    attempts: u32,
}

/// An engine that is quiet for this long about a look-back has lost it.
const UNHEARD_FOR: Duration = Duration::from_secs(20);
const ATTEMPTS: u32 = 3;
const LOOK_BACKS: usize = 50;

struct State {
    rollouts: Rollouts<SocketAddr, Status>,
    /// What each policy decided, over all engines that answered last.
    hits: Hits,
    /// `None` until an engine answers.
    raised: Option<Raised>,
    /// The version that each engine reported last.
    running: Vec<(SocketAddr, u64)>,
    /// The look-backs in Tempo that are not done, by the version of the policies they are for.
    unfinished: BTreeMap<u64, LookBack>,
    /// How far they and the last ones are.
    look_backs: BTreeMap<u64, Progress>,
    ticked: Option<Instant>,
}

pub struct Service {
    config: Config,
    client: Client,
    state: Mutex<State>,
}

impl Service {
    /// Goes on with the saved versions, or starts with `first`.
    pub fn load(config: Config, first: Version) -> anyhow::Result<Arc<Self>> {
        let file = config.file.as_ref().filter(|file| file.exists());
        let saved = match file {
            Some(file) => serde_json::from_slice(&std::fs::read(file)?)?,
            None => Saved {
                stable: first.version,
                entries: vec![Entry {
                    version: first,
                    at: now(),
                    change: "initial".into(),
                    outcome: Outcome::Applied,
                    reason: None,
                    recovered: None,
                }],
            },
        };
        Ok(Arc::new(Self {
            client: Client::builder().timeout(Duration::from_secs(20)).build()?,
            state: Mutex::new(State {
                rollouts: Rollouts::new(config.canary, config.last, saved),
                hits: Hits::new(),
                raised: None,
                running: Vec::new(),
                unfinished: BTreeMap::new(),
                look_backs: BTreeMap::new(),
                ticked: None,
            }),
            config,
        }))
    }

    pub async fn run(self: Arc<Self>) {
        let mut ticks = tokio::time::interval(Duration::from_secs(1));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            self.tick().await;
        }
    }

    /// The policies in force, and how far each engine is.
    pub async fn current(&self) -> Value {
        let (stable, canary) = {
            let state = self.state.lock().await;
            let rollouts = &state.rollouts;
            (
                rollouts.saved.stable_entry().version.clone(),
                rollouts.on_trial(),
            )
        };
        let mut engines = serde_json::Map::new();
        for engine in self.engines().await {
            let status: Result<Status, _> = self.get(engine).await;
            let status = status.map_or_else(
                |error| serde_json::json!({ "error": error }),
                |status| serde_json::json!(status),
            );
            engines.insert(engine.to_string(), status);
        }
        serde_json::json!({
            "version": stable.version,
            "canaryVersion": canary,
            "set": stable.set,
            "engines": engines,
        })
    }

    pub async fn stable(&self) -> Version {
        self.state
            .lock()
            .await
            .rollouts
            .saved
            .stable_entry()
            .version
            .clone()
    }

    /// The highest version number given out.
    pub async fn last(&self) -> u64 {
        self.state.lock().await.rollouts.last()
    }

    /// Whether a change can start.
    pub async fn is_idle(&self) -> bool {
        self.state.lock().await.rollouts.on_trial().is_none()
    }

    pub async fn version(&self, version: u64) -> Option<Entry> {
        self.state
            .lock()
            .await
            .rollouts
            .saved
            .entry(version)
            .cloned()
    }

    /// What each policy decided since it last changed, over all engines.
    pub async fn hits(&self) -> Hits {
        self.state.lock().await.hits.clone()
    }

    /// How far the look-back in Tempo is that belongs to a version, if it has one.
    pub async fn look_back(&self, version: u64) -> Option<Progress> {
        self.state.lock().await.look_backs.get(&version).cloned()
    }

    /// How many instances of a service were told lately to raise their level, by the policies of
    /// `version` or later. `None` if no engine answered yet.
    pub async fn raised(&self, service: &str, version: u64) -> Option<u32> {
        let state = self.state.lock().await;
        let instances = state.raised.as_ref()?.get(service);
        let versions = instances.into_iter().flat_map(HashMap::values);
        Some(versions.filter(|told| **told >= version).count() as u32)
    }

    pub async fn versions(&self) -> Vec<Entry> {
        self.state.lock().await.rollouts.saved.entries.clone()
    }

    /// What a set would keep of the traces that the engines dropped recently. One engine is
    /// enough, because each sees a fair sample. So a change can go on while another is down.
    pub async fn preview(&self, set: &PolicySet) -> Result<Preview, Error> {
        set.validate().map_err(Error::Invalid)?;
        let engines = self.engines().await;
        let previews = engines.iter().map(|engine| {
            let request = self.client.post(url(*engine, "preview")).json(set);
            self.send::<Preview>(request.timeout(PREVIEW_TIMEOUT))
        });
        let mut total = Preview::default();
        let mut failure = Some("found no engines".to_owned());
        for (engine, preview) in engines.iter().zip(join_all(previews).await) {
            let preview = match preview {
                Ok(preview) => preview,
                Err(error) => {
                    tracing::warn!(%engine, error, "No preview");
                    failure = failure.map(|_| format!("no preview from {engine}: {error}"));
                    continue;
                }
            };
            failure = None;
            total.examined += preview.examined;
            total.examined_logs += preview.examined_logs;
            total.would_keep_logs += preview.would_keep_logs;
            total.would_keep += preview.would_keep;
            total.would_keep_spans += preview.would_keep_spans;
            total.reaches_back_seconds =
                total.reaches_back_seconds.max(preview.reaches_back_seconds);
            for (policy, count) in preview.by_policy {
                *total.by_policy.entry(policy).or_default() += count;
            }
        }
        match failure {
            Some(failure) => Err(Error::Unavailable(failure)),
            None => Ok(total),
        }
    }

    pub async fn change(
        &self,
        change: String,
        options: Options,
        edit: impl FnOnce(&mut PolicySet) -> Result<(), Error>,
    ) -> Result<Changed, Error> {
        let (base, mut set) = {
            let state = self.state.lock().await;
            state.check_idle(options)?;
            let entry = state.rollouts.saved.stable_entry();
            (entry.version.version, entry.version.set.clone())
        };
        edit(&mut set)?;
        set.validate().map_err(Error::Invalid)?;
        let old = self.stable().await.set.policies;
        let new = set.policies.iter();
        let new = new.filter(|(id, policy)| old.get(*id) != Some(policy));
        let look_backs: Vec<_> = new
            .map(|(id, policy)| (id.clone(), policy.clone()))
            .collect();

        let preview = match self.preview(&set).await {
            // A forced change must work while an engine is down.
            Err(_) if options.force => Preview::default(),
            preview => preview?,
        };
        let shares = [
            ("traces", preview.would_keep, preview.examined),
            (
                "log records",
                preview.would_keep_logs,
                preview.examined_logs,
            ),
        ];
        for (what, kept, examined) in shares {
            let share = kept as f64 / examined.max(1) as f64;
            if share > self.config.max_share && !options.force {
                return Err(Error::Refused(format!(
                    "would keep {} of recently dropped {what}, over the limit of {}",
                    percent(share),
                    percent(self.config.max_share),
                )));
            }
        }

        // The preview ran without the lock, so another change may have come first.
        let mut state = self.state.lock().await;
        state.check_idle(options)?;
        if state.rollouts.saved.stable != base {
            return Err(Error::Refused(
                "the policies changed meanwhile, try again".into(),
            ));
        }
        let changed = self.start(&mut state, change, set, options, preview)?;
        if let Some(tempo) = self.config.tempo.as_ref().filter(|_| options.look_back) {
            // Changes come one at a time, so there is one policy at most.
            for (id, policy) in look_backs {
                let look_back = LookBack {
                    job: Job {
                        id,
                        policy,
                        tempo: tempo.clone(),
                    },
                    unheard: None,
                    attempts: 0,
                };
                state.unfinished.insert(changed.version, look_back);
            }
        }
        Ok(changed)
    }

    /// Goes back to an earlier version on every engine at once, and stops a change that
    /// is still on the canary.
    pub async fn restore(&self, version: u64) -> Result<Changed, Error> {
        let mut state = self.state.lock().await;
        let earlier = state
            .rollouts
            .saved
            .entries
            .iter()
            .find(|entry| entry.version.version == version);
        let set = earlier
            .ok_or(Error::NotFound(format!("no version {version}")))?
            .version
            .set
            .clone();
        let options = Options {
            force: true,
            now: true,
            ..Options::default()
        };
        let change = format!("restored version {version}");
        self.start(&mut state, change, set, options, Preview::default())
    }

    fn start(
        &self,
        state: &mut State,
        change: String,
        set: PolicySet,
        options: Options,
        preview: Preview,
    ) -> Result<Changed, Error> {
        let mut rollouts = state.rollouts.clone();
        let version = rollouts.start(change, set, options, now());
        self.save(&rollouts.saved)?;
        state.rollouts = rollouts;
        Ok(Changed {
            version,
            outcome: match options.now {
                true => Outcome::Applied,
                false => Outcome::Canary,
            },
            preview,
        })
    }

    fn save(&self, saved: &Saved) -> Result<(), Error> {
        let Some(file) = &self.config.file else {
            return Ok(());
        };
        let write = || -> std::io::Result<()> {
            let temporary = file.with_extension("tmp");
            std::fs::write(&temporary, serde_json::to_vec_pretty(saved)?)?;
            std::fs::rename(&temporary, file)
        };
        write().map_err(|error| Error::Internal(format!("cannot save the policies: {error}")))
    }

    /// Compares every engine with the version it should run, and corrects it. It is meant
    /// to be called about once a second. It asks all engines at the same time, so that one
    /// that hangs doesn't hold up the others.
    pub async fn tick(&self) {
        let engines = self.engines().await;
        let answers = join_all(engines.iter().map(|engine| self.get::<Status>(*engine))).await;
        let mut reports = Vec::new();
        for (engine, answer) in engines.into_iter().zip(answers) {
            match answer {
                Ok(status) => reports.push((engine, status)),
                Err(error) => tracing::warn!(%engine, error, "An engine does not answer"),
            }
        }

        let orders = {
            let mut state = self.state.lock().await;
            let state = &mut *state;
            let baseline = state.rollouts.saved.stable_entry().version.set.baseline;
            for (_, status) in &mut reports {
                status.limits = self.limits(baseline);
            }
            state.hits.clear();
            for (policy, count) in reports.iter().flat_map(|(_, status)| &status.decided_by) {
                *state.hits.entry(policy.clone()).or_default() += count;
            }
            if !reports.is_empty() {
                let raised = state.raised.insert(Raised::new());
                for (service, instances) in reports.iter().flat_map(|(_, status)| &status.raised) {
                    let known = raised.entry(service.clone()).or_default();
                    for (instance, version) in instances {
                        // One that changed to another engine is known to both for a while.
                        let latest = known.entry(instance.clone()).or_default();
                        *latest = (*latest).max(*version);
                    }
                }
            }
            let passed = state
                .ticked
                .map_or(Duration::ZERO, |ticked| ticked.elapsed());
            state.ticked = Some(Instant::now());
            // After a pause, such as of the whole machine, nobody has watched the canary.
            let passed = passed.min(MOST_BETWEEN_TICKS);
            state.hear_about_look_backs(&reports, passed);
            let (orders, changed) = state.rollouts.observe(reports, passed);
            if changed && let Err(error) = self.save(&state.rollouts.saved) {
                tracing::error!(?error, "The outcome is only in memory");
            }
            orders
        };

        let limits = self.limits(self.stable().await.set.baseline);
        // Long enough for the trial and some lost messages.
        let trial = format!(
            "version?trialSeconds={}",
            self.config.canary.as_secs() * 2 + 30
        );
        let sent = orders.iter().map(async |order| {
            let path = match order.on_trial {
                true => &*trial,
                false => "version",
            };
            let request = self.client.put(url(order.engine, path));
            let request = request.json(&order.version).timeout(ORDER_TIMEOUT);
            self.send::<Status>(request).await
        });
        let replies = join_all(sent).await;
        let look_backs = {
            let mut state = self.state.lock().await;
            for (order, reply) in orders.into_iter().zip(replies) {
                let (engine, version) = (order.engine, order.version.version);
                match &reply {
                    Ok(_) => tracing::info!(%engine, version, "Applied policies"),
                    Err(error) => tracing::warn!(%engine, error, "Could not apply policies"),
                }
                let report = reply.ok().map(|status| Status { limits, ..status });
                state.rollouts.ordered(engine, version, report);
            }
            state.rollouts.look_backs()
        };
        if look_backs.is_empty() {
            self.look_back_in_tempo().await;
            return;
        }

        let asked = look_backs.iter().map(|engine| {
            let request = self.client.post(url(*engine, "look-back"));
            self.send::<Recovered>(request)
        });
        let replies = join_all(asked).await;
        let mut state = self.state.lock().await;
        for (engine, reply) in look_backs.into_iter().zip(replies) {
            match reply {
                Ok(recovered) => {
                    tracing::info!(%engine, ?recovered, "Looked back");
                    state.rollouts.looked_back(engine, recovered);
                }
                Err(error) => tracing::warn!(%engine, error, "Could not look back"),
            }
        }
        if let Err(error) = self.save(&state.rollouts.saved) {
            tracing::error!(?error, "What was recovered is only in memory");
        }
    }

    /// Starts what no engine is doing yet. An engine that recovered from its memory first
    /// knows what not to fetch again.
    async fn look_back_in_tempo(&self) {
        let wanted = self.state.lock().await.look_back_to_start();
        let Some((version, job, engines)) = wanted else {
            return;
        };
        for engine in engines {
            let path = format!("look-back/{version}");
            let request = self.client.post(url(engine, &path)).json(&job);
            let reply = self
                .send::<Status>(request.timeout(ORDER_TIMEOUT))
                .await
                .map(drop);
            match reply {
                Ok(()) => {
                    tracing::info!(%engine, version, "Looks back in Tempo");
                    let mut state = self.state.lock().await;
                    if let Some(look_back) = state.unfinished.get_mut(&version) {
                        look_back.unheard = Some(Duration::ZERO);
                        look_back.attempts += 1;
                    }
                    return;
                }
                Err(error) => tracing::warn!(%engine, error, "Can't look back in Tempo now"),
            }
        }
    }

    fn limits(&self, baseline: Baseline) -> [f64; 2] {
        [baseline.traces, baseline.logs].map(|share| self.config.max_share.max(share / 100.0))
    }

    async fn engines(&self) -> Vec<SocketAddr> {
        let mut engines = Vec::new();
        for host in self.config.engines.split(',') {
            match tokio::net::lookup_host(host.trim()).await {
                Ok(addresses) => engines.extend(addresses),
                Err(error) => tracing::warn!(host, %error, "Cannot find engines"),
            }
        }
        engines.sort();
        engines.dedup();
        engines
    }

    async fn get<T: DeserializeOwned>(&self, engine: SocketAddr) -> Result<T, String> {
        let request = self.client.get(url(engine, "status"));
        self.send(request.timeout(Duration::from_secs(2))).await
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, String> {
        let request = match &self.config.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        };
        let response = request.send().await.map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(format!(
                "{status}: {}",
                response.text().await.unwrap_or_default()
            ));
        }
        response.json().await.map_err(|error| error.to_string())
    }
}

impl Report for Status {
    fn started(&self) -> u64 {
        self.started
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn on_trial(&self) -> bool {
        self.on_trial
    }

    fn trouble(&self, before: &Self, others: &[(&Self, &Self)], force: bool) -> Option<String> {
        let failed = |before: &Self, after: &Self| {
            let failures = |status: &Self| status.counters.others.get("forwardFailures").copied();
            failures(after) > failures(before)
        };
        // When the others can't forward either, it is the backend and not the change.
        if failed(before, self) && !others.iter().any(|(before, after)| failed(before, after)) {
            return Some("the canary could not forward what it kept".into());
        }
        if force {
            return None;
        }
        let (before, after) = (&before.counters, &self.counters);
        let traces = (
            "traces",
            after.traces_kept - before.traces_kept,
            after.traces_dropped - before.traces_dropped,
        );
        let logs = (
            "log records",
            after.logs_kept - before.logs_kept,
            after.logs_dropped - before.logs_dropped,
        );
        let mut both = [traces, logs].into_iter().zip(self.limits);
        both.find_map(|((what, kept, dropped), limit)| {
            let share = kept as f64 / (kept + dropped).max(1) as f64;
            // A handful says nothing about the share.
            (kept + dropped >= 100 && share > limit).then(|| {
                format!(
                    "the canary kept {} of {what}, over the limit of {}",
                    percent(share),
                    percent(limit)
                )
            })
        })
    }
}

impl State {
    fn hear_about_look_backs(&mut self, reports: &[(SocketAddr, Status)], passed: Duration) {
        self.running = reports
            .iter()
            .map(|(engine, status)| (*engine, status.version))
            .collect();
        let mut heard: BTreeMap<u64, &Progress> = BTreeMap::new();
        for (version, progress) in reports.iter().flat_map(|(_, status)| &status.look_backs) {
            // Two engines do the same one if the first only seemed to be gone.
            let best = heard.entry(*version).or_insert(progress);
            if (progress.done, progress.traces) > (best.done, best.traces) {
                *best = progress;
            }
        }
        self.unfinished.retain(|version, look_back| {
            let Some(unheard) = &mut look_back.unheard else {
                return true;
            };
            if let Some(progress) = heard.get(version) {
                *unheard = Duration::ZERO;
                return !progress.done;
            }
            *unheard += passed;
            if *unheard > UNHEARD_FOR {
                look_back.unheard = None;
            }
            true
        });
        for (version, progress) in heard {
            self.look_backs.insert(version, progress.clone());
        }
        while self.look_backs.len() > LOOK_BACKS {
            self.look_backs.pop_first();
        }
    }

    /// The next look-back that no engine is doing, and the engines that could.
    fn look_back_to_start(&mut self) -> Option<(u64, Job, Vec<SocketAddr>)> {
        let saved = &self.rollouts.saved;
        let mut given_up = Vec::new();
        self.unfinished.retain(|version, look_back| {
            let entry = saved.entry(*version).map(|entry| entry.outcome);
            let policies = &saved.stable_entry().version.set.policies;
            let is_in_force = policies.get(&look_back.job.id) == Some(&look_back.job.policy);
            match entry {
                Some(Outcome::Canary) => true,
                Some(Outcome::Applied) if !is_in_force => {
                    given_up.push((*version, "it ended first"));
                    false
                }
                Some(Outcome::Applied)
                    if look_back.unheard.is_none() && look_back.attempts >= ATTEMPTS =>
                {
                    given_up.push((*version, "the engines that looked back stopped"));
                    false
                }
                Some(Outcome::Applied) => true,
                _ => false,
            }
        });
        for (version, problem) in given_up {
            let progress = self.look_backs.entry(version).or_default();
            progress.done = true;
            progress.problem = Some(problem.into());
        }
        let is_applied = |version| {
            let entry = saved.entry(version);
            entry.is_some_and(|entry| entry.outcome == Outcome::Applied)
        };
        let waiting = |(version, look_back): &(&u64, &LookBack)| {
            look_back.unheard.is_none() && is_applied(**version)
        };
        let (version, look_back) = self.unfinished.iter().find(waiting)?;
        let engines = self.running.iter().filter(|(_, runs)| runs >= version);
        let engines = engines.map(|(engine, _)| *engine).collect();
        Some((*version, look_back.job.clone(), engines))
    }

    fn check_idle(&self, options: Options) -> Result<(), Error> {
        match self.rollouts.on_trial() {
            Some(version) if !options.now => Err(Error::Refused(format!(
                "version {version} is still on the canary",
            ))),
            _ => Ok(()),
        }
    }
}

fn url(engine: SocketAddr, path: &str) -> String {
    format!("http://{engine}/{path}")
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}
