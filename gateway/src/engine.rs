//! Receives every span and log record, waits for each trace to finish, and applies the
//! policies in force at that moment. What is dropped stays in memory for a while, so that
//! a new policy can be previewed on real traffic and can bring back what it matches.
//!
//! Log records wait with their trace, because they are kept when it is. The exceptions
//! are those that are kept anyway, which go straight through, and those without a trace.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::policy::{
    self, Baseline, Policy, PolicySet, is_sampled, is_valid, now, records, sample_record, spans,
    trace_state,
};
use crate::setting;

type TraceId = [u8; 16];

/// What the engine keeps, grouped by resource and scope.
#[derive(Debug, Default)]
pub struct Kept {
    pub spans: Vec<ResourceSpans>,
    pub logs: Vec<ResourceLogs>,
    /// The memory it takes, for [`Engine::sent`].
    pub bytes: usize,
}

/// Too much waits for a decision. The sender should try again later.
#[derive(Debug)]
pub struct Full;

pub struct Config {
    pub wait: Duration,
    /// Memory for what waits for a decision or to be forwarded. Beyond it, exports are
    /// refused as retryable, so the sender keeps them.
    pub pending_bytes: usize,
    /// Bytes of what was dropped, kept for preview and look-back, over all shards.
    pub history_bytes: usize,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        // The rest is for exports on their way in, for decisions and for the allocator.
        let memory = setting("MEMORY_MIB", 1024_usize)? << 20;
        Ok(Self {
            wait: Duration::from_millis(setting("DECISION_WAIT_MS", 5_000)?),
            pending_bytes: memory / 2,
            history_bytes: memory / 4,
        })
    }
}

const SHARDS: usize = 16;
/// A decision outlives its trace, so that late spans and log records follow it.
const DECISIONS_PER_SHARD: usize = 50_000;
/// Log records are sent before the spans around them end. They wait this many times
/// longer than a trace does for its first span.
const LOGS_WAIT: u32 = 6;

#[derive(Default)]
struct Shard {
    pending: HashMap<TraceId, Pending>,
    /// When to look at each trace, oldest first.
    order: VecDeque<(Instant, TraceId)>,
    /// The share at which each trace was decided.
    decided: HashMap<TraceId, f64>,
    decided_order: VecDeque<TraceId>,
    history: VecDeque<Arc<Dropped>>,
    history_bytes: usize,
}

struct Pending {
    unit: Unit,
    bytes: usize,
    first_seen: Instant,
    first_span: Option<Instant>,
}

/// The spans and log records of one trace, or some log records without one.
#[derive(Default)]
struct Unit {
    spans: Vec<ResourceSpans>,
    logs: Vec<ResourceLogs>,
    /// Copies of records that were kept already. Trace policies can match them.
    sent: Vec<ResourceLogs>,
}

/// What was dropped of a unit, encoded because decoded it takes several times the memory.
struct Dropped {
    id: Option<TraceId>,
    at: u64,
    spans: Vec<u8>,
    logs: Vec<u8>,
    sent: Vec<u8>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counters {
    pub spans_received: AtomicU64,
    pub traces_kept: AtomicU64,
    pub traces_dropped: AtomicU64,
    pub traces_recovered: AtomicU64,
    /// Spans that came after their trace was dropped.
    pub late_spans_dropped: AtomicU64,
    pub logs_received: AtomicU64,
    pub logs_kept: AtomicU64,
    pub logs_dropped: AtomicU64,
    pub logs_recovered: AtomicU64,
    pub exports_refused: AtomicU64,
    pub forward_failures: AtomicU64,
}

/// A numbered policy set. The control plane numbers them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Version<S = PolicySet> {
    pub version: u64,
    pub set: S,
}

pub struct Engine {
    config: Config,
    shards: Vec<Mutex<Shard>>,
    pub current: ArcSwap<Version>,
    pub counters: Counters,
    /// Traces and log records decided by each policy since it last changed.
    pub hits: Mutex<Hits>,
    /// The memory taken by what waits for a decision or to be forwarded.
    held: AtomicUsize,
    out: mpsc::UnboundedSender<Kept>,
}

