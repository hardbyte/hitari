//! Raises the level of a running service's logs and spans for a while, without a restart.
//!
//! A service keeps its usual level. The [`Dial`] asks Hītari's control service every few
//! seconds whether a `TelemetryOverride` wants more from it, and goes back by itself when the override
//! ends. That works without the control service too, since each override comes with its end.
//!
//! ```no_run
//! # use hitari_tracing::Dial;
//! use tracing_subscriber::{filter::Targets, prelude::*};
//!
//! let usual: Targets = "info,sqlx=warn".parse().unwrap();
//! let dial = Dial::new("shop", usual);
//! tracing_subscriber::registry()
//!     .with(dial.spans())
//!     .with(tracing_subscriber::fmt::layer().with_filter(dial.filter()))
//!     // .with(tracing_opentelemetry::layer().with_tracer(...).with_filter(dial.filter()))
//!     // .with(OpenTelemetryTracingBridge::new(...).with_filter(dial.filter()))
//!     .init();
//! dial.follow("http://hitari-control.hitari-system");
//! ```
//!
//! What an override adds costs nothing while there is none: `tracing` skips those callsites as
//! it does for any disabled level. While there is one, each filter lets through at most
//! [`EXTRA_PER_SECOND`] events and spans more than usual.
//!
//! An override that names no modules raises all of them, except the libraries that carry the
//! telemetry itself, such as `h2`, and Tokio. Those would use up the limit. Naming one raises it.
//!
//! # Overrides for some attributes
//!
//! An override can ask only for what has some attributes, such as `customer.id=42`. These are
//! fields of an event, or of a span around it that started after the override. [`Dial::spans`]
//! keeps track of those spans. A raised span is only judged by the spans around it, because
//! `tracing` asks about a span before it has values.

mod filter;
mod follow;
mod overrides;
mod spans;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use tracing::Subscriber;
use tracing::level_filters::LevelFilter;
use tracing_log::{AsLog, log};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::registry::LookupSpan;

pub use filter::DialFilter;
use overrides::Override;

/// How many events and spans a filter lets through each second beyond the usual, unless
/// [`Dial::with_extra_per_second`] says otherwise.
pub const EXTRA_PER_SECOND: u32 = 1000;

struct Shared {
    service: String,
    namespace: String,
    usual: Targets,
    never: Vec<String>,
    extra_per_second: u32,
    overrides: ArcSwap<Vec<Arc<Override>>>,
    usual_log_level: OnceLock<log::LevelFilter>,
    started: Instant,
    /// How many filters there are.
    outputs: AtomicUsize,
    /// Whether [`Dial::spans`] is in use.
    has_spans: AtomicBool,
    /// Whether the control service has answered.
    answered: Mutex<bool>,
    answer: Condvar,
}

impl Shared {
    fn set(&self, overrides: Vec<Arc<Override>>) {
        self.overrides.store(Arc::new(overrides));
        // `tracing` remembers for each callsite whether anything wants it.
        tracing::callsite::rebuild_interest_cache();
        // The `log` crate has a highest level of its own, which `tracing-subscriber` sets only
        // when it starts.
        let usual = *self.usual_log_level.get_or_init(log::max_level);
        log::set_max_level(usual.max(LevelFilter::current().as_log()));
    }
}

/// The level of a service's telemetry. See the [crate's documentation](crate).
pub struct Dial(Arc<Shared>);

impl Dial {
    /// `service` is what an override calls it, best the same as its `service.name`. `usual` is what
    /// is let through at all times.
    ///
    /// The service's Kubernetes namespace comes from `POD_NAMESPACE`, or else from the service
    /// account that Kubernetes mounts.
    pub fn new(service: impl Into<String>, usual: Targets) -> Self {
        Self(Arc::new(Shared {
            service: service.into(),
            namespace: follow::namespace(),
            usual,
            never: Vec::new(),
            extra_per_second: EXTRA_PER_SECOND,
            overrides: ArcSwap::default(),
            usual_log_level: OnceLock::new(),
            started: Instant::now(),
            outputs: AtomicUsize::new(0),
            has_spans: AtomicBool::new(false),
            answered: Mutex::new(false),
            answer: Condvar::new(),
        }))
    }

    /// # Panics
    ///
    /// The methods that start with `with_` panic if a filter or layer was made already.
    fn with(mut self, change: impl FnOnce(&mut Shared)) -> Self {
        change(Arc::get_mut(&mut self.0).expect("the dial is not in use yet"));
        self
    }

    /// The Kubernetes namespace whose overrides are about this service.
    pub fn with_namespace(self, namespace: impl Into<String>) -> Self {
        self.with(|shared| shared.namespace = namespace.into())
    }

    /// Modules that no override can raise, such as one that logs credentials at trace level. Each
    /// is the start of a target, as in `RUST_LOG`. There are none unless this says so.
    pub fn with_never<T: Into<String>>(self, targets: impl IntoIterator<Item = T>) -> Self {
        self.with(|shared| shared.never.extend(targets.into_iter().map(Into::into)))
    }

    /// How many events and spans each filter lets through each second beyond the usual.
    pub fn with_extra_per_second(self, limit: u32) -> Self {
        self.with(|shared| shared.extra_per_second = limit)
    }

    /// The filter for a layer that writes or exports. Each layer needs its own.
    pub fn filter(&self) -> DialFilter {
        self.filter_with(self.0.usual.clone())
    }

    /// A filter with another usual level, for a layer that usually writes more or less than the
    /// others.
    pub fn filter_with(&self, usual: Targets) -> DialFilter {
        DialFilter::new(self.0.clone(), usual)
    }

    /// Keeps track of the spans that have attributes which an override asks for. It writes
    /// nothing. Without it, such an override only finds events that have the attributes themselves.
    pub fn spans<S>(&self) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        self.0.has_spans.store(true, Relaxed);
        spans::layer(self.0.clone())
    }

    /// Asks the control service at `url` what to raise, from a thread of its own, for as long
    /// as a filter or layer exists. Only `http` is supported.
    pub fn follow(&self, url: &str) {
        let url = format!("{}/overrides", url.trim_end_matches('/'));
        let shared = Arc::downgrade(&self.0);
        let thread = std::thread::Builder::new().name("hitari-dial".into());
        if let Err(error) = thread.spawn(move || follow::follow(&shared, &url)) {
            tracing::warn!(%error, "Overrides can't raise the level of this service");
        }
    }

    /// Blocks until the control service has answered [`Dial::follow`] once, or for `at_most`
    /// this long. A service that calls this before it starts its work shows the detail of its
    /// start too, which helps with one that keeps crashing. Returns whether there was an answer.
    pub fn wait(&self, at_most: Duration) -> bool {
        let answered = self.0.answered.lock().unwrap();
        let waited = self
            .0
            .answer
            .wait_timeout_while(answered, at_most, |answered| !*answered);
        *waited.unwrap().0
    }
}
