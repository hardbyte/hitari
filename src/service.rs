//! The control plane. It owns the numbered policy sets and brings the engines to them.
//!
//! A change starts on one engine, the canary. Traces are spread over the engines by
//! trace ID, so the canary sees a fair sample of all traffic. After a while the change
//! goes to every engine, or is undone if the canary got into trouble.
//!
//! Each tick compares the version that every engine runs with the one it should run, and
//! corrects it. An engine that restarts or joins is brought up to date the same way.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::engine::{Hits, Preview, Recovered, Version};
use crate::policy::{PolicySet, now};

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
    /// What the engines ask for as `API_TOKEN`.
    pub token: Option<String>,
    /// New versions get a higher number than this, for an owner that saves them itself. An
    /// engine could otherwise have another version with the same number.
    pub last: u64,
}

/// The versions kept to go back to.
const VERSIONS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Canary,
    Applied,
    RolledBack,
    Superseded,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub version: Version,
    pub at: u64,
    pub change: String,
    pub outcome: Outcome,
    /// Why it was rolled back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What it brought back, once it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Recovered>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    /// The version that every engine but the canary should run.
    stable: u64,
    entries: Vec<Entry>,
}

struct Rollout {
    version: u64,
    options: Options,
    canary: Option<Canary>,
    since: Instant,
}

