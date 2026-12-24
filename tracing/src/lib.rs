//! Changes the levels of a running service's logs and traces for a while, without a restart.
//!
//! A service keeps its usual level. The [`Dial`] asks Hītari's control service every few
//! seconds whether a `TelemetryOverride` wants more or less from it, and goes back by itself when the
//! override ends. That works without the control service too, since each override comes with its end.
//!
//! ```no_run
//! # use hitari_tracing::Dial;
//! use tracing_subscriber::{filter::Targets, prelude::*};
//!
//! let usual: Targets = "info,sqlx=warn".parse().unwrap();
//! let dial = Dial::new("shop", usual);
//! tracing_subscriber::registry()
//!     .with(dial.spans())
//!     .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
//!     // .with(OpenTelemetryTracingBridge::new(...).with_filter(dial.logs()))
//!     // .with(tracing_opentelemetry::layer().with_tracer(...).with_filter(dial.traces()))
//!     .init();
//! dial.follow("http://hitari-control.hitari-system");
//! ```
//!
//! # Logs and traces
//!
//! An override has levels for logs, for traces, or for both. Which of the two a layer writes is up to
//! the filter that it has:
//!
//! - [`Dial::logs`] follows the levels for logs. They decide about events, and never about what is
//!   traced. The usual spans always stay, as they say where an event belongs. So do the more detailed
//!   ones that the level for logs lets through.
//! - [`Dial::traces`] follows the levels for traces. They decide about spans, and the events on them,
//!   and never about what is logged. When one of the usual spans is held back, the spans in it
//!   belong to the one around it. If none is around it, they start a trace of their own.
//!
//! What an override adds costs nothing while there is none: `tracing` skips those callsites as
//! it does for any disabled level. While there is one, each filter lets through at most
//! [`EXTRA_PER_SECOND`] events and spans more than usual. It puts at most 64 more events on a span,
//! as OpenTelemetry keeps only 128 of them.
//!
//! The libraries that carry the telemetry itself, such as `h2`, and Tokio only change when an
//! override names them. They would use up the limit.
//!
//! # Overrides with a condition
//!
//! An override can be only for some attributes, such as `customer.id == "42"`. These are
//! fields of an event, or of a span around it that started after the override. [`Dial::spans`]
//! keeps track of those spans. An added span is only judged by the spans around it, because
//! `tracing` asks about a span before it has values.

mod filter;
mod follow;
mod search;
mod spans;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use hitari_core::{Signal, State};
use tracing::Subscriber;
use tracing::level_filters::LevelFilter;
use tracing_log::{AsLog, log};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::registry::LookupSpan;

pub use filter::DialFilter;
pub use hitari_core::EXTRA_PER_SECOND;

/// The first tells of each change, which must show also when it lowers the level. Most others carry
/// the telemetry and the questions to the control service. The last two are what the
/// runtime tells tokio-console, which alone is more than the limit. See [`State::by_name`].
const BY_NAME: [&str; 11] = [
    "hitari_tracing",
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

struct Shared {
    state: State,
    usual: Targets,
    usual_log_level: OnceLock<log::LevelFilter>,
    /// Whether the control service has answered.
    answered: Mutex<bool>,
    answer: Condvar,
}

impl Shared {
    /// Does what a change of the overrides needs.
    fn changed(&self) {
        // `tracing` remembers for each callsite whether anything wants it.
        tracing::callsite::rebuild_interest_cache();
        // The `log` crate has a highest level of its own, which `tracing-subscriber` sets only
        // when it starts.
        let usual = *self.usual_log_level.get_or_init(log::max_level);
        log::set_max_level(usual.max(LevelFilter::current().as_log()));
    }
}

/// The levels of a service's telemetry. See the [crate's documentation](crate).
pub struct Dial(Arc<Shared>);

impl Dial {
    /// `service` is what an override calls it, best the same as its `service.name`. `usual` is what
    /// is let through at all times.
    ///
    /// The service's Kubernetes namespace comes from `POD_NAMESPACE`, or else from the service
    /// account that Kubernetes mounts. Without either it is `default`.
    pub fn new(service: impl Into<String>, usual: Targets) -> Self {
        Self(Arc::new(Shared {
            state: State::new(service, &BY_NAME),
            usual,
            usual_log_level: OnceLock::new(),
            answered: Mutex::new(false),
            answer: Condvar::new(),
        }))
    }

    /// # Panics
    ///
    /// The methods that start with `with_` panic if a filter or layer was made already.
    fn with(mut self, change: impl FnOnce(&mut State)) -> Self {
        let shared = Arc::get_mut(&mut self.0).expect("the dial is not in use yet");
        change(&mut shared.state);
        self
    }

    /// The Kubernetes namespace whose overrides are about this service.
    pub fn with_namespace(self, namespace: impl Into<String>) -> Self {
        self.with(|state| state.namespace = namespace.into())
    }

    /// Modules that no override changes, such as one that logs credentials at trace level. Each
    /// is the start of a target, as in `RUST_LOG`. There are none unless this says so.
    pub fn with_never<T: Into<String>>(self, targets: impl IntoIterator<Item = T>) -> Self {
        self.with(|state| state.never.extend(targets.into_iter().map(Into::into)))
    }

    /// How many events and spans each filter lets through each second beyond the usual. It is
    /// [`EXTRA_PER_SECOND`] unless this says otherwise.
    pub fn with_extra_per_second(self, limit: u32) -> Self {
        self.with(|state| state.extra_per_second = limit)
    }

    /// The filter for a layer that writes or exports logs. Each layer needs its own.
    /// [`DialFilter::without_extra`] keeps what overrides add out of an exporter's queue.
    pub fn logs(&self) -> DialFilter {
        self.logs_with(self.0.usual.clone())
    }

    /// The same with another usual level, for a layer that usually writes more or less than the
    /// others.
    pub fn logs_with(&self, usual: Targets) -> DialFilter {
        DialFilter::new(self.0.clone(), Signal::Logs, usual)
    }

    /// The filter for a layer that exports traces. Each layer needs its own.
    pub fn traces(&self) -> DialFilter {
        self.traces_with(self.0.usual.clone())
    }

    /// The same with another usual level.
    pub fn traces_with(&self, usual: Targets) -> DialFilter {
        DialFilter::new(self.0.clone(), Signal::Traces, usual)
    }

    /// What is let through at all times.
    pub fn usual(&self) -> &Targets {
        &self.0.usual
    }

    /// Keeps track of the spans that have attributes which an override asks for. It writes
    /// nothing. Without it, such an override only finds events that have the attributes themselves.
    pub fn spans<S>(&self) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        self.0.state.has_spans.store(true, Relaxed);
        spans::layer(self.0.clone())
    }

    /// Asks the control service at `url` for levels, from a thread of its own, for as long
    /// as a filter or layer exists. Only `http` is supported.
    pub fn follow(&self, url: &str) {
        let url = url.to_owned();
        let shared = Arc::downgrade(&self.0);
        let thread = std::thread::Builder::new().name("hitari-dial".into());
        if let Err(error) = thread.spawn(move || follow::follow(&shared, &url)) {
            tracing::warn!(%error, "Overrides can't change the level of this service");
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
