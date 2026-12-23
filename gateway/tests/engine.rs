//! Random telemetry, changes and look-backs in a random order. Whatever happens, nothing is
//! lost or sent twice, and a trace is kept whole or not at all.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use hitari_gateway::engine::{Config, Engine, Kept, Version};
use hitari_gateway::policy::{Baseline, Policy, PolicySet, records, spans};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, Status};
use proptest::prelude::*;

const WAIT: Duration = Duration::from_secs(3600);
const TRACES: u8 = 12;

#[derive(Clone, Debug)]
enum Step {
    /// An export with one span for each of these traces.
    Spans(Vec<u8>, bool),
    /// An export with one record for each of these traces. 0 is for one without a trace.
    Logs(Vec<u8>, i32),
    Decide {
        with_only_logs: bool,
    },
    Apply {
        baseline: Baseline,
        policy: Option<(bool, f64)>,
    },
    LookBack,
}

fn share() -> impl Strategy<Value = f64> {
    prop_oneof![Just(0.0), Just(100.0), 0.0..100.0]
}

fn step() -> impl Strategy<Value = Step> {
    let traces = || proptest::collection::vec(1..=TRACES, 1..6);
    let with_loose = proptest::collection::vec(0..=TRACES, 1..6);
    prop_oneof![
        4 => (traces(), proptest::bool::weighted(0.2)).prop_map(|(ids, error)| Step::Spans(ids, error)),
        4 => (with_loose, prop_oneof![Just(9), Just(17)]).prop_map(|(ids, level)| Step::Logs(ids, level)),
        3 => any::<bool>().prop_map(|with_only_logs| Step::Decide { with_only_logs }),
        2 => (share(), share(), proptest::option::of((any::<bool>(), share()))).prop_map(
            |(traces, logs, policy)| Step::Apply { baseline: Baseline { traces, logs }, policy }
        ),
        1 => Just(Step::LookBack),
    ]
}

/// Everything that came out so far, by the number that each span and record has.
#[derive(Default)]
struct Out {
    spans: HashMap<u64, usize>,
    records: HashMap<u64, usize>,
}

impl Out {
    fn add(&mut self, engine: &Engine, kept: Kept) {
        for span in kept.spans.iter().flat_map(spans) {
            let number = span.start_time_unix_nano;
            *self.spans.entry(number).or_default() += 1;
        }
        for record in kept.logs.iter().flat_map(records) {
            *self.records.entry(record.time_unix_nano).or_default() += 1;
        }
        engine.sent(kept.bytes);
    }
}

fn trace_id(trace: u8) -> Vec<u8> {
    // Sampling looks at the last seven bytes, so they are spread out.
    let spread = u128::from(trace).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
    spread.to_be_bytes().to_vec()
}

fn resource() -> Option<Resource> {
    Some(Resource {
        attributes: vec![KeyValue {
            key: "service.name".into(),
            value: Some(AnyValue {
                value: Some(Value::StringValue("shop".into())),
            }),
            ..Default::default()
        }],
        ..Default::default()
    })
}

