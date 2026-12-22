//! Receives every span, waits for each trace to finish, and applies the policies in
//! force at that moment. Dropped traces stay in memory for a while, so that a new
//! policy can be previewed on real traffic and can bring back traces already dropped.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::policy::{PolicySet, now, spans, trace_state};
use crate::setting;

type TraceId = [u8; 16];

/// The spans of one trace, grouped by resource and scope.
pub type Trace = Vec<ResourceSpans>;

/// Too many spans wait for a decision. The sender should try again later.
#[derive(Debug)]
pub struct Full;

pub struct Config {
    pub wait: Duration,
    /// Bytes of undecided spans, over all shards. Beyond it, exports are refused as
    /// retryable, so the sender keeps them.
    pub pending_bytes: usize,
    /// Bytes of dropped traces kept for preview and lookback, over all shards.
    pub history_bytes: usize,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            wait: Duration::from_millis(setting("DECISION_WAIT_MS", 5_000)?),
            pending_bytes: setting("PENDING_MIB", 512)? << 20,
            history_bytes: setting("HISTORY_MIB", 256)? << 20,
        })
    }
}

const SHARDS: usize = 16;
/// A decision outlives its trace, so that late spans follow it.
const DECISIONS_PER_SHARD: usize = 50_000;

#[derive(Default)]
struct Shard {
    pending: HashMap<TraceId, Pending>,
    order: VecDeque<(Instant, TraceId)>,
    pending_bytes: usize,
    decided: HashMap<TraceId, f64>,
    decided_order: VecDeque<TraceId>,
    history: VecDeque<Arc<Dropped>>,
    history_bytes: usize,
}

#[derive(Default)]
struct Pending {
    groups: Vec<ResourceSpans>,
    bytes: usize,
}

/// A dropped trace, encoded because decoded spans take several times the memory.
struct Dropped {
    id: TraceId,
    at: u64,
    encoded: Vec<u8>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Counters {
    pub spans_received: AtomicU64,
    pub traces_kept: AtomicU64,
    pub traces_dropped: AtomicU64,
    pub traces_recovered: AtomicU64,
    pub exports_refused: AtomicU64,
    pub forward_failures: AtomicU64,
}

/// A numbered policy set. The policy service numbers them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Version {
    pub version: u64,
    pub set: PolicySet,
}

pub struct Engine {
    config: Config,
    shards: Vec<Mutex<Shard>>,
    pub current: ArcSwap<Version>,
    pub counters: Counters,
    /// Traces decided by each policy since the current version was applied.
    pub hits: Mutex<HashMap<String, u64>>,
    out: mpsc::Sender<Trace>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Preview {
    /// The dropped traces examined, and the seconds they reach back.
    pub examined: usize,
    pub reaches_back_seconds: u64,
    pub would_keep: usize,
    pub would_keep_spans: usize,
    pub by_policy: HashMap<String, usize>,
}

impl Engine {
    /// Returns the engine and the traces it keeps, for the caller to forward. It must run
    /// inside a tokio runtime.
    pub fn start(config: Config, current: Version) -> (Arc<Self>, mpsc::Receiver<Trace>) {
        let (out, kept) = mpsc::channel(10_000);
        let engine = Arc::new(Self {
            config,
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            current: ArcSwap::from_pointee(current),
            counters: Counters::default(),
            hits: Mutex::default(),
            out,
        });
        tokio::spawn({
            let engine = engine.clone();
            async move {
                let mut ticks = tokio::time::interval(Duration::from_millis(200));
                loop {
                    ticks.tick().await;
                    engine.decide_due(Instant::now()).await;
                }
            }
        });
        (engine, kept)
    }

    /// Takes in spans, or refuses them all when too many wait for a decision.
    pub async fn accept(&self, request: ExportTraceServiceRequest) -> Result<(), Full> {
        if self.is_full() {
            self.counters.exports_refused.fetch_add(1, Relaxed);
            return Err(Full);
        }
        for late in self.receive(request) {
            let _ = self.out.send(late).await;
        }
        Ok(())
    }

    fn shard(&self, id: &TraceId) -> &Mutex<Shard> {
        &self.shards[usize::from(id[15]) % SHARDS]
    }