struct Canary {
    engine: SocketAddr,
    before: Status,
    since: Instant,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// Also bring back matching traces that were already dropped.
    pub look_back: bool,
    /// Skip the checks on how much a change keeps.
    pub force: bool,
    /// Skip the canary, for when a change cannot wait.
    pub now: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    started: u64,
    version: u64,
    counters: Counters,
    decided_by: Hits,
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

struct State {
    saved: Saved,
    rollout: Option<Rollout>,
    /// Set when an applied change should also reach back.
    look_back: Option<u64>,
    /// What each policy decided, over all engines that answered last.
    hits: Hits,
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
        let mut saved = match file {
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
        // How the canary was doing is not saved, so an unfinished change is undone.
        for entry in &mut saved.entries {
            if entry.outcome == Outcome::Canary {
                entry.outcome = Outcome::RolledBack;
                entry.reason = Some("the policy service restarted".into());
            }
        }
        Ok(Arc::new(Self {
            config,
            client: Client::builder().timeout(Duration::from_secs(20)).build()?,
            state: Mutex::new(State {
                saved,
                rollout: None,
                look_back: None,
                hits: Hits::new(),
            }),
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
            let canary = state.rollout.as_ref().map(|rollout| rollout.version);
            (state.saved.stable_entry().version.clone(), canary)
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
        self.state.lock().await.saved.stable_entry().version.clone()
    }

    /// The highest version number given out.
    pub async fn last(&self) -> u64 {
        let state = self.state.lock().await;
        let last = state.saved.entries.last();
        last.map_or(0, |last| last.version.version)
            .max(self.config.last)
    }

    /// Whether a change can start.
    pub async fn is_idle(&self) -> bool {
        self.state.lock().await.rollout.is_none()
    }

    pub async fn version(&self, version: u64) -> Option<Entry> {
        self.state.lock().await.saved.entry(version).cloned()
    }

    /// What each policy decided since it last changed, over all engines.
    pub async fn hits(&self) -> Hits {
        self.state.lock().await.hits.clone()
    }

    pub async fn versions(&self) -> Vec<Entry> {
        self.state.lock().await.saved.entries.clone()
    }

    /// What a set would keep of the traces that all engines dropped recently.
    pub async fn preview(&self, set: &PolicySet) -> Result<Preview, Error> {
        set.validate().map_err(Error::Invalid)?;
        let mut total = Preview::default();
        for engine in self.engines().await {
            let preview: Preview = self
                .send(self.client.post(url(engine, "preview")).json(set))
                .await
                .map_err(|error| {
                    Error::Unavailable(format!("no preview from {engine}: {error}"))
                })?;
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
        Ok(total)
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
            let entry = state.saved.stable_entry();
            (entry.version.version, entry.version.set.clone())
        };
        edit(&mut set)?;
        set.validate().map_err(Error::Invalid)?;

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
        if state.saved.stable != base {
            return Err(Error::Refused(
                "the policies changed meanwhile, try again".into(),
            ));
        }
        self.start(&mut state, change, set, options, preview)
    }

    /// Goes back to an earlier version on every engine at once, and stops a change that
    /// is still on the canary.
    pub async fn restore(&self, version: u64) -> Result<Changed, Error> {
        let mut state = self.state.lock().await;
        let earlier = state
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
        let mut saved = state.saved.clone();
        if let Some(rollout) = &state.rollout {
            saved.finish(rollout.version, Outcome::Superseded, None);
        }
        let last = saved.entries.last().map_or(0, |last| last.version.version);
        let version = last.max(self.config.last) + 1;
        let outcome = if options.now {
            Outcome::Applied
        } else {
            Outcome::Canary
        };
        saved.entries.push(Entry {
            version: Version { version, set },
            at: now(),
            change,
            outcome,
            reason: None,
            recovered: None,
        });
        if options.now {
            saved.stable = version;
        }
        if saved.entries.len() > VERSIONS {
            let stable = saved.stable;
            let oldest = saved
                .entries
                .iter()
                .position(|entry| entry.version.version != stable);
            oldest.map(|index| saved.entries.remove(index));
        }
        self.save(&saved)?;
        state.saved = saved;
        state.look_back = (options.now && options.look_back).then_some(version);
        state.rollout = (!options.now).then(|| Rollout {
            version,
            options,
            canary: None,
            since: Instant::now(),
        });
        Ok(Changed {
            version,
            outcome,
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
    /// to be called about once a second.
    pub async fn tick(&self) {
        let engines = self.engines().await;
        let mut statuses = Vec::new();
        for engine in engines {
            match self.get::<Status>(engine).await {
                Ok(status) => statuses.push((engine, status)),
                Err(error) => tracing::warn!(%engine, error, "An engine does not answer"),
            }
        }

        // Held to the end, so that a change cannot start between judging and applying.
        let mut state = self.state.lock().await;
        self.judge(&mut state, &statuses);
        state.hits.clear();
        for (policy, count) in statuses.iter().flat_map(|(_, status)| &status.decided_by) {
            *state.hits.entry(policy.clone()).or_default() += count;
        }
        let stable = state.saved.stable;
        for (engine, status) in &statuses {
            let rollout = state.rollout.as_mut();
            let canary = rollout.filter(|rollout| match &rollout.canary {
                Some(canary) => canary.engine == *engine,
                None => true,
            });
            let wanted = canary.as_ref().map_or(stable, |rollout| rollout.version);
            if status.version == wanted {
                continue;
            }
            let Some(version) = state.saved.entry(wanted).map(|entry| entry.version.clone()) else {
                continue;
            };
            let request = self.client.put(url(*engine, "version")).json(&version);
            match self.send::<Status>(request).await {
                Ok(before) => {
                    tracing::info!(%engine, version = wanted, "Applied policies");
                    if let Some(rollout) = &mut state.rollout
                        && rollout.version == wanted
                    {
                        rollout.canary = Some(Canary {
                            engine: *engine,
                            before,
                            since: Instant::now(),
                        });
                    }
                }
                Err(error) => tracing::warn!(%engine, error, "Could not apply policies"),
            }
        }

        if let Some(version) = state.look_back.take_if(|version| *version == stable) {
            let mut total = Recovered::default();
            for (engine, _) in &statuses {
                let request = self.client.post(url(*engine, "look-back"));
                match self.send::<Recovered>(request).await {
                    Ok(recovered) => {
                        total.traces += recovered.traces;
                        total.logs += recovered.logs;
                    }
                    Err(error) => tracing::warn!(%engine, error, "Could not look back"),
                }
            }
            tracing::info!(version, ?total, "Looked back");
            if let Some(entry) = state.saved.entry_mut(version) {
                entry.recovered = Some(total);
            }
            if let Err(error) = self.save(&state.saved) {
                tracing::error!(?error, "What was recovered is only in memory");
            }
        }
    }

    /// Ends the canary's trial if it failed or lasted long enough.
    fn judge(&self, state: &mut State, statuses: &[(SocketAddr, Status)]) {
        let Some(rollout) = &state.rollout else {
            return;
        };
        let verdict = match &rollout.canary {
            None if rollout.since.elapsed() > self.config.canary * 2 => {
                Some(Err("no engine accepted it".to_owned()))
            }
            None => None,
            Some(canary) => {
                let status = statuses.iter().find(|(engine, _)| *engine == canary.engine);
                let status = status.map(|(_, status)| status);
                let baseline = state.saved.stable_entry().version.set.baseline;
                let limit = |baseline: f64| match rollout.options.force {
                    true => 1.0,
                    false => self.config.max_share.max(baseline / 100.0),
                };
                let limits = [limit(baseline.traces), limit(baseline.logs)];
                match canary.trouble(status, rollout.version, limits) {
                    Some(reason) => Some(Err(reason)),
                    None if canary.since.elapsed() >= self.config.canary => Some(Ok(())),
                    None => None,
                }
            }
        };
        let (version, look_back) = (rollout.version, rollout.options.look_back);
        match verdict {
            None => return,
            Some(Ok(())) => {
                tracing::info!(
                    version,
                    "The canary did well, so every engine gets the policies"
                );
                state.saved.stable = version;
                state.saved.finish(version, Outcome::Applied, None);
                state.look_back = look_back.then_some(version);
            }
            Some(Err(reason)) => {
                tracing::warn!(version, reason, "Rolled back");
                state
                    .saved
                    .finish(version, Outcome::RolledBack, Some(reason));
            }
        }
        state.rollout = None;
        if let Err(error) = self.save(&state.saved) {
            tracing::error!(?error, "The outcome is only in memory");
        }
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

impl Canary {
    fn trouble(&self, status: Option<&Status>, version: u64, limits: [f64; 2]) -> Option<String> {
        let Some(status) = status else {
            return Some("the canary stopped answering".into());
        };
        if status.started != self.before.started || status.version != version {
            return Some("the canary restarted".into());
        }
        let failures = |status: &Status| status.counters.others.get("forwardFailures").copied();
        if failures(status) > failures(&self.before) {
            return Some("the canary could not forward what it kept".into());
        }
        let (before, after) = (&self.before.counters, &status.counters);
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
        let mut both = [traces, logs].into_iter().zip(limits);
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
    fn check_idle(&self, options: Options) -> Result<(), Error> {
        match &self.rollout {
            Some(rollout) if !options.now => Err(Error::Refused(format!(
                "version {} is still on the canary",
                rollout.version
            ))),
            _ => Ok(()),
        }
    }
}

impl Saved {
    fn entry(&self, version: u64) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.version.version == version)
    }

    fn entry_mut(&mut self, version: u64) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.version.version == version)
    }

    fn stable_entry(&self) -> &Entry {
        self.entry(self.stable)
            .expect("the stable version is never removed")
    }

    fn finish(&mut self, version: u64, outcome: Outcome, reason: Option<String>) {
        if let Some(entry) = self.entry_mut(version) {
            entry.outcome = outcome;
            entry.reason = reason;
        }
    }
}

fn url(engine: SocketAddr, path: &str) -> String {
    format!("http://{engine}/{path}")
}

fn percent(share: f64) -> String {
    format!("{:.0}%", share * 100.0)
}
