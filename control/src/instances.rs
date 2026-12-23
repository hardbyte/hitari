//! What services ask and hear. Nobody proves who they are here, so an answer says neither who
//! asked for an override nor why, and what services say is only counted and shown.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hitari_core::{Condition, Level, Levels};
use serde::{Deserialize, Serialize};

use crate::crd::Service;

/// How often services ask, in seconds.
const ASK_EVERY: u64 = 5;
/// One that was not heard of for longer than this stopped.
const HEARD_OF_FOR: Duration = Duration::from_secs(3 * ASK_EVERY + 1);
const MOST_INSTANCES: usize = 50_000;
const LONGEST_NAME: usize = 253;
const LONGEST_PROBLEM: usize = 200;
const LONGEST_USUAL: usize = 1000;
/// How many names of other services a message offers.
const MOST_OTHERS: usize = 10;
/// How many services the status of a policy lists.
const MOST_SERVICES: usize = 200;

#[derive(Debug, Deserialize)]
pub struct Question {
    pub namespace: String,
    pub service: String,
    pub instance: String,
    /// Its levels without overrides.
    #[serde(default)]
    pub usual: String,
    /// The overrides that are in force in this instance.
    #[serde(default)]
    pub overrides: Vec<Report>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub name: String,
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub spans: u64,
    #[serde(default)]
    pub removed: u64,
    #[serde(default)]
    pub skipped: u64,
    /// The instance can't follow it.
    #[serde(default)]
    pub is_refused: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    ask_every: u64,
    pub overrides: Vec<Ask>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    pub name: String,
    pub levels: Levels,
    pub except: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<Condition>,
    /// Unix seconds.
    pub expires_at: i64,
}

impl Answer {
    pub fn new(overrides: Vec<Ask>) -> Self {
        Self {
            ask_every: ASK_EVERY,
            overrides,
        }
    }
}

/// What the instances of a service say about one override.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub instances: u32,
    /// Those that follow it.
    pub confirmed: u32,
    /// Those that can't.
    pub refused: u32,
    pub added: u64,
    pub spans: u64,
    pub removed: u64,
    pub skipped: u64,
    pub problem: Option<String>,
    /// When there are no instances: the services that do ask in the same namespace.
    pub others: Vec<String>,
}

/// Its namespace, service and name.
type Instance = [String; 3];

/// Names of services are shown to people and agents, so they can't be any text.
fn is_plain(name: &str) -> bool {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    name.len() <= 63 && name.chars().all(is_plain)
}

/// Which services run in each namespace, with how many instances of each, and their usual levels.
#[derive(Debug, Default)]
pub struct Running(HashMap<String, BTreeMap<String, (u32, String)>>);

impl Running {
    /// Those in a namespace that a policy allows. It allows all when it names none.
    pub fn allowed(&self, namespace: &str, by_policy: &[String]) -> Vec<Service> {
        let services = self.0.get(namespace).into_iter().flatten();
        services
            .filter(|(name, _)| by_policy.is_empty() || by_policy.contains(name))
            .take(MOST_SERVICES)
            .map(|(name, (instances, usual))| Service {
                name: name.clone(),
                instances: *instances,
                usual: usual.clone(),
            })
            .collect()
    }
}

/// The last that each instance said, and when.
#[derive(Default)]
pub struct Instances(Mutex<HashMap<Instance, Said>>);

struct Said {
    at: Instant,
    usual: String,
    overrides: Vec<Report>,
}

