//! Raises the level of a running service's logs and spans while a Hītari boost asks for it.
//!
//! A service keeps its usual level. The [`Dial`] asks the engines every few seconds whether
//! a boost wants more from it, and goes back by itself when the boost ends. That works
//! without the engines too, since each boost comes with its end.
//!
//! ```no_run
//! # use hitari_tracing::Dial;
//! # use opentelemetry_sdk::logs::SdkLoggerProvider;
//! use tracing_subscriber::{filter::Targets, prelude::*};
//!
//! let usual: Targets = "info,sqlx=warn".parse().unwrap();
//! let dial = Dial::new("shop", usual.clone());
//! let logs = SdkLoggerProvider::builder()
//!     .with_log_processor(dial.marker()) // Before the exporter.
//!     // .with_batch_exporter(...)
//!     .build();
//! let export = opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new(&logs);
//! tracing_subscriber::registry()
//!     .with(export.with_filter(dial.filter()))
//!     // .with(tracing_opentelemetry::layer().with_tracer(...).with_filter(dial.filter()))
//!     .init();
//! dial.follow("http://main-engines.telemetry.svc:8080");
//! ```
//!
//! What a boost adds costs nothing while there is none: `tracing` skips those callsites as
//! it does for any disabled level. While there is one, each filter lets through at most
//! [`EXTRA_PER_SECOND`] events and spans more than usual.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use opentelemetry::InstrumentationScope;
use opentelemetry::logs::LogRecord;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogProcessor, SdkLogRecord};
use serde::Deserialize;
use tracing::level_filters::LevelFilter;
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context, Filter};

/// The attribute on log records that are only there because of a boost. Engines keep these
/// only where a boost matches, or with a trace that is kept.
pub const EXTRA: &str = "hitari.extra";

/// How many events and spans a filter lets through each second beyond the usual, unless
/// [`Dial::with_extra_per_second`] says otherwise.
pub const EXTRA_PER_SECOND: u64 = 1000;

const ASK_EVERY: Duration = Duration::from_secs(5);

/// What sends the telemetry, and what it is made of. At debug level these log about each
/// export, which would cause the next one. They are only raised when a boost names them.
const TRANSPORT: [&str; 7] = ["h2", "hyper", "reqwest", "rustls", "tonic", "tower", "ureq"];
/// This one is never raised.
const EXPORTER: &str = "opentelemetry";

/// What an engine says that a boost asks for.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raise {
    level: String,
    #[serde(default)]
    targets: Vec<String>,
    /// Unix seconds.
    expires_at: u64,
}

impl Raise {
    fn targets(&self) -> Option<Targets> {
        let level: LevelFilter = self.level.parse().ok()?;
        let targets = if self.targets.is_empty() {
            Targets::new()
                .with_default(level)
                .with_targets(TRANSPORT.map(|target| (target, LevelFilter::OFF)))
        } else {
            Targets::new().with_targets(self.targets.iter().map(|target| (target, level)))
        };
        Some(targets.with_target(EXPORTER, LevelFilter::OFF))
    }
}

struct Shared {
    service: String,
    usual: Targets,
    extra_per_second: u64,
    /// One for each boost. Something is raised if any of them would let it through.
    raised: ArcSwap<Vec<Targets>>,
    started: Instant,
    skipped: AtomicU64,
}

impl Shared {
    fn is_raised(&self, metadata: &Metadata<'_>) -> bool {
        let raised = self.raised.load();
        raised
            .iter()
            .any(|targets| targets.would_enable(metadata.target(), metadata.level()))
    }

    fn is_usual(&self, metadata: &Metadata<'_>) -> bool {
        self.usual.would_enable(metadata.target(), metadata.level())
    }

    fn raise(&self, raises: &[Raise]) {
        let raised: Vec<_> = raises.iter().filter_map(Raise::targets).collect();
        self.raised.store(Arc::new(raised));
        // `tracing` remembers for each callsite whether anything wants it.
        tracing::callsite::rebuild_interest_cache();
    }
}

/// The level of a service's telemetry. See the [crate's documentation](crate).
pub struct Dial(Arc<Shared>);

impl Dial {
    /// `service` is the `service.name` that the engines see. `usual` is what is let through
    /// at all times.
    pub fn new(service: impl Into<String>, usual: Targets) -> Self {
        Self(Arc::new(Shared {
            service: service.into(),
            usual,
            extra_per_second: EXTRA_PER_SECOND,
            raised: ArcSwap::default(),
            started: Instant::now(),
            skipped: AtomicU64::new(0),
        }))
    }

    /// Must be called before any of the other methods.
    ///
    /// # Panics
    ///
    /// If a filter or marker was made already.
    pub fn with_extra_per_second(mut self, limit: u64) -> Self {
        let shared = Arc::get_mut(&mut self.0).expect("the dial is not in use yet");
        shared.extra_per_second = limit;
        self
    }

