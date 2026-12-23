//! What the control service asks for, and what of it matches.

use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use serde::{Deserialize, Serialize};
use tracing::Metadata;
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;

/// More conditions than this don't fit in a [`Met`].
const MOST_ATTRIBUTES: usize = 8;

/// Outputs past this many are counted together.
const MOST_OUTPUTS: usize = 8;

/// An override as the control service tells it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    pub name: String,
    level: String,
    /// The starts of the targets to raise. All when empty.
    #[serde(default)]
    targets: Vec<String>,
    /// The starts of targets to leave alone.
    #[serde(default)]
    except: Vec<String>,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
    /// Unix seconds.
    pub expires_at: u64,
}

/// What an override did here since it started.
#[derive(Debug, Serialize)]
pub struct Report {
    name: String,
    /// Events.
    added: u64,
    /// Events and spans over the limit.
    skipped: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

/// Which of an override's attributes were found, as bits.
pub type Met = u8;

pub struct Override {
    pub asked: Asked,
    pub level: LevelFilter,
    /// What to leave alone, by the override and by the service itself.
    never: Vec<String>,
    problem: Option<String>,
    outputs: [Counts; MOST_OUTPUTS],
}

/// What one output, such as the console, got from an override.
#[derive(Default)]
struct Counts {
    added: AtomicU64,
    skipped: AtomicU64,
}

/// Libraries that are only raised by name. Most carry the telemetry and the questions to the
/// control service, and each export makes them log more, which would be exported too. The last two
/// are what the runtime tells tokio-console, which alone is more than the limit.
const BY_NAME: [&str; 10] = [
    "h2",
    "hyper",
    "opentelemetry",
    "reqwest",
    "rustls",
    "tonic",
    "tower::",
    "ureq",
    "tokio::",
    "runtime::resource",
];

fn starts_with_any(target: &str, starts: &[String]) -> bool {
    starts.iter().any(|start| target.starts_with(start))
}

impl Override {
    pub fn new(asked: Asked, never: &[String], has_spans: bool) -> Self {
        let level = asked.level.parse();
        let refused = asked.targets.iter().find(|t| starts_with_any(t, never));
        let problem = if level.is_err() {
            Some(format!("this service knows no level {}", asked.level))
        } else if asked.attributes.len() > MOST_ATTRIBUTES {
            Some(format!("more than {MOST_ATTRIBUTES} attributes"))
        } else if let Some(target) = refused {
            Some(format!("this service never raises {target}"))
        } else if !has_spans && !asked.attributes.is_empty() {
            Some("this service doesn't look for attributes on spans".into())
        } else {
            None
        };
        let is_usable = asked.attributes.len() <= MOST_ATTRIBUTES;
        Self {
            level: level.ok().filter(|_| is_usable).unwrap_or(LevelFilter::OFF),
            never: [never, &asked.except].concat(),
            problem,
            outputs: Default::default(),
            asked,
        }
    }

    pub fn count(&self, output: usize, is_added: bool) {
        let counts = &self.outputs[output.min(MOST_OUTPUTS - 1)];
        let count = if is_added {
            &counts.added
        } else {
            &counts.skipped
        };
        count.fetch_add(1, Relaxed);
    }

    pub fn report(&self) -> Report {
        // The same event usually goes to each output, so they don't add up.
        let most = |count: fn(&Counts) -> &AtomicU64| {
            let counts = self.outputs.iter().map(|c| count(c).load(Relaxed));
            counts.max().unwrap_or(0)
        };
        Report {
            name: self.asked.name.clone(),
            added: most(|counts| &counts.added),
            skipped: most(|counts| &counts.skipped),
            problem: self.problem.clone(),
        }
    }

    pub fn covers(&self, metadata: &Metadata<'_>) -> bool {
        let targets = &self.asked.targets;
        *metadata.level() <= self.level
            && match targets.is_empty() {
                true => !BY_NAME.iter().any(|c| metadata.target().starts_with(c)),
                false => starts_with_any(metadata.target(), targets),
            }
            && !starts_with_any(metadata.target(), &self.never)
    }

    pub fn has_attributes(&self) -> bool {
        !self.asked.attributes.is_empty()
    }

    pub fn is_met(&self, met: Met) -> bool {
        met.count_ones() as usize == self.asked.attributes.len()
    }

    /// The attributes that something of this kind may have.
    pub fn possible(&self, metadata: &Metadata<'_>) -> Met {
        self.met(|name, _| metadata.fields().field(name).is_some())
    }

    /// The attributes for which `is_met` holds, by their name and value.
    fn met(&self, is_met: impl Fn(&str, &str) -> bool) -> Met {
        let attributes = self.asked.attributes.iter().take(MOST_ATTRIBUTES);
        attributes
            .enumerate()
            .filter(|(_, (name, value))| is_met(name, value))
            .fold(0, |met, (bit, _)| met | 1 << bit)
    }
}

/// Looks for the attributes of an override in the fields of an event or span.
pub struct Search<'a> {
    pub change: &'a Override,
    pub met: Met,
}

impl Search<'_> {
    fn found(&mut self, field: &Field, is_value: impl Fn(&str) -> bool) {
        let met = |name: &str, value: &str| field.name() == name && is_value(value);
        self.met |= self.change.met(met);
    }

    fn text(&mut self, field: &Field, found: impl Display) {
        self.found(field, |value| found.to_string() == value);
    }
}

impl Visit for Search<'_> {
    fn record_str(&mut self, field: &Field, found: &str) {
        self.found(field, |value| found == value);
    }

    fn record_debug(&mut self, field: &Field, found: &dyn Debug) {
        // The debug form of text is in quotes.
        self.found(field, |value| {
            let found = format!("{found:?}");
            found == value || found == format!("{value:?}")
        });
    }

    fn record_i64(&mut self, field: &Field, found: i64) {
        self.text(field, found);
    }

    fn record_u64(&mut self, field: &Field, found: u64) {
        self.text(field, found);
    }

    fn record_bool(&mut self, field: &Field, found: bool) {
        self.text(field, found);
    }
}