/// Counts by policy ID, or by `baseline.traces` and `baseline.logs`.
pub type Hits = HashMap<String, u64>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// The dropped traces and log records examined, and the seconds they reach back.
    pub examined: usize,
    pub examined_logs: usize,
    pub reaches_back_seconds: u64,
    pub would_keep: usize,
    pub would_keep_spans: usize,
    pub would_keep_logs: usize,
    pub by_policy: Hits,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    pub traces: usize,
    pub logs: usize,
}

impl Engine {
    /// Returns the engine and what it keeps, for the caller to forward. It must run inside
    /// a tokio runtime.
    pub fn start(config: Config, current: Version) -> (Arc<Self>, mpsc::UnboundedReceiver<Kept>) {
        let (out, kept) = mpsc::unbounded_channel();
        let engine = Arc::new(Self {
            config,
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            current: ArcSwap::from_pointee(current),
            counters: Counters::default(),
            hits: Mutex::default(),
            held: AtomicUsize::new(0),
            out,
        });
        tokio::spawn({
            let engine = engine.clone();
            async move {
                let mut ticks = tokio::time::interval(Duration::from_millis(200));
                loop {
                    ticks.tick().await;
                    engine.decide_due(Instant::now());
                }
            }
        });
        (engine, kept)
    }

    /// Takes in spans, or refuses them all when too much waits for a decision.
    pub fn accept_spans(&self, request: ExportTraceServiceRequest) -> Result<(), Full> {
        self.check_room()?;
        let mut late = Kept::default();
        for (id, group, count) in split_spans(request) {
            self.counters.spans_received.fetch_add(count, Relaxed);
            let mut shard = self.shard(&id).lock().unwrap();
            match shard.decided.get(&id).copied() {
                Some(share) if is_sampled(&id, share) => {
                    late.spans.extend(stamped(vec![group], share));
                }
                Some(_) => {
                    // A look-back brings back the whole trace, so it needs this too.
                    self.counters.late_spans_dropped.fetch_add(count, Relaxed);
                    let rest = Unit {
                        spans: vec![group],
                        ..Unit::default()
                    };
                    shard.hold(Some(id), now(), rest, self.config.history_bytes / SHARDS);
                }
                None => {
                    let bytes = spans_size(&group);
                    self.held.fetch_add(bytes, Relaxed);
                    shard.wait(id, bytes, |unit| unit.spans.push(group));
                }
            }
        }
        self.send(late);
        Ok(())
    }

    /// Takes in log records, or refuses them all when too much waits for a decision.
    pub fn accept_logs(&self, request: ExportLogsServiceRequest) -> Result<(), Full> {
        self.check_room()?;
        let policies = &self.current.load_full().set;
        let time = now();
        let mut hits = Hits::new();
        let mut kept = Kept::default();
        for (id, group) in split_logs_by_trace(request) {
            let count = records(&group).count() as u64;
            self.counters.logs_received.fetch_add(count, Relaxed);
            // The lock is held while deciding, so that the trace is not decided meanwhile.
            let index = id.unwrap_or_else(rand::random);
            let mut shard = self.shard(&index).lock().unwrap();
            let decided = id.and_then(|id| shard.decided.get(&id).copied());
            let Some(id) = id.filter(|_| decided.is_none()) else {
                let unit = Unit {
                    logs: vec![group],
                    ..Unit::default()
                };
                let settled = unit.settle(policies, id, decided, time, &mut hits);
                self.count(&settled);
                kept.logs.extend(settled.kept.logs);
                let limit = self.config.history_bytes / SHARDS;
                shard.hold(id, time, settled.rest, limit);
                continue;
            };
            let (now_kept, waiting) = partition(vec![group], |resource, record| {
                let own = policies.log_share(resource, record, time);
                let certain = own.percentage >= 100.0;
                if certain {
                    hit(&mut hits, own.policy.unwrap_or("baseline.logs"));
                }
                certain
            });
            let count = now_kept.iter().flat_map(records).count() as u64;
            self.counters.logs_kept.fetch_add(count, Relaxed);
            kept.logs.extend(now_kept.iter().cloned());
            let bytes = now_kept.iter().chain(&waiting).map(logs_size).sum();
            self.held.fetch_add(bytes, Relaxed);
            shard.wait(id, bytes, |unit| {
                unit.sent.extend(now_kept);
                unit.logs.extend(waiting);
            });
        }
        self.add_hits(hits);
        self.send(kept);
        Ok(())
    }

