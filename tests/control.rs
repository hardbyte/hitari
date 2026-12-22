//! Runs two engines and the policy service as real processes, under steady traffic.
//!
//! `ENGINE=arrow` runs the same tests on the OTel Arrow engine, from `ARROW_ENGINE`.

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use hitari::load::{Sent, Sink, generate};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span, TracesData};
use serde_json::{Value, json};

const RATE: u64 = 200;
/// One trace in 100 has an error, and one is for customer 42.
const PER_SECOND: u64 = RATE / 100;

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct EngineProcess {
    otlp: u16,
    api: u16,
    index: usize,
    process: Option<Process>,
}

struct Lab {
    sink: Sink,
    sink_port: u16,
    engines: Vec<EngineProcess>,
    policies: String,
    client: reqwest::Client,
    directory: PathBuf,
    _service: Process,
}

impl Lab {
    async fn start(name: &str) -> Self {
        Self::with_logs(name, 100).await
    }

    /// `logs` is the percentage of log records to keep at first.
    async fn with_logs(name: &str, logs: u32) -> Self {
        Self::with(name, logs, None).await
    }

    /// `tempo` says where to look back.
    async fn with(name: &str, logs: u32, tempo: Option<Value>) -> Self {
        let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let sink = Sink::default();
        let sink_port = free_port();
        tokio::spawn(sink.clone().serve(([127, 0, 0, 1], sink_port).into()));
        let engines: Vec<_> = (0..2)
            .map(|index| EngineProcess {
                otlp: free_port(),
                api: free_port(),
                index,
                process: None,
            })
            .collect();
        let addresses: Vec<_> = engines
            .iter()
            .map(|engine| format!("127.0.0.1:{}", engine.api))
            .collect();
        let port = free_port();
        let service = Command::new(env!("CARGO_BIN_EXE_hitari-policy-service"))
            .env("API", format!("127.0.0.1:{port}"))
            .env("ENGINES", addresses.join(","))
            .env("CANARY_SECONDS", "4")
            .env("BASELINE_LOGS", logs.to_string())
            .env("POLICY_FILE", directory.join("policies.json"))
            .envs(tempo.map(|tempo| ("LOOK_BACK_TEMPO", tempo.to_string())))
            .spawn()
            .unwrap();
        let mut lab = Self {
            sink,
            sink_port,
            engines,
            policies: format!("http://127.0.0.1:{port}"),
            client: reqwest::Client::new(),
            directory,
            _service: Process(service),
        };
        lab.start_engine(0);
        lab.start_engine(1);
        lab.until(|current| engines_on(current, 1) == 2).await;
        lab
    }

    fn start_engine(&mut self, index: usize) {
        let engine = &mut self.engines[index];
        let mut command = if std::env::var("ENGINE").is_ok_and(|engine| engine == "arrow") {
            let config = include_str!("../config/arrow-engine.yaml")
                .replace("0.0.0.0:4317", &format!("127.0.0.1:{}", engine.otlp))
                .replace("backend:4317", &format!("127.0.0.1:{}", self.sink_port));
            let file = self.directory.join(format!("engine-{}.yaml", engine.index));
            std::fs::write(&file, config).unwrap();
            let mut command = Command::new(std::env::var("ARROW_ENGINE").unwrap());
            command.arg(file);
            command
        } else {
            Command::new(env!("CARGO_BIN_EXE_hitari-engine"))
        };
        let file = format!("engine-{}.json", engine.index);
        command
            .env("LISTEN", format!("127.0.0.1:{}", engine.otlp))
            .env("API", format!("127.0.0.1:{}", engine.api))
            .env("FORWARD_TO", format!("http://127.0.0.1:{}", self.sink_port))
            .env("DECISION_WAIT_MS", "1000")
            .env("POLICY_FILE", self.directory.join(file));
        engine.process = Some(Process(command.spawn().unwrap()));
    }