    fn receive(&self, request: ExportTraceServiceRequest) -> Vec<Vec<ResourceSpans>> {
        let mut late = Vec::new();
        for (id, group, count) in split_by_trace(request) {
            self.counters.spans_received.fetch_add(count, Relaxed);
            let bytes = group.encoded_len();
            let mut shard = self.shard(&id).lock().unwrap();
            if let Some(percentage) = shard.decided.get(&id).copied() {
                if percentage > 0.0 {
                    late.push(stamped(vec![group], percentage));
                }
                continue;
            }
            shard.pending_bytes += bytes;
            if !shard.pending.contains_key(&id) {
                shard.order.push_back((Instant::now(), id));
            }
            let pending = shard.pending.entry(id).or_default();
            pending.bytes += bytes;
            pending.groups.push(group);
        }
        late
    }

    fn is_full(&self) -> bool {
        self.shards
            .iter()
            .any(|shard| shard.lock().unwrap().pending_bytes > self.config.pending_bytes / SHARDS)
    }

    /// Decides the traces whose wait is over, one shard at a time.
    async fn decide_due(&self, at: Instant) {
        let policies = &self.current.load_full().set;
        let time = now();
        for shard in &self.shards {
            let due = shard.lock().unwrap().take_due(at, self.config.wait);
            let mut hits: HashMap<&str, u64> = HashMap::new();
            for (id, pending) in due {
                // Spans that arrived while the rest of their trace was being decided.
                let earlier = shard.lock().unwrap().decided.get(&id).copied();
                if let Some(percentage) = earlier {
                    if percentage > 0.0 {
                        let _ = self.out.send(stamped(pending.groups, percentage)).await;
                    }
                    continue;
                }
                let decision = policies.decide(&id, &pending.groups, time);
                *hits
                    .entry(decision.policy.unwrap_or("baseline"))
                    .or_default() += 1;
                if decision.keep {
                    shard.lock().unwrap().remember(id, decision.percentage);
                    self.counters.traces_kept.fetch_add(1, Relaxed);
                    let _ = self
                        .out
                        .send(stamped(pending.groups, decision.percentage))
                        .await;
                } else {
                    self.counters.traces_dropped.fetch_add(1, Relaxed);
                    let encoded = ExportTraceServiceRequest {
                        resource_spans: pending.groups,
                    }
                    .encode_to_vec();
                    let mut shard = shard.lock().unwrap();
                    shard.remember(id, 0.0);
                    shard.hold(
                        Arc::new(Dropped {
                            id,
                            at: time,
                            encoded,
                        }),
                        self.config.history_bytes / SHARDS,
                    );
                }
            }
            let mut totals = self.hits.lock().unwrap();
            for (policy, count) in hits {
                *totals.entry(policy.to_owned()).or_default() += count;
            }
        }
    }

    /// Puts a version in force for every trace that is not decided yet.
    pub fn apply(&self, version: Version) {
        self.current.store(Arc::new(version));
        self.hits.lock().unwrap().clear();
    }

    /// The traces that one shard dropped recently. They are examined after its lock is
    /// released, so that a preview does not hold up incoming spans.
    fn history(shard: &Mutex<Shard>) -> Vec<Arc<Dropped>> {
        shard.lock().unwrap().history.iter().cloned().collect()
    }

    /// What `set` would keep of the traces dropped recently.
    pub fn preview(&self, set: &PolicySet) -> Preview {
        let time = now();
        let mut preview = Preview::default();
        for shard in &self.shards {
            let history = Self::history(shard);
            if let Some(oldest) = history.first() {
                let reach = time.saturating_sub(oldest.at);
                preview.reaches_back_seconds = preview.reaches_back_seconds.max(reach);
            }
            for dropped in history {
                preview.examined += 1;
                let groups = dropped.decode();
                let decision = set.decide(&dropped.id, &groups, time);
                if decision.keep {
                    preview.would_keep += 1;
                    preview.would_keep_spans += groups.iter().flat_map(spans).count();
                    let policy = decision.policy.unwrap_or("baseline").to_owned();
                    *preview.by_policy.entry(policy).or_default() += 1;
                }
            }
        }
        preview
    }

    /// Forwards the dropped traces that the current policies would keep.
    pub async fn look_back(self: Arc<Self>) -> usize {
        let mut recovered = 0;
        for index in 0..SHARDS {
            let engine = self.clone();
            let found = tokio::task::spawn_blocking(move || engine.recover(index))
                .await
                .unwrap_or_default();
            recovered += found.len();
            for trace in found {
                let _ = self.out.send(trace).await;
            }
        }
        self.counters
            .traces_recovered
            .fetch_add(recovered as u64, Relaxed);
        recovered
    }