    fn send(&self, mut kept: Kept) {
        if !kept.spans.is_empty() || !kept.logs.is_empty() {
            let spans = kept.spans.iter().map(spans_size).sum::<usize>();
            kept.bytes = spans + kept.logs.iter().map(logs_size).sum::<usize>();
            self.held.fetch_add(kept.bytes, Relaxed);
            let _ = self.out.send(kept);
        }
    }

    /// Whoever forwards calls this once something is forwarded, or given up.
    pub fn sent(&self, bytes: usize) {
        self.held.fetch_sub(bytes, Relaxed);
    }

    /// The memory taken by what waits for a decision or to be forwarded.
    pub fn held(&self) -> usize {
        self.held.load(Relaxed)
    }

    pub fn is_full(&self) -> bool {
        self.held() > self.config.pending_bytes
    }

    fn shard(&self, id: &TraceId) -> &Mutex<Shard> {
        &self.shards[usize::from(id[15]) % SHARDS]
    }

    fn check_room(&self) -> Result<(), Full> {
        if self.is_full() {
            self.counters.exports_refused.fetch_add(1, Relaxed);
            return Err(Full);
        }
        Ok(())
    }

    fn count(&self, settled: &Settled) {
        let counters = &self.counters;
        let logs = |groups: &[ResourceLogs]| groups.iter().flat_map(records).count() as u64;
        let (traces_kept, traces_dropped) = match settled.trace_share {
            Some(_) if !settled.kept.spans.is_empty() => (1, 0),
            Some(_) => (0, 1),
            None => (0, 0),
        };
        counters.traces_kept.fetch_add(traces_kept, Relaxed);
        counters.traces_dropped.fetch_add(traces_dropped, Relaxed);
        let (logs_kept, logs_dropped) = (logs(&settled.kept.logs), logs(&settled.rest.logs));
        counters.logs_kept.fetch_add(logs_kept, Relaxed);
        counters.logs_dropped.fetch_add(logs_dropped, Relaxed);
    }

    fn add_hits(&self, hits: Hits) {
        let mut totals = self.hits.lock().unwrap();
        for (policy, count) in hits {
            *totals.entry(policy).or_default() += count;
        }
    }

    /// Decides the traces whose wait is over, one shard at a time.
    /// Decides on what has waited long enough at `at`. The engine does this by itself.
    pub fn decide_due(&self, at: Instant) {
        let policies = &self.current.load_full().set;
        let time = now();
        let limit = self.config.history_bytes / SHARDS;
        for shard in &self.shards {
            let due = shard.lock().unwrap().take_due(at, self.config.wait);
            let mut hits = Hits::new();
            for (id, unit, bytes) in due {
                // Some of it may have arrived while the rest was being decided.
                let earlier = shard.lock().unwrap().decided.get(&id).copied();
                let settled = unit.settle(policies, Some(id), earlier, time, &mut hits);
                self.count(&settled);
                {
                    let mut shard = shard.lock().unwrap();
                    if let Some(share) = settled.trace_share {
                        shard.remember(id, share);
                    }
                    shard.hold(Some(id), time, settled.rest, limit);
                }
                self.send(settled.kept);
                self.held.fetch_sub(bytes, Relaxed);
            }
            self.add_hits(hits);
        }
    }

    /// Puts a version in force for everything that is not decided yet.
    pub fn apply(&self, version: Version) {
        let version = Arc::new(version);
        let before = self.current.swap(version.clone());
        let (old, new) = (&before.set.policies, &version.set.policies);
        let mut hits = self.hits.lock().unwrap();
        hits.retain(|id, _| {
            old.get(id)
                .is_some_and(|policy| new.get(id) == Some(policy))
        });
    }

    /// Whether this engine kept a trace, as far as it remembers.
    pub fn has_kept(&self, id: &TraceId) -> bool {
        let decided = self.shard(id).lock().unwrap().decided.get(id).copied();
        decided.is_some_and(|share| is_sampled(id, share))
    }

