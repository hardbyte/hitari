//! Receives every span and log record, waits for each trace to finish, and applies the
//! policies in force at that moment. What is dropped stays in memory for a while, so that
//! a new policy can be previewed on real traffic and can bring back what it matches.
//!
//! Log records wait with their trace, because they are kept when it is. The exceptions
//! are those that are kept anyway, which go straight through, and those without a trace.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans};
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::policy::{
    PolicySet, is_sampled, is_valid, now, records, sample_record, spans, trace_state,
};
use crate::setting;

type TraceId = [u8; 16];

/// What the engine keeps, grouped by resource and scope.
#[derive(Debug, Default)]
pub struct Kept {
    pub spans: Vec<ResourceSpans>,
    pub logs: Vec<ResourceLogs>,
}

/// Too much waits for a decision. The sender should try again later.
#[derive(Debug)]
pub struct Full;

pub struct Config {
    pub wait: Duration,
    /// Bytes that wait for a decision, over all shards. Beyond it, exports are refused as
    /// retryable, so the sender keeps them.
    pub pending_bytes: usize,
    /// Bytes of what was dropped, kept for preview and look-back, over all shards.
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
    pending_bytes: usize,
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
    pub logs_received: AtomicU64,
    pub logs_kept: AtomicU64,
    pub logs_dropped: AtomicU64,
    pub logs_recovered: AtomicU64,
    pub exports_refused: AtomicU64,
    pub forward_failures: AtomicU64,
}

/// A numbered policy set. The control plane numbers them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub version: u64,
    pub set: PolicySet,
}

pub struct Engine {
    config: Config,
    shards: Vec<Mutex<Shard>>,
    pub current: ArcSwap<Version>,
    pub counters: Counters,
    /// Traces and log records decided by each policy since it last changed.
    pub hits: Mutex<Hits>,
    out: mpsc::Sender<Kept>,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Recovered {
    pub traces: usize,
    pub logs: usize,
}

impl Engine {
    /// Returns the engine and what it keeps, for the caller to forward. It must run inside
    /// a tokio runtime.
    pub fn start(config: Config, current: Version) -> (Arc<Self>, mpsc::Receiver<Kept>) {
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

    /// Takes in spans, or refuses them all when too much waits for a decision.
    pub async fn accept_spans(&self, request: ExportTraceServiceRequest) -> Result<(), Full> {
        self.check_room()?;
        let mut late = Kept::default();
        for (id, group, count) in split_spans(request) {
            self.counters.spans_received.fetch_add(count, Relaxed);
            let mut shard = self.shard(&id).lock().unwrap();
            match shard.decided.get(&id).copied() {
                Some(share) if is_sampled(&id, share) => {
                    late.spans.extend(stamped(vec![group], share));
                }
                Some(_) => {}
                None => shard.wait(id, |unit| {
                    let bytes = group.encoded_len();
                    unit.spans.push(group);
                    bytes
                }),
            }
        }
        self.send(late).await;
        Ok(())
    }

    /// Takes in log records, or refuses them all when too much waits for a decision.
    pub async fn accept_logs(&self, request: ExportLogsServiceRequest) -> Result<(), Full> {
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
            shard.wait(id, |unit| {
                let bytes = now_kept.iter().chain(&waiting);
                let bytes = bytes.map(Message::encoded_len).sum();
                unit.sent.extend(now_kept);
                unit.logs.extend(waiting);
                bytes
            });
        }
        self.add_hits(hits);
        self.send(kept).await;
        Ok(())
    }

    async fn send(&self, kept: Kept) {
        if !kept.spans.is_empty() || !kept.logs.is_empty() {
            let _ = self.out.send(kept).await;
        }
    }

    fn shard(&self, id: &TraceId) -> &Mutex<Shard> {
        &self.shards[usize::from(id[15]) % SHARDS]
    }

    fn check_room(&self) -> Result<(), Full> {
        let limit = self.config.pending_bytes / SHARDS;
        let is_full = |shard: &Mutex<Shard>| shard.lock().unwrap().pending_bytes > limit;
        if self.shards.iter().any(is_full) {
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
    async fn decide_due(&self, at: Instant) {
        let policies = &self.current.load_full().set;
        let time = now();
        let limit = self.config.history_bytes / SHARDS;
        for shard in &self.shards {
            let due = shard.lock().unwrap().take_due(at, self.config.wait);
            let mut hits = Hits::new();
            for (id, unit) in due {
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
                self.send(settled.kept).await;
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
            let engine = self.clone();
            let found = tokio::task::spawn_blocking(move || engine.recover(index))
                .await
                .unwrap_or_default();
            for kept in found {
                recovered.traces += usize::from(!kept.spans.is_empty());
                recovered.logs += kept.logs.iter().flat_map(records).count();
                self.send(kept).await;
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
        let mut found = HashMap::new();
        settle_again(&history, policies, time, |dropped, _, settled, _| {
            if !settled.kept.spans.is_empty() || !settled.kept.logs.is_empty() {
                found.insert(Arc::as_ptr(dropped), settled);
            }
        });
        // Something that has left the history in the meantime may have been recovered by
        // another look back, so only what is still in it is taken.
        let mut taken = Vec::new();
        let mut shard = shard.lock().unwrap();
        for dropped in std::mem::take(&mut shard.history) {
            let Some(settled) = found.remove(&Arc::as_ptr(&dropped)) else {
                shard.history.push_back(dropped);
                continue;
            };
            shard.history_bytes -= dropped.bytes();
            if let Some(share) = settled.trace_share
                && let Some(id) = dropped.id
                && let Some(decided) = shard.decided.get_mut(&id)
            {
                *decided = share;
            }
            if let Some(rest) = Dropped::new(dropped.id, dropped.at, settled.rest) {
                shard.history_bytes += rest.bytes();
                shard.history.push_back(Arc::new(rest));
            }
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

/// Decides again about a history, and hands over each result with the number of log
/// records that were decided. Traces go first, because log records that came later than
/// their trace are apart from it, and follow it.
fn settle_again(
    history: &[Arc<Dropped>],
    policies: &PolicySet,
    time: u64,
    mut each: impl FnMut(&Arc<Dropped>, usize, Settled, Hits),
) {
    let mut shares = HashMap::new();
    let (traces, others): (Vec<_>, Vec<_>) = history
        .iter()
        .partition(|dropped| !dropped.spans.is_empty());
    for dropped in traces.into_iter().chain(others) {
        let unit = dropped.decode();
        let logs = unit.logs.iter().flat_map(records).count();
        let decided = dropped.id.and_then(|id| shares.get(&id).copied());
        let mut hits = Hits::new();
        let settled = unit.settle(policies, dropped.id, decided, time, &mut hits);
        if let (Some(id), Some(share)) = (dropped.id, settled.trace_share) {
            shares.insert(id, share);
        }
        each(dropped, logs, settled, hits);
    }
}

impl Shard {
    /// Adds something to a trace that is not decided yet. `add` returns its size.
    fn wait(&mut self, id: TraceId, add: impl FnOnce(&mut Unit) -> usize) {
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
        let bytes = add(&mut pending.unit);
        pending.bytes += bytes;
        self.pending_bytes += bytes;
        let first_span = pending.first_span.is_none() && !pending.unit.spans.is_empty();
        if first_span {
            pending.first_span = Some(now);
        }
        if is_new || first_span {
            self.order.push_back((now, id));
        }
    }

    fn take_due(&mut self, at: Instant, wait: Duration) -> Vec<(TraceId, Unit)> {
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
                self.pending_bytes -= pending.bytes;
                due.push((id, pending.unit));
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