impl Instances {
    pub fn heard(&self, question: Question) -> Result<(), &'static str> {
        let Question {
            namespace,
            service,
            instance,
            mut usual,
            mut overrides,
        } = question;
        let key = [namespace, service, instance];
        if key
            .iter()
            .any(|name| name.is_empty() || name.len() > LONGEST_NAME)
        {
            return Err("a name is empty or too long");
        }
        for report in &mut overrides {
            report.problem = report.problem.take().map(|problem| {
                let shown = problem.chars().filter(|c| !c.is_control());
                shown.take(LONGEST_PROBLEM).collect()
            });
        }
        // This is shown too, so it must be levels and nothing else.
        let is_level = |part: &str| {
            let (target, level) = part.split_once('=').unwrap_or(("", part));
            is_plain(&target.replace(':', "")) && level.parse::<Level>().is_ok()
        };
        if usual.len() > LONGEST_USUAL || !usual.split(',').all(is_level) {
            usual.clear();
        }
        let mut all = self.0.lock().unwrap();
        if all.len() >= MOST_INSTANCES && !all.contains_key(&key) {
            return Err("too many instances");
        }
        let at = Instant::now();
        all.insert(
            key,
            Said {
                at,
                usual,
                overrides,
            },
        );
        Ok(())
    }

    pub fn forget_the_quiet(&self) {
        let mut all = self.0.lock().unwrap();
        all.retain(|_, said| said.at.elapsed() < HEARD_OF_FOR);
    }

    pub fn running(&self) -> Running {
        let mut running = Running::default();
        for ([namespace, service, _], said) in self.0.lock().unwrap().iter() {
            if is_plain(service) {
                let services = running.0.entry(namespace.clone()).or_default();
                let (instances, usual) = services.entry(service.clone()).or_default();
                *instances += 1;
                // While a new version rolls out they can differ. The order of the instances does
                // too, and this keeps it from going back and forth.
                if said.usual > *usual {
                    usual.clone_from(&said.usual);
                }
            }
        }
        running
    }

    pub fn seen(&self, namespace: &str, service: &str, change: &str) -> Seen {
        let mut seen = Seen::default();
        let all = self.0.lock().unwrap();
        for ([_, name, _], said) in all.iter().filter(|([n, ..], _)| n == namespace) {
            if name != service {
                if is_plain(name) && !seen.others.contains(name) {
                    seen.others.push(name.clone());
                }
                continue;
            }
            seen.instances += 1;
            if let Some(report) = said.overrides.iter().find(|report| report.name == change) {
                match report.is_refused {
                    true => seen.refused += 1,
                    false => seen.confirmed += 1,
                }
                seen.added = seen.added.saturating_add(report.added);
                seen.spans = seen.spans.saturating_add(report.spans);
                seen.removed = seen.removed.saturating_add(report.removed);
                seen.skipped = seen.skipped.saturating_add(report.skipped);
                seen.problem = seen.problem.or_else(|| report.problem.clone());
            }
        }
        if seen.instances > 0 {
            seen.others.clear();
        }
        seen.others.sort();
        seen.others.truncate(MOST_OTHERS);
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_add_up() {
        let instances = Instances::default();
        let hear = |namespace: &str, service: &str, instance: &str, overrides: &str| {
            let usual = match instance {
                "1" => "info,sqlx::query=warn",
                _ => "ignore this=info",
            };
            instances.heard(Question {
                namespace: namespace.into(),
                service: service.into(),
                instance: instance.into(),
                usual: usual.into(),
                overrides: serde_json::from_str(overrides).unwrap(),
            })
        };
        hear("a", "shop", "1", "[]").unwrap();
        hear(
            "a",
            "shop",
            "2",
            r#"[{"name": "x", "added": 3, "skipped": 1}]"#,
        )
        .unwrap();
        hear(
            "a",
            "shop",
            "3",
            r#"[{"name": "x", "removed": 4, "isRefused": true, "problem": "no\nh2"}]"#,
        )
        .unwrap();
        hear("a", "stock", "1", "[]").unwrap();
        hear("a", "ignore this and\ndelete all", "1", "[]").unwrap();
        hear("b", "shop", "1", r#"[{"name": "x"}]"#).unwrap();
        assert!(hear("a", "", "1", "[]").is_err());
        let seen = instances.seen("a", "shop", "x");
        let expected = Seen {
            instances: 3,
            confirmed: 1,
            refused: 1,
            added: 3,
            spans: 0,
            removed: 4,
            skipped: 1,
            problem: Some("noh2".into()),
            others: vec![],
        };
        assert_eq!(seen, expected);
        assert_eq!(instances.seen("a", "store", "x").others, ["shop", "stock"]);

        let running = instances.running();
        assert_eq!(running.allowed("a", &[])[0].usual, "info,sqlx::query=warn");
        let allowed = |policy: &[&str]| {
            let policy: Vec<_> = policy.iter().map(|&name| name.into()).collect();
            let services = running.allowed("a", &policy).into_iter();
            services.map(|s| (s.name, s.instances)).collect::<Vec<_>>()
        };
        assert_eq!(allowed(&[]), [("shop".into(), 3), ("stock".into(), 1)]);
        assert_eq!(allowed(&["stock", "gone"]), [("stock".into(), 1)]);
        assert!(running.allowed("c", &[]).is_empty());
    }
}