    /// Forwards a whole trace that was dropped long ago, if `policy` would keep it.
    pub fn bring_back(&self, spans: Vec<ResourceSpans>, policy: &Policy) -> bool {
        let id = spans.iter().flat_map(policy::spans).next();
        let id = id.and_then(|span| TraceId::try_from(&*span.trace_id).ok());
        let set = PolicySet {
            baseline: Baseline {
                traces: 0.0,
                logs: 0.0,
            },
            policies: [(String::new(), policy.clone())].into(),
        };
        let unit = Unit {
            spans,
            ..Unit::default()
        };
        let settled = unit.settle(&set, id, None, now(), &mut Hits::new());
        let is_kept = !settled.kept.spans.is_empty();
        let recovered = &self.counters.traces_recovered;
        recovered.fetch_add(u64::from(is_kept), Relaxed);
        self.send(settled.kept);
        is_kept
    }

    /// What one shard dropped recently. It is examined after the lock is released, so that
    /// a preview does not hold up what comes in.
    fn history(shard: &Mutex<Shard>) -> Vec<Arc<Dropped>> {
        shard.lock().unwrap().history.iter().cloned().collect()
    }

    /// What `set` would keep of what was dropped recently.
    pub fn preview(&self, set: &PolicySet) -> Preview {
        let time = now();
        let mut preview = Preview::default();
        for shard in &self.shards {
            let history = Self::history(shard);
            if let Some(oldest) = history.first() {
                let reach = time.saturating_sub(oldest.at);
                preview.reaches_back_seconds = preview.reaches_back_seconds.max(reach);
            }
            settle_again(&history, set, time, |_, unit_logs, settled, hits| {
                preview.examined += usize::from(settled.trace_share.is_some());
                preview.examined_logs += unit_logs;
                let kept = &settled.kept;
                preview.would_keep += usize::from(!kept.spans.is_empty());
                preview.would_keep_spans += kept.spans.iter().flat_map(spans).count();
                preview.would_keep_logs += kept.logs.iter().flat_map(records).count();
                if !kept.spans.is_empty() || !kept.logs.is_empty() {
                    for (policy, count) in hits {
                        *preview.by_policy.entry(policy).or_default() += count;
                    }
                }
            });
        }
        preview
    }

    /// Forwards what was dropped and the current policies would keep.
    pub async fn look_back(self: Arc<Self>) -> Recovered {
        let mut recovered = Recovered::default();
        for index in 0..SHARDS {
            // What it finds takes more memory than what is remembered.
            while self.is_full() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let engine = self.clone();
            let found = tokio::task::spawn_blocking(move || engine.recover(index))
                .await
                .unwrap_or_default();
            for kept in found {
                recovered.traces += usize::from(!kept.spans.is_empty());
                recovered.logs += kept.logs.iter().flat_map(records).count();
                self.send(kept);
            }
        }
        let counters = &self.counters;
        let (traces, logs) = (recovered.traces as u64, recovered.logs as u64);
        counters.traces_recovered.fetch_add(traces, Relaxed);
        counters.logs_recovered.fetch_add(logs, Relaxed);
        recovered
    }

    /// Takes what the current policies would keep out of a shard's history.
    fn recover(&self, shard: usize) -> Vec<Kept> {
        let policies = &self.current.load_full().set;
        let time = now();
        let shard = &self.shards[shard];
        let history = Self::history(shard);
        let mut found = Vec::new();
        settle_again(&history, policies, time, |parts, _, settled, _| {
            if !settled.kept.spans.is_empty() || !settled.kept.logs.is_empty() {
                let last = parts[parts.len() - 1];
                found.push((parts.into_iter().map(Arc::as_ptr).collect(), last, settled));
            }
        });
        let mut shard = shard.lock().unwrap();
        // Something that has left the history in the meantime may have been recovered by
        // another look-back, so only what is still in it whole is taken.
        let present: HashSet<_> = shard.history.iter().map(Arc::as_ptr).collect();
        found
            .retain(|(parts, ..): &(Vec<_>, _, _)| parts.iter().all(|part| present.contains(part)));
        let gone: HashSet<_> = found
            .iter()
            .flat_map(|(parts, ..)| parts)
            .copied()
            .collect();
        shard
            .history
            .retain(|part| !gone.contains(&Arc::as_ptr(part)));
        shard.history_bytes = shard.history.iter().map(|part| part.bytes()).sum();
        let mut taken = Vec::new();
        for (_, last, settled) in found {
            if let Some(share) = settled.trace_share
                && let Some(id) = last.id
                && let Some(decided) = shard.decided.get_mut(&id)
            {
                *decided = share;
            }
            // As new as it was, but at the end. So it stays a little longer than others.
            shard.hold(last.id, last.at, settled.rest, usize::MAX);
            taken.push(settled.kept);
        }
        taken
    }
}