    /// Takes the traces that the current policies would keep out of a shard's history.
    fn recover(&self, shard: usize) -> Vec<Vec<ResourceSpans>> {
        let policies = &self.current.load_full().set;
        let time = now();
        let shard = &self.shards[shard];
        let mut found = HashMap::new();
        for dropped in Self::history(shard) {
            let groups = dropped.decode();
            let decision = policies.decide(&dropped.id, &groups, time);
            if decision.keep {
                found.insert(dropped.id, (groups, decision.percentage));
            }
        }
        // A trace that has left the history in the meantime may have been recovered by
        // another look back, so only those still in it are taken.
        let mut taken = Vec::new();
        let mut shard = shard.lock().unwrap();
        let shard = &mut *shard;
        shard.history.retain(|dropped| {
            let Some((groups, percentage)) = found.remove(&dropped.id) else {
                return true;
            };
            shard.history_bytes -= dropped.encoded.len();
            if let Some(decided) = shard.decided.get_mut(&dropped.id) {
                *decided = percentage;
            }
            taken.push(stamped(groups, percentage));
            false
        });
        taken
    }
}

impl Shard {
    fn take_due(&mut self, at: Instant, wait: Duration) -> Vec<(TraceId, Pending)> {
        let mut due = Vec::new();
        while let Some((first_seen, id)) = self.order.front().copied()
            && at.duration_since(first_seen) >= wait
        {
            self.order.pop_front();
            if let Some(pending) = self.pending.remove(&id) {
                self.pending_bytes -= pending.bytes;
                due.push((id, pending));
            }
        }
        due
    }

    fn remember(&mut self, id: TraceId, percentage: f64) {
        self.decided.insert(id, percentage);
        self.decided_order.push_back(id);
        if self.decided_order.len() > DECISIONS_PER_SHARD
            && let Some(oldest) = self.decided_order.pop_front()
        {
            self.decided.remove(&oldest);
        }
    }

    fn hold(&mut self, dropped: Arc<Dropped>, limit: usize) {
        self.history_bytes += dropped.encoded.len();
        self.history.push_back(dropped);
        while self.history_bytes > limit
            && let Some(oldest) = self.history.pop_front()
        {
            self.history_bytes -= oldest.encoded.len();
        }
    }
}

impl Dropped {
    fn decode(&self) -> Vec<ResourceSpans> {
        ExportTraceServiceRequest::decode(&*self.encoded)
            .map(|request| request.resource_spans)
            .unwrap_or_default()
    }
}

/// Splits a batch into one group per trace, resource and scope.
fn split_by_trace(request: ExportTraceServiceRequest) -> Vec<(TraceId, ResourceSpans, u64)> {
    let mut split = Vec::new();
    for group in request.resource_spans {
        for scope in group.scope_spans {
            let mut traces: HashMap<TraceId, Vec<_>> = HashMap::new();
            for span in scope.spans {
                if let Ok(id) = TraceId::try_from(&*span.trace_id) {
                    traces.entry(id).or_default().push(span);
                }
            }
            for (id, spans) in traces {
                let count = spans.len() as u64;
                let scope_spans = vec![ScopeSpans {
                    scope: scope.scope.clone(),
                    schema_url: scope.schema_url.clone(),
                    spans,
                }];
                let group = ResourceSpans {
                    resource: group.resource.clone(),
                    schema_url: group.schema_url.clone(),
                    scope_spans,
                };
                split.push((id, group, count));
            }
        }
    }
    split
}

/// Records the sampling probability on each span. Everything arrives unsampled, so
/// there is no earlier threshold to combine with.
fn stamped(mut trace: Vec<ResourceSpans>, percentage: f64) -> Vec<ResourceSpans> {
    let state = trace_state(percentage);
    let spans = trace
        .iter_mut()
        .flat_map(|group| &mut group.scope_spans)
        .flat_map(|scope| &mut scope.spans);
    for span in spans {
        span.trace_state = match span.trace_state.as_str() {
            "" => state.clone(),
            other => format!("{state},{other}"),
        };
    }
    trace
}