async fn run(steps: Vec<Step>) -> Result<(), TestCaseError> {
    let config = Config {
        wait: WAIT,
        pending_bytes: 64 << 20,
        history_bytes: 64 << 20,
    };
    let first = Version {
        version: 1,
        set: set(
            Baseline {
                traces: 50.0,
                logs: 50.0,
            },
            None,
        ),
    };
    let (engine, mut kept) = Engine::start(config, first);
    let mut out = Out::default();
    let mut number = 0;
    let mut spans_of: BTreeMap<u8, Vec<u64>> = BTreeMap::new();
    let mut records_of: BTreeMap<u8, Vec<u64>> = BTreeMap::new();
    // Their records waited so long for a span that they were decided on their own.
    let mut gave_up: BTreeSet<u8> = BTreeSet::new();
    let everything = Step::Apply {
        baseline: Baseline {
            traces: 100.0,
            logs: 100.0,
        },
        policy: None,
    };
    let decide = Step::Decide {
        with_only_logs: true,
    };
    let last = [decide, everything, Step::LookBack];
    let whole = steps.len();
    for (index, step) in steps.into_iter().chain(last).enumerate() {
        match step {
            Step::Spans(traces, error) => {
                let mut group = ScopeSpans::default();
                for trace in traces {
                    number += 1;
                    spans_of.entry(trace).or_default().push(number);
                    group.spans.push(Span {
                        trace_id: trace_id(trace),
                        span_id: number.to_be_bytes().to_vec(),
                        start_time_unix_nano: number,
                        status: error.then(|| Status {
                            code: 2,
                            ..Default::default()
                        }),
                        ..Default::default()
                    });
                }
                let request = ExportTraceServiceRequest {
                    resource_spans: vec![ResourceSpans {
                        resource: resource(),
                        scope_spans: vec![group],
                        ..Default::default()
                    }],
                };
                prop_assert!(engine.accept_spans(request).is_ok());
            }
            Step::Logs(traces, severity_number) => {
                let mut group = ScopeLogs::default();
                for trace in traces {
                    number += 1;
                    records_of.entry(trace).or_default().push(number);
                    group.log_records.push(LogRecord {
                        trace_id: if trace == 0 { vec![] } else { trace_id(trace) },
                        time_unix_nano: number,
                        severity_number,
                        ..Default::default()
                    });
                }
                let request = ExportLogsServiceRequest {
                    resource_logs: vec![ResourceLogs {
                        resource: resource(),
                        scope_logs: vec![group],
                        ..Default::default()
                    }],
                };
                prop_assert!(engine.accept_logs(request).is_ok());
            }
            Step::Decide { with_only_logs } => {
                let waited = if with_only_logs { 10 } else { 2 };
                engine.decide_due(Instant::now() + waited * WAIT);
                if with_only_logs {
                    let alone = records_of.keys().filter(|id| !spans_of.contains_key(id));
                    gave_up.extend(alone);
                }
            }
            Step::Apply { baseline, policy } => engine.apply(Version {
                version: index as u64 + 2,
                set: set(baseline, policy),
            }),
            Step::LookBack => _ = engine.clone().look_back().await,
        }
        while let Ok(kept) = kept.try_recv() {
            out.add(&engine, kept);
        }
        for count in out.spans.values().chain(out.records.values()) {
            prop_assert_eq!(*count, 1, "sent twice");
        }
        if index == whole {
            // Everything is decided now.
            for (trace, numbers) in &spans_of {
                let kept = numbers.iter().filter(|n| out.spans.contains_key(n)).count();
                let all = numbers.len();
                prop_assert!(kept == 0 || kept == all, "{kept} of {all} spans of {trace}");
                let logs = records_of.get(trace).map_or(&[][..], Vec::as_slice);
                if kept > 0 && !gave_up.contains(trace) {
                    let missing = logs.iter().find(|n| !out.records.contains_key(n));
                    prop_assert_eq!(missing, None, "a record of the kept trace {}", trace);
                }
            }
        }
    }
    let sent: usize = spans_of
        .values()
        .chain(records_of.values())
        .map(Vec::len)
        .sum();
    prop_assert_eq!(
        out.spans.len() + out.records.len(),
        sent,
        "something is lost"
    );
    prop_assert_eq!(engine.held(), 0, "memory that is not given back");
    Ok(())
}

fn set(baseline: Baseline, policy: Option<(bool, f64)>) -> PolicySet {
    let policy = policy.map(|(error, keep)| {
        let json = match error {
            true => serde_json::json!({
                "owner": "test", "match": { "error": true }, "samplingPercentage": keep,
            }),
            false => serde_json::json!({
                "owner": "test", "decides": "logs", "match": { "minSeverity": "error" }, "samplingPercentage": keep,
            }),
        };
        let policy: Policy = serde_json::from_value(json).unwrap();
        ("policy".to_owned(), policy)
    });
    PolicySet {
        baseline,
        policies: policy.into_iter().collect(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, ..Default::default() })]

    #[test]
    fn nothing_is_lost_or_sent_twice(steps in proptest::collection::vec(step(), 1..40)) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(run(steps))?;
    }
}