struct Settled {
    kept: Kept,
    rest: Unit,
    /// Only when the unit has spans.
    trace_share: Option<f64>,
}

impl Unit {
    /// Splits it into what is kept and what is dropped. `decided` is the share of the
    /// trace, if that is known already.
    fn settle(
        self,
        policies: &PolicySet,
        id: Option<TraceId>,
        decided: Option<f64>,
        time: u64,
        hits: &mut Hits,
    ) -> Settled {
        let share = decided.or_else(|| {
            let logs = self.logs.iter().chain(&self.sent);
            (!self.spans.is_empty()).then(|| {
                let share = policies.trace_share(&self.spans, logs, time);
                hit(hits, share.policy.unwrap_or("baseline.traces"));
                share.percentage
            })
        });
        let trace_share = share.unwrap_or(0.0);
        let keep_trace = share.is_some() && id.is_some_and(|id| is_sampled(&id, trace_share));
        let (logs, dropped) = partition(self.logs, |resource, record| {
            let own = policies.log_share(resource, record, time);
            let kept = sample_record(record, own.percentage.max(trace_share));
            // One that is kept because of its trace was not decided by a log policy.
            if !kept || own.percentage >= trace_share {
                hit(hits, own.policy.unwrap_or("baseline.logs"));
            }
            kept
        });
        let mut settled = Settled {
            trace_share: share.filter(|_| !self.spans.is_empty()),
            kept: Kept::default(),
            rest: Unit {
                logs: dropped,
                ..Unit::default()
            },
        };
        if keep_trace {
            settled.kept.spans = stamped(self.spans, trace_share);
        } else if !self.spans.is_empty() {
            settled.rest.spans = self.spans;
            settled.rest.sent = self.sent;
            settled.rest.sent.extend(logs.iter().cloned());
        }
        settled.kept.logs = logs;
        settled
    }
}

fn hit(hits: &mut Hits, policy: &str) {
    match hits.get_mut(policy) {
        Some(count) => *count += 1,
        None => {
            hits.insert(policy.to_owned(), 1);
        }
    }
}

/// Decides again about a history, and hands over each result with the parts it is about and
/// the number of log records in them. What came later than its trace is apart from it, and
/// is put together with it here.
fn settle_again<'a>(
    history: &'a [Arc<Dropped>],
    policies: &PolicySet,
    time: u64,
    mut each: impl FnMut(Vec<&'a Arc<Dropped>>, usize, Settled, Hits),
) {
    let mut by_trace: HashMap<TraceId, usize> = HashMap::new();
    let mut units: Vec<Vec<&Arc<Dropped>>> = Vec::new();
    for dropped in history {
        let known = dropped
            .id
            .map(|id| *by_trace.entry(id).or_insert(units.len()));
        match known.and_then(|index| units.get_mut(index)) {
            Some(parts) => parts.push(dropped),
            None => units.push(vec![dropped]),
        }
    }
    for parts in units {
        let mut unit = Unit::default();
        for part in &parts {
            let part = part.decode();
            unit.spans.extend(part.spans);
            unit.logs.extend(part.logs);
            unit.sent.extend(part.sent);
        }
        let logs = unit.logs.iter().flat_map(records).count();
        let mut hits = Hits::new();
        let settled = unit.settle(policies, parts[0].id, None, time, &mut hits);
        each(parts, logs, settled, hits);
    }
}

impl Shard {
    /// Adds something to a trace that is not decided yet.
    fn wait(&mut self, id: TraceId, bytes: usize, add: impl FnOnce(&mut Unit)) {
        let now = Instant::now();
        let mut is_new = false;
        let pending = self.pending.entry(id).or_insert_with(|| {
            is_new = true;
            Pending {
                unit: Unit::default(),
                bytes: 0,
                first_seen: now,
                first_span: None,
            }
        });
        add(&mut pending.unit);
        pending.bytes += bytes;
        let first_span = pending.first_span.is_none() && !pending.unit.spans.is_empty();
        if first_span {
            pending.first_span = Some(now);
        }
        if is_new || first_span {
            self.order.push_back((now, id));
        }
    }

