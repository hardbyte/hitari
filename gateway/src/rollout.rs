//! How a change reaches the engines. This is only the decisions: it reads no clock and
//! sends nothing, so that `tests/model.rs` can check it for every order of events.
//!
//! A change starts on one engine, the canary. After a trial it goes to every engine, or is
//! undone if the canary did badly. A canary that is lost says little about the change, as
//! nodes fail too, so the trial starts again once on another engine.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::engine::{Recovered, Version};
use crate::policy::PolicySet;

/// The versions kept to go back to.
const VERSIONS: usize = 500;
/// A canary that doesn't answer for this long is lost.
const LOST_AFTER: Duration = Duration::from_secs(5);
/// How long engines that did not answer are still asked to look back.
const LOOK_BACK_FOR: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Canary,
    Applied,
    RolledBack,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Entry<S = PolicySet> {
    #[serde(flatten)]
    pub version: Version<S>,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Saved<S = PolicySet> {
    /// The version that every engine but the canary should run.
    pub stable: u64,
    pub entries: Vec<Entry<S>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// Also bring back matching traces that were already dropped.
    pub look_back: bool,
    /// Skip the checks on how much a change keeps.
    pub force: bool,
    /// Skip the canary, for when a change cannot wait.
    pub now: bool,
}

/// What an engine says about itself.
pub trait Report {
    /// Differs after each start of the engine.
    fn started(&self) -> u64;
    fn version(&self) -> u64;
    /// Whether it goes back by itself.
    fn on_trial(&self) -> bool;
    /// What went wrong since `before`, if anything did. `others` are the reports of the
    /// other engines from the same two moments.
    fn trouble(&self, before: &Self, others: &[(&Self, &Self)], force: bool) -> Option<String>;
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Rollout<E, R> {
    version: u64,
    options: Options,
    canary: Option<Canary<E, R>>,
    /// Since when no engine has taken it.
    waited: Duration,
    /// The engine that was lost with it, or did not take it.
    avoid: Option<E>,
    lost: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Canary<E, R> {
    engine: E,
    before: R,
    others: Vec<(E, R)>,
    healthy: Duration,
    silent: Duration,
}

/// What one engine should do next.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Order<E, S = PolicySet> {
    pub engine: E,
    pub version: Version<S>,
    /// An engine does not save a version on trial, so that one that crashes on it starts
    /// again without it. It also goes back by itself when no other order follows, so that a
    /// trial ends even if whoever watches it is gone.
    pub on_trial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LookBack<E> {
    version: u64,
    done: BTreeSet<E>,
    left: Duration,
}

/// `E` names an engine, and `R` is what it reports.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rollouts<E, R, S = PolicySet> {
    trial: Duration,
    /// New versions get a higher number than this.
    last: u64,
    pub saved: Saved<S>,
    rollout: Option<Rollout<E, R>>,
    look_back: Option<LookBack<E>>,
    seen: BTreeMap<E, R>,
}

impl<E: Clone + Ord, R: Report + Clone, S: Clone> Rollouts<E, R, S> {
    /// Goes on from what was saved. How a canary was doing is not saved, so an unfinished
    /// change is undone.
    pub fn new(trial: Duration, last: u64, mut saved: Saved<S>) -> Self {
        for entry in &mut saved.entries {
            if entry.outcome == Outcome::Canary {
                entry.outcome = Outcome::RolledBack;
                entry.reason = Some("the policy service restarted".into());
            }
        }
        Self {
            trial,
            last,
            saved,
            rollout: None,
            look_back: None,
            seen: BTreeMap::new(),
        }
    }

    /// The version on trial, if there is one.
    pub fn on_trial(&self) -> Option<u64> {
        self.rollout.as_ref().map(|rollout| rollout.version)
    }

    /// The highest version number given out.
    pub fn last(&self) -> u64 {
        let last = self.saved.entries.last();
        last.map_or(0, |last| last.version.version).max(self.last)
    }

    /// Makes `set` a new version. What is saved must reach the disk before any order is
    /// carried out, or its number could be given out twice.
    pub fn start(&mut self, change: String, set: S, options: Options, at: u64) -> u64 {
        if let Some(rollout) = self.rollout.take() {
            self.saved
                .finish(rollout.version, Outcome::Superseded, None);
        }
        let version = self.last() + 1;
        self.saved.entries.push(Entry {
            version: Version { version, set },
            at,
            change,
            outcome: match options.now {
                true => Outcome::Applied,
                false => Outcome::Canary,
            },
            reason: None,
            recovered: None,
        });
        self.look_back = None;
        if options.now {
            self.saved.stable = version;
            self.look_back_later(version, options);
        } else {
            self.rollout = Some(Rollout {
                version,
                options,
                canary: None,
                waited: Duration::ZERO,
                avoid: None,
                lost: false,
            });
        }
        if self.saved.entries.len() > VERSIONS {
            let stable = self.saved.stable;
            let mut entries = self.saved.entries.iter();
            let oldest = entries.position(|entry| entry.version.version != stable);
            oldest.map(|index| self.saved.entries.remove(index));
        }
        version
    }

    /// Takes in the reports of the engines that answered, `passed` after the last ones, and
    /// says what each of them should run instead. Returns whether what is saved changed.
    pub fn observe(&mut self, reports: Vec<(E, R)>, passed: Duration) -> (Vec<Order<E, S>>, bool) {
        self.seen = reports.into_iter().collect();
        if let Some(look_back) = &mut self.look_back {
            look_back.left = look_back.left.saturating_sub(passed);
            if look_back.left.is_zero() {
                self.look_back = None;
            }
        }
        let changed = self.judge(passed);
        let trial = self.rollout.as_ref().and_then(|rollout| {
            let engine = match &rollout.canary {
                Some(canary) => Some(canary.engine.clone()),
                None => {
                    let mut others = self
                        .seen
                        .keys()
                        .filter(|e| Some(*e) != rollout.avoid.as_ref());
                    others.next().or(self.seen.keys().next()).cloned()
                }
            };
            Some((engine?, rollout.version))
        });
        let mut orders = Vec::new();
        for (engine, report) in &self.seen {
            let wanted = match &trial {
                Some((canary, version)) if canary == engine => *version,
                _ => self.saved.stable,
            };
            let on_trial = Some(wanted) == self.on_trial();
            // A canary that has the version from an order whose reply was lost gets it again,
            // because its trial is measured from the reply.
            let unmeasured = on_trial && self.rollout.as_ref().is_some_and(|r| r.canary.is_none());
            // One whose trial went well must be told, or it goes back.
            let is_right = report.version() == wanted && report.on_trial() == on_trial;
            if (!is_right || unmeasured)
                && let Some(entry) = self.saved.entry(wanted)
            {
                orders.push(Order {
                    engine: engine.clone(),
                    version: entry.version.clone(),
                    on_trial,
                });
            }
        }
        (orders, changed)
    }

    /// Tells how an order went: the engine's report right after it, or `None` when it
    /// failed or got no reply.
    pub fn ordered(&mut self, engine: E, version: u64, report: Option<R>) {
        let Some(rollout) = &mut self.rollout else {
            return;
        };
        if rollout.version != version || rollout.canary.is_some() {
            return;
        }
        match report {
            None => rollout.avoid = Some(engine),
            Some(before) => {
                let others = self.seen.iter().filter(|(other, _)| **other != engine);
                rollout.canary = Some(Canary {
                    others: others.map(|(e, r)| (e.clone(), r.clone())).collect(),
                    engine,
                    before,
                    healthy: Duration::ZERO,
                    silent: Duration::ZERO,
                });
            }
        }
    }

    /// The engines that should look back now, and have not done so.
    pub fn look_backs(&self) -> Vec<E> {
        let Some(look_back) = &self.look_back else {
            return Vec::new();
        };
        let ready = self
            .seen
            .iter()
            .filter(|(engine, _)| !look_back.done.contains(engine));
        ready.map(|(engine, _)| engine.clone()).collect()
    }

    pub fn looked_back(&mut self, engine: E, recovered: Recovered) {
        let Some(look_back) = &mut self.look_back else {
            return;
        };
        look_back.done.insert(engine);
        let version = look_back.version;
        if let Some(entry) = self.saved.entry_mut(version) {
            let total = entry.recovered.get_or_insert_default();
            total.traces += recovered.traces;
            total.logs += recovered.logs;
        }
    }

    fn look_back_later(&mut self, version: u64, options: Options) {
        self.look_back = options.look_back.then_some(LookBack {
            version,
            done: BTreeSet::new(),
            left: LOOK_BACK_FOR,
        });
    }

    /// Ends the trial if it failed or lasted long enough. Returns whether it did.
    fn judge(&mut self, passed: Duration) -> bool {
        let Some(rollout) = &mut self.rollout else {
            return false;
        };
        // When nobody answers, the cause is likely on this side.
        if self.seen.is_empty() {
            return false;
        }
        let Some(canary) = &mut rollout.canary else {
            rollout.waited += passed;
            if rollout.waited <= self.trial * 2 {
                return false;
            }
            self.undo("no engine accepted it".into());
            return true;
        };
        let lost = match self.seen.get(&canary.engine) {
            None => {
                canary.silent += passed;
                if canary.silent < LOST_AFTER {
                    return false;
                }
                "the canary stopped answering"
            }
            Some(report) if report.started() != canary.before.started() => "the canary restarted",
            Some(report) if report.version() != rollout.version => {
                "the canary went back to another version"
            }
            Some(report) => {
                canary.silent = Duration::ZERO;
                canary.healthy += passed;
                let others = canary.others.iter().filter_map(|(engine, before)| {
                    let report = self.seen.get(engine)?;
                    (report.started() == before.started()).then_some((before, report))
                });
                let others: Vec<_> = others.collect();
                let force = rollout.options.force;
                if let Some(reason) = report.trouble(&canary.before, &others, force) {
                    self.undo(reason);
                    return true;
                }
                if canary.healthy < self.trial {
                    return false;
                }
                let (version, options) = (rollout.version, rollout.options);
                self.saved.stable = version;
                self.saved.finish(version, Outcome::Applied, None);
                self.rollout = None;
                self.look_back_later(version, options);
                return true;
            }
        };
        if rollout.lost {
            self.undo(format!("{lost}, for the second time"));
            return true;
        }
        rollout.lost = true;
        rollout.avoid = rollout.canary.take().map(|canary| canary.engine);
        rollout.waited = Duration::ZERO;
        false
    }

    fn undo(&mut self, reason: String) {
        if let Some(rollout) = self.rollout.take() {
            tracing::warn!(version = rollout.version, reason, "Rolled back");
            self.saved
                .finish(rollout.version, Outcome::RolledBack, Some(reason));
        }
    }
}

impl<S> Saved<S> {
    pub fn entry(&self, version: u64) -> Option<&Entry<S>> {
        self.entries
            .iter()
            .find(|entry| entry.version.version == version)
    }

    fn entry_mut(&mut self, version: u64) -> Option<&mut Entry<S>> {
        self.entries
            .iter_mut()
            .find(|entry| entry.version.version == version)
    }

    pub fn stable_entry(&self) -> &Entry<S> {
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