    /// The filter for a layer that exports. A layer that writes to the console usually keeps
    /// a filter of its own, so that boosts don't show there.
    pub fn filter(&self) -> DialFilter {
        DialFilter {
            shared: self.0.clone(),
            window: AtomicU64::new(0),
        }
    }

    /// Marks the log records that are only there because of a boost, with [`EXTRA`]. Without
    /// it, engines keep them like any others.
    pub fn marker(&self) -> Marker {
        Marker(self.0.clone())
    }

    /// Asks the engines at `url` what to raise, from a thread of its own, for as long as a
    /// filter or marker exists. Only `http` is supported.
    pub fn follow(&self, url: &str) {
        let url = format!("{}/levels", url.trim_end_matches('/'));
        let shared = Arc::downgrade(&self.0);
        let thread = std::thread::Builder::new().name("hitari-dial".into());
        if let Err(error) = thread.spawn(move || follow(&shared, &url)) {
            tracing::warn!(%error, "Boosts can't raise the level of this service");
        }
    }
}

fn follow(shared: &Weak<Shared>, url: &str) {
    // So that a boost can show how many instances of the service it reached. Each hasher of
    // the standard library starts from random keys.
    let instance = format!("{:016x}", RandomState::new().build_hasher().finish());
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        // Engines are close by, and not behind a proxy that is meant for the internet.
        .proxy(None)
        .build()
        .new_agent();
    let mut asked: Vec<Raise> = Vec::new();
    let mut in_force: Vec<Raise> = Vec::new();
    let mut reached = true;
    while let Some(shared) = shared.upgrade() {
        let ask = agent.get(url).query("service", &shared.service);
        let reply = ask.query("instance", &instance).call();
        match reply.and_then(|mut reply| reply.body_mut().read_json()) {
            Ok(raises) => {
                asked = raises;
                reached = true;
            }
            // What was asked for before stays, until its end.
            Err(error) => {
                if std::mem::take(&mut reached) {
                    tracing::warn!(%error, "Can't ask the engines about boosts, trying again");
                }
            }
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        asked.retain(|raise| raise.expires_at > now.as_secs());
        if asked != in_force {
            in_force.clone_from(&asked);
            shared.raise(&in_force);
            tracing::info!(raised = ?in_force, "Changed the level of this service's telemetry");
        }
        let skipped = shared.skipped.swap(0, Relaxed);
        if skipped > 0 {
            tracing::warn!(skipped, "A boost asked for more than the limit per second");
        }
        drop(shared);
        let next_end = in_force
            .iter()
            .map(|raise| Duration::from_secs(raise.expires_at).saturating_sub(now))
            .min();
        std::thread::sleep(next_end.unwrap_or(ASK_EVERY).min(ASK_EVERY));
    }
}

/// See [`Dial::filter`].
pub struct DialFilter {
    shared: Arc<Shared>,
    /// The second it is about, in the upper half, and how much was let through in it.
    window: AtomicU64,
}

impl DialFilter {
    fn has_room(&self) -> bool {
        let second = self.shared.started.elapsed().as_secs() << 32;
        let limit = self.shared.extra_per_second;
        let taken = self.window.fetch_update(Relaxed, Relaxed, |window| {
            let used = match window >> 32 == second >> 32 {
                true => window & u64::from(u32::MAX),
                false => 0,
            };
            (used < limit).then_some(second | (used + 1))
        });
        if taken.is_err() {
            self.shared.skipped.fetch_add(1, Relaxed);
        }
        taken.is_ok()
    }
}

impl<S> Filter<S> for DialFilter {
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        if self.shared.is_usual(metadata) {
            Interest::always()
        } else if self.shared.is_raised(metadata) {
            Interest::sometimes()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
        // Events are counted in `event_enabled`, as this is also called to only ask.
        self.shared.is_usual(metadata)
            || self.shared.is_raised(metadata) && (!metadata.is_span() || self.has_room())
    }

    fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
        self.shared.is_usual(event.metadata()) || self.has_room()
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        let raised = self.shared.raised.load();
        let all = raised.iter().chain([&self.shared.usual]);
        all.flat_map(|targets| {
            let named = targets.iter().map(|(_, level)| level);
            named.chain(targets.default_level())
        })
        .max()
    }
}

/// See [`Dial::marker`].
pub struct Marker(Arc<Shared>);

impl std::fmt::Debug for Marker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Marker")
    }
}

impl LogProcessor for Marker {
    fn emit(&self, record: &mut SdkLogRecord, scope: &InstrumentationScope) {
        let Some(severity) = record.severity_number() else {
            return;
        };
        let level = match severity as i32 {
            ..=4 => Level::TRACE,
            5..=8 => Level::DEBUG,
            9..=12 => Level::INFO,
            13..=16 => Level::WARN,
            _ => Level::ERROR,
        };
        let target = record.target().map_or(scope.name(), |target| target);
        if !self.0.usual.would_enable(target, &level) {
            record.add_attribute(EXTRA, true);
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _: Duration) -> OTelSdkResult {
        Ok(())
    }
}