    fn take_due(&mut self, at: Instant, wait: Duration) -> Vec<(TraceId, Unit, usize)> {
        let mut due = Vec::new();
        while let Some((since, id)) = self.order.front().copied()
            && at.saturating_duration_since(since) >= wait
        {
            self.order.pop_front();
            let Some(pending) = self.pending.get(&id) else {
                continue;
            };
            match pending.first_span {
                // The entry from its first log record. The one from its first span follows.
                Some(first_span) if first_span > since => continue,
                None if at.saturating_duration_since(pending.first_seen) < wait * LOGS_WAIT => {
                    self.order.push_back((at, id));
                    continue;
                }
                _ => {}
            }
            if let Some(pending) = self.pending.remove(&id) {
                due.push((id, pending.unit, pending.bytes));
            }
        }
        due
    }

    fn remember(&mut self, id: TraceId, share: f64) {
        if self.decided.insert(id, share).is_some() {
            return;
        }
        self.decided_order.push_back(id);
        if self.decided_order.len() > DECISIONS_PER_SHARD
            && let Some(oldest) = self.decided_order.pop_front()
        {
            self.decided.remove(&oldest);
        }
    }

    fn hold(&mut self, id: Option<TraceId>, at: u64, rest: Unit, limit: usize) {
        let Some(dropped) = Dropped::new(id, at, rest) else {
            return;
        };
        self.history_bytes += dropped.bytes();
        self.history.push_back(Arc::new(dropped));
        while self.history_bytes > limit
            && let Some(oldest) = self.history.pop_front()
        {
            self.history_bytes -= oldest.bytes();
        }
    }
}

impl Dropped {
    fn new(id: Option<TraceId>, at: u64, rest: Unit) -> Option<Self> {
        if rest.spans.is_empty() && rest.logs.is_empty() {
            return None;
        }
        Some(Self {
            id,
            at,
            spans: ExportTraceServiceRequest {
                resource_spans: rest.spans,
            }
            .encode_to_vec(),
            logs: encode_logs(rest.logs),
            sent: encode_logs(rest.sent),
        })
    }

    fn bytes(&self) -> usize {
        // Many are small, so the struct itself counts too.
        size_of::<Self>() + self.spans.len() + self.logs.len() + self.sent.len()
    }

    fn decode(&self) -> Unit {
        Unit {
            spans: ExportTraceServiceRequest::decode(&*self.spans)
                .map(|request| request.resource_spans)
                .unwrap_or_default(),
            logs: decode_logs(&self.logs),
            sent: decode_logs(&self.sent),
        }
    }
}

fn encode_logs(resource_logs: Vec<ResourceLogs>) -> Vec<u8> {
    ExportLogsServiceRequest { resource_logs }.encode_to_vec()
}

fn decode_logs(bytes: &[u8]) -> Vec<ResourceLogs> {
    ExportLogsServiceRequest::decode(bytes)
        .map(|request| request.resource_logs)
        .unwrap_or_default()
}

/// Splits log records in two, and keeps their grouping by resource and scope.
fn partition(
    groups: Vec<ResourceLogs>,
    mut keep: impl FnMut(Option<&Resource>, &mut LogRecord) -> bool,
) -> (Vec<ResourceLogs>, Vec<ResourceLogs>) {
    let (mut kept, mut others) = (Vec::new(), Vec::new());
    for group in groups {
        let resource = group.resource;
        for scope in group.scope_logs {
            let mut both = (Vec::new(), Vec::new());
            for mut record in scope.log_records {
                let side = if keep(resource.as_ref(), &mut record) {
                    &mut both.0
                } else {
                    &mut both.1
                };
                side.push(record);
            }
            for (groups, log_records) in [(&mut kept, both.0), (&mut others, both.1)] {
                if !log_records.is_empty() {
                    groups.push(ResourceLogs {
                        resource: resource.clone(),
                        schema_url: group.schema_url.clone(),
                        scope_logs: vec![ScopeLogs {
                            scope: scope.scope.clone(),
                            schema_url: scope.schema_url.clone(),
                            log_records,
                        }],
                    });
                }
            }
        }
    }
    (kept, others)
}