    fn traffic(&self, seconds: u64) -> tokio::task::JoinHandle<Sent> {
        let targets: Vec<_> = self
            .engines
            .iter()
            .map(|engine| format!("http://127.0.0.1:{}", engine.otlp))
            .collect();
        tokio::spawn(async move { generate(&targets, RATE, seconds).await.unwrap() })
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let method = method.parse().unwrap();
        let request = self
            .client
            .request(method, format!("{}{path}", self.policies));
        let reply = request.json(&body).send().await.unwrap();
        (
            reply.status().as_u16(),
            reply.json().await.unwrap_or_default(),
        )
    }

    /// Waits until `/policies` fits.
    async fn until(&self, fits: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let reply = self
                .client
                .get(format!("{}/policies", self.policies))
                .send()
                .await;
            if let Ok(reply) = reply {
                let current = reply.json().await.unwrap();
                if fits(&current) {
                    return current;
                }
                assert!(Instant::now() < deadline, "still {current:#}");
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The outcome of a version, once it left the canary.
    async fn outcome(&self, version: u64) -> Value {
        self.until(|current| current["canaryVersion"].is_null())
            .await;
        let (_, versions) = self.send("GET", "/versions", Value::Null).await;
        let mut versions = versions.as_array().unwrap().iter();
        versions
            .find(|entry| entry["version"] == version)
            .unwrap()
            .clone()
    }
}

fn engines_on(current: &Value, version: u64) -> usize {
    let engines = current["engines"].as_object().unwrap().values();
    engines
        .filter(|engine| engine["version"] == version)
        .count()
}

fn errors() -> Value {
    json!({"owner": "test", "reason": "errors", "match": {"error": true}, "samplingPercentage": 100})
}

fn customer() -> Value {
    let condition = json!({"attributes": {"customer.id": "42"}});
    json!({"owner": "test", "reason": "slow orders", "match": condition, "samplingPercentage": 100})
}

#[tokio::test]
async fn a_change_goes_through_a_canary_and_reaches_back() {
    let lab = Lab::start("canary").await;
    let traffic = lab.traffic(16);
    tokio::time::sleep(Duration::from_secs(4)).await;

    let (status, changed) = lab
        .send("PUT", "/policies/customer-42?lookBack=true", customer())
        .await;
    assert_eq!((status, &changed["outcome"]), (200, &json!("canary")));
    assert!(
        changed["preview"]["byPolicy"]["customer-42"].as_u64() > Some(0),
        "{changed}"
    );
    let current = lab.until(|current| engines_on(current, 2) == 1).await;
    assert_eq!(
        engines_on(&current, 1),
        1,
        "the other engine waits for the canary"
    );
    let (status, _) = lab.send("PUT", "/policies/errors", errors()).await;
    assert_eq!(status, 409, "one change at a time");

    assert_eq!(lab.outcome(2).await["outcome"], "applied");
    lab.until(|current| engines_on(current, 2) == 2).await;
    let sent = traffic.await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let arrived = lab.sink.arrived();
    assert_eq!(sent.lost_batches, 0);
    assert_eq!(arrived.incomplete, 0, "{arrived:?}");
    assert_eq!(
        arrived.customer,
        16 * PER_SECOND,
        "also those from before the change"
    );
    assert!(arrived.plain < 16 * RATE / 5, "{arrived:?}");
}

/// Stands in for Tempo. Each trace is an ID with the second it is from.
struct FakeTempo {
    traces: Vec<([u8; 16], u64)>,
    searches: AtomicU64,
}

impl FakeTempo {
    async fn search(
        State(tempo): State<Arc<Self>>,
        headers: HeaderMap,
        Query(query): Query<HashMap<String, String>>,
    ) -> Result<Json<Value>, StatusCode> {
        assert_eq!(headers["x-scope-orgid"], "recent");
        assert_eq!(
            query["q"],
            r#"{ (span."customer.id" = "42" || span."customer.id" = 42) }"#
        );
        if tempo.searches.fetch_add(1, Relaxed) == 0 {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let number = |name: &str| query[name].parse::<u64>().unwrap();
        let (start, end) = (number("start"), number("end"));
        let found = tempo
            .traces
            .iter()
            .filter(|(_, at)| (start..=end).contains(at))
            .take(number("limit") as usize)
            .map(|(id, _)| json!({ "traceID": format!("{:x}", u128::from_be_bytes(*id)) }));
        Ok(Json(json!({ "traces": found.collect::<Vec<_>>() })))
    }

    /// Those whose second byte is 1 turn out to be of another customer.
    async fn trace(Path(id): Path<String>) -> Vec<u8> {
        assert_eq!(id.len(), 32);
        let id = u128::from_str_radix(&id, 16).unwrap().to_be_bytes();
        let customer = AnyValue {
            value: Some(any_value::Value::IntValue(if id[1] == 1 { 7 } else { 42 })),
        };
        let spans = (1..=10_u64).map(|index| Span {
            trace_id: id.to_vec(),
            span_id: index.to_be_bytes().to_vec(),
            attributes: vec![KeyValue {
                key: "customer.id".into(),
                value: Some(customer.clone()),
                ..Default::default()
            }],
            ..Default::default()
        });
        let trace = TracesData {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans: spans.collect(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        // The trace is the first field of the reply.
        let mut reply = Vec::new();
        prost::encoding::message::encode(1, &trace, &mut reply);
        reply
    }

    async fn start(traces: Vec<([u8; 16], u64)>) -> String {
        let app = Router::new()
            .route("/api/search", get(Self::search))
            .route("/api/v2/traces/{id}", get(Self::trace))
            .with_state(Arc::new(Self {
                traces,
                searches: AtomicU64::new(0),
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, app).await });
        url
    }
}

/// Waits for the look-back of version 2 to end, and returns what it says.
async fn looked_back(lab: &Lab) -> Value {
    let progress = |current: &Value| {
        let engines = current["engines"].as_object().unwrap().values();
        let told: Vec<_> = engines
            .map(|engine| engine["lookBacks"]["2"].clone())
            .filter(|progress| !progress.is_null())
            .collect();
        assert!(told.len() < 2, "two engines do the same: {told:?}");
        told.first().cloned().unwrap_or_default()
    };
    progress(&lab.until(|current| progress(current)["done"] == true).await)
}

/// IDs that the sink takes for traces of customer 42.
fn old_traces(count: u32, other: bool, at: u64) -> impl Iterator<Item = ([u8; 16], u64)> {
    (0..count).map(move |number| {
        let mut id = [0; 16];
        (id[0], id[1]) = (3, u8::from(other));
        id[2..5].copy_from_slice(&(at as u32).to_be_bytes()[1..]);
        id[6..10].copy_from_slice(&number.to_be_bytes());
        (id, at + u64::from(number) % 10)
    })
}

#[tokio::test]
async fn a_look_back_in_tempo_brings_back_all_that_matches() {
    let now = hitari::policy::now();
    // More at once than a search returns, three hours ago.
    let mut traces: Vec<_> = old_traces(2500, false, now - 3 * 3600).collect();
    traces.extend(old_traces(20, true, now - 3600));
    traces.extend(old_traces(30, false, now - 23 * 3600));
    traces.extend(old_traces(40, false, now - 26 * 3600));
    let tempo = json!({"url": FakeTempo::start(traces).await, "tenant": "recent"});
    let lab = Lab::with("tempo", 100, Some(tempo)).await;
    let (status, changed) = lab
        .send("PUT", "/policies/slow?lookBack=true&now=true", customer())
        .await;
    assert_eq!(status, 200, "{changed}");
    let progress = looked_back(&lab).await;
    assert_eq!(progress, json!({"traces": 2530, "done": true}));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let arrived = lab.sink.arrived();
    // Tempo has no log records to go with them.
    assert_eq!(arrived.incomplete, 2530, "{arrived:?}");
    assert_eq!(arrived.repeated, 0, "{arrived:?}");
}

#[tokio::test]
async fn a_look_back_in_tempo_has_a_limit_and_starts_with_the_newest() {
    let now = hitari::policy::now();
    let mut traces: Vec<_> = old_traces(300, false, now - 3600).collect();
    traces.extend(old_traces(300, false, now - 7200));
    let url = FakeTempo::start(traces).await;
    let tempo = json!({"url": url, "tenant": "recent", "maxTraces": 350});
    let lab = Lab::with("tempo-limit", 100, Some(tempo)).await;
    let (status, changed) = lab
        .send("PUT", "/policies/slow?lookBack=true&now=true", customer())
        .await;
    assert_eq!(status, 200, "{changed}");
    let progress = looked_back(&lab).await;
    assert_eq!(progress["traces"], 350);
    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains("more than 350 traces"), "{problem}");
}

#[tokio::test]
async fn services_hear_about_a_level_once_its_trial_is_over() {
    let lab = Lab::start("levels").await;
    let traffic = lab.traffic(10);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let raised = async || {
        let mut answers = Vec::new();
        for engine in &lab.engines {
            let url = format!(
                "http://127.0.0.1:{}/levels?service=shop&instance=a",
                engine.api
            );
            let reply = lab.client.get(url).send().await.unwrap();
            answers.push(reply.json::<Value>().await.unwrap());
        }
        answers
    };
    let end = hitari::policy::now() + 600;
    let boost = json!({"owner": "test", "match": {"service": "shop", "error": true}, "samplingPercentage": 100,
        "boost": true, "level": "debug", "targets": ["shop::prices"], "expiresAt": end});
    let (status, changed) = lab.send("PUT", "/policies/loud", boost).await;
    assert_eq!(status, 200, "{changed}");
    lab.until(|current| engines_on(current, 2) == 1).await;
    assert_eq!(raised().await, [json!([]), json!([])]);

    lab.until(|current| engines_on(current, 2) == 2).await;
    let one = json!([{"level": "debug", "targets": ["shop::prices"], "expiresAt": end}]);
    assert_eq!(raised().await, [one.clone(), one]);
    let current = lab
        .until(|current| {
            let engines = current["engines"].as_object().unwrap();
            engines
                .values()
                .all(|engine| !engine["raised"]["shop"].is_null())
        })
        .await;
    for engine in current["engines"].as_object().unwrap().values() {
        assert_eq!(engine["raised"], json!({"shop": {"a": 2}}));
    }
    traffic.await.unwrap();
}

#[tokio::test]
async fn wrong_and_excessive_changes_are_refused() {
    let lab = Lab::start("refused").await;
    lab.traffic(3).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;

    let typo = json!({"owner": "test", "match": {"errr": true}, "samplingPercentage": 100});
    assert_eq!(lab.send("PUT", "/policies/x", typo).await.0, 422);
    let all = json!({"owner": "test", "match": {}, "samplingPercentage": 100});
    assert_eq!(lab.send("PUT", "/policies/x", all).await.0, 422);
    let (status, refusal) = lab.send("PUT", "/baseline/traces/90", Value::Null).await;
    assert_eq!(status, 409, "{refusal}");
    assert_eq!(lab.send("DELETE", "/policies/x", Value::Null).await.0, 404);
    assert_eq!(engines_on(&lab.until(|_| true).await, 1), 2);
}

#[tokio::test]
async fn a_trial_moves_on_when_the_canary_dies_and_a_new_engine_catches_up() {
    let mut lab = Lab::start("dies").await;
    let traffic = lab.traffic(14);
    let (status, _) = lab.send("PUT", "/policies/errors?now=true", errors()).await;
    assert_eq!(status, 200);
    lab.until(|current| engines_on(current, 2) == 2).await;

    lab.send("PUT", "/policies/customer-42", customer()).await;
    let current = lab.until(|current| engines_on(current, 3) == 1).await;
    let canary = lab
        .engines
        .iter()
        .position(|engine| current["engines"][format!("127.0.0.1:{}", engine.api)]["version"] == 3);
    let canary = canary.unwrap();
    lab.engines[canary].process = None;
    // The trial starts again on the other engine, since a crash can have any cause.
    let entry = lab.outcome(3).await;
    assert_eq!(entry["outcome"], "applied", "{entry}");

    lab.start_engine(canary);
    lab.until(|current| engines_on(current, 3) == 2).await;
    assert_eq!(
        traffic.await.unwrap().lost_batches,
        0,
        "the senders retried"
    );
}

#[tokio::test]
async fn a_change_that_keeps_too_much_is_rolled_back_and_versions_can_be_restored() {
    let lab = Lab::start("too-much").await;
    // Without earlier traffic, the preview has nothing to object to.
    let (status, _) = lab.send("PUT", "/baseline/traces/90", Value::Null).await;
    assert_eq!(status, 200);
    let traffic = lab.traffic(8);
    let entry = lab.outcome(2).await;
    assert_eq!(entry["outcome"], "rolledBack", "{entry}");
    assert!(
        entry["reason"].as_str().unwrap().contains("over the limit"),
        "{entry}"
    );
    lab.until(|current| engines_on(current, 1) == 2).await;

    assert_eq!(
        lab.send("PUT", "/policies/errors?now=true", errors())
            .await
            .0,
        200
    );
    let (status, restored) = lab.send("POST", "/versions/1/restore", Value::Null).await;
    assert_eq!((status, &restored["version"]), (200, &json!(4)));
    let current = lab.until(|current| engines_on(current, 4) == 2).await;
    assert_eq!(current["set"]["policies"], json!({}));
    traffic.await.unwrap();
}

#[tokio::test]
async fn a_kept_trace_keeps_its_logs_and_an_error_record_keeps_its_trace() {
    let lab = Lab::with_logs("with-logs", 0).await;
    let traffic = lab.traffic(10);
    tokio::time::sleep(Duration::from_secs(4)).await;

    let on_error = json!({
        "owner": "test", "match": {"service": "shop", "minSeverity": "error"}, "samplingPercentage": 100,
    });
    let path = "/policies/error-logs?now=true&lookBack=true";
    let (status, changed) = lab.send("PUT", path, on_error).await;
    assert_eq!(status, 200, "{changed}");
    assert!(
        changed["preview"]["wouldKeepLogs"].as_u64() > Some(0),
        "{changed}"
    );

    traffic.await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let arrived = lab.sink.arrived();
    assert_eq!(arrived.incomplete, 0, "{arrived:?}");
    assert_eq!(arrived.errors, 10 * PER_SECOND, "{arrived:?}");
    assert_eq!(arrived.plain_logs, 3 * arrived.plain, "{arrived:?}");
    assert_eq!(arrived.loose_logs, 0, "{arrived:?}");
}

#[tokio::test]
async fn log_policies_drop_noise_and_reach_back() {
    let lab = Lab::start("log-policies").await;
    let heartbeat = |keep| {
        json!({
            "owner": "test", "decides": "logs", "match": {"bodyContains": "heartbeat"},
            "samplingPercentage": keep,
        })
    };
    let change = async |keep, options: &str| {
        let path = format!("/policies/heartbeat?now=true{options}");
        let (status, changed) = lab.send("PUT", &path, heartbeat(keep)).await;
        assert_eq!(status, 200, "{changed}");
        let version = changed["version"].as_u64().unwrap();
        lab.until(|current| engines_on(current, version) == 2).await;
    };
    change(0, "").await;
    let sent = lab.traffic(4).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let arrived = lab.sink.arrived();
    assert_eq!(arrived.loose_logs, 0, "{arrived:?}");
    // The other log records do not depend on whether their trace is kept.
    let plain = sent.traces - 2 * 4 * PER_SECOND;
    assert_eq!(arrived.plain_logs, 3 * plain, "{arrived:?}");

    change(100, "&lookBack=true&force=true").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(lab.sink.arrived().loose_logs, sent.traces / 10);
}