/// Splits a batch into one group per trace, resource and scope. Records without a trace
/// stay together.
fn split_logs_by_trace(request: ExportLogsServiceRequest) -> Vec<(Option<TraceId>, ResourceLogs)> {
    let mut split = Vec::new();
    for group in request.resource_logs {
        for scope in group.scope_logs {
            let mut traces: HashMap<Option<TraceId>, Vec<_>> = HashMap::new();
            for mut record in scope.log_records {
                remove_route(&mut record.attributes);
                let id = TraceId::try_from(&*record.trace_id).ok().filter(is_valid);
                traces.entry(id).or_default().push(record);
            }
            for (id, log_records) in traces {
                let scope_logs = vec![ScopeLogs {
                    scope: scope.scope.clone(),
                    schema_url: scope.schema_url.clone(),
                    log_records,
                }];
                let group = ResourceLogs {
                    resource: group.resource.clone(),
                    schema_url: group.schema_url.clone(),
                    scope_logs,
                };
                split.push((id, group));
            }
        }
    }
    split
}

/// Removes the attribute that a collector routes by. It is the last one, if it is there.
fn remove_route(attributes: &mut Vec<KeyValue>) {
    attributes.pop_if(|attribute| attribute.key == "hitari.route");
}

/// Splits a batch into one group per trace, resource and scope.
fn split_spans(request: ExportTraceServiceRequest) -> Vec<(TraceId, ResourceSpans, u64)> {
    let mut split = Vec::new();
    for group in request.resource_spans {
        for scope in group.scope_spans {
            let mut traces: HashMap<TraceId, Vec<_>> = HashMap::new();
            for mut span in scope.spans {
                remove_route(&mut span.attributes);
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

// Decoded telemetry takes several times the memory of its encoding, so limits on memory
// count these estimates instead.

/// What the allocator adds to each allocation.
const ALLOCATION: usize = 16;

fn spans_size(group: &ResourceSpans) -> usize {
    let spans = spans(group).map(|span| {
        let events = span.events.iter().map(|event| {
            size_of_val(event) + event.name.len() + attributes_size(&event.attributes)
        });
        let links = span.links.iter().map(|link| {
            size_of_val(link) + 24 + 2 * ALLOCATION + attributes_size(&link.attributes)
        });
        size_of_val(span)
            + (span.trace_id.len() + span.span_id.len() + span.parent_span_id.len())
            + (span.name.len() + span.trace_state.len())
            + 5 * ALLOCATION
            + attributes_size(&span.attributes)
            + events.sum::<usize>()
            + links.sum::<usize>()
    });
    let resource = group.resource.as_ref();
    let resource = resource.map_or(0, |resource| attributes_size(&resource.attributes));
    size_of_val(group) + size_of::<ScopeSpans>() + resource + spans.sum::<usize>()
}

fn logs_size(group: &ResourceLogs) -> usize {
    let records = records(group).map(|record| {
        size_of_val(record)
            + (record.trace_id.len() + record.span_id.len() + record.severity_text.len())
            + 4 * ALLOCATION
            + record.body.as_ref().map_or(0, value_size)
            + attributes_size(&record.attributes)
    });
    let resource = group.resource.as_ref();
    let resource = resource.map_or(0, |resource| attributes_size(&resource.attributes));
    size_of_val(group) + size_of::<ScopeLogs>() + resource + records.sum::<usize>()
}

fn attributes_size(attributes: &[KeyValue]) -> usize {
    let each = attributes.iter().map(|attribute| {
        let value = attribute.value.as_ref().map_or(0, value_size);
        size_of_val(attribute) + ALLOCATION + attribute.key.len() + value
    });
    ALLOCATION + each.sum::<usize>()
}

fn value_size(value: &AnyValue) -> usize {
    match &value.value {
        Some(any_value::Value::StringValue(text)) => ALLOCATION + text.len(),
        // Other values are small, or rare enough for the encoded size to do.
        _ => ALLOCATION + value.encoded_len(),
    }
}
