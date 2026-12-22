//! Looks back in a Tempo that holds every trace for a while, and forwards what a new policy
//! would have kept.
//!
//! Tempo finds the candidates, and the policy itself decides about each whole trace. So the
//! result is the same as for a trace that comes in now.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{StreamExt, stream};
use opentelemetry_proto::tonic::trace::v1::ResourceSpans;
use prost::Message;
use serde::{Deserialize, Serialize};
use ureq::Agent;
use ureq::http::StatusCode;

use crate::engine::Engine;
use crate::policy::{Decides, Match, Policy, is_sampled, now};

/// Where to look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Tempo {
    /// The HTTP address of its query frontend, such as `http://tempo:3200`.
    #[cfg_attr(feature = "schema", schemars(regex(pattern = r#"^http://[^\s"]+$"#)))]
    pub url: String,
    /// The tenant that holds everything.
    pub tenant: Option<String>,
    /// How far to look back, in hours. It should be what the tenant retains.
    #[serde(default = "a_day")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1)))]
    pub hours: u32,
    /// The most traces that one policy brings back. The newest come first.
    #[serde(default = "most")]
    pub max_traces: u32,
}

fn a_day() -> u32 {
    24
}
fn most() -> u32 {
    10_000
}

/// What the control plane asks of one engine.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub policy: Policy,
    pub tempo: Tempo,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// Traces that were found and forwarded. Some may have been kept before.
    pub traces: u64,
    pub done: bool,
    /// Why it stopped before it went through everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Traces that one search may return. When there are more, the time is cut in halves.
const PAGE: usize = 1000;
const FIRST_WINDOW: u64 = 600;
const LONGEST_WINDOW: u64 = 2 * 3600;
/// Traces that are fetched at the same time.
const FETCHES: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(30);
/// Tempo refuses traces that are larger than 5 MB, unless configured otherwise.
const LARGEST_REPLY: u64 = 256 << 20;
/// Pauses before each new attempt.
const RETRIES: [u64; 5] = [1, 2, 4, 8, 16];

/// Runs until everything is found, and tells how far it is. It stops early once the policy
/// is no longer in force.
pub async fn look_back(engine: Arc<Engine>, job: Job, progress: Arc<Mutex<Progress>>) {
    let result = search(&engine, &job, &progress).await;
    let mut progress = progress.lock().unwrap();
    progress.done = true;
    progress.problem = result.err();
    tracing::info!(id = job.id, progress = ?*progress, "Looked back in Tempo");
}

async fn search(engine: &Engine, job: &Job, progress: &Mutex<Progress>) -> Result<(), String> {
    let Job { id, policy, tempo } = job;
    let query = query(policy)?;
    let client = &Client::new(tempo);
    let mut end = now() + 1;
    let first = end.saturating_sub(u64::from(tempo.hours) * 3600);
    let mut window = FIRST_WINDOW;
    // A trace that is on the edge of two windows is found in both.
    let mut seen = HashSet::new();
    let mut missed_some = false;
    while end > first {
        if engine.current.load().set.policies.get(id) != Some(policy) || policy.is_over(now()) {
            return Err("it ended first".into());
        }
        let start = end.saturating_sub(window).max(first);
        let found = find(client, &query, start, end).await?;
        if found.len() >= PAGE && end - start > 1 {
            window = (end - start) / 2;
            continue;
        }
        missed_some |= found.len() >= PAGE;
        let new: Vec<_> = found
            .into_iter()
            .filter(|id| {
                is_sampled(id, policy.sampling_percentage)
                    && !engine.has_kept(id)
                    && seen.insert(*id)
            })
            .collect();
        let is_sparse = new.len() < PAGE / 4;
        let mut traces = stream::iter(new)
            .map(|id| fetch(client, id))
            .buffer_unordered(FETCHES);
        while let Some(trace) = traces.next().await {
            let trace = trace?;
            while engine.is_full() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if progress.lock().unwrap().traces >= u64::from(tempo.max_traces) {
                return Err(format!(
                    "there are more than {} traces, and these are the newest",
                    tempo.max_traces
                ));
            }
            if engine.bring_back(trace, policy) {
                progress.lock().unwrap().traces += 1;
            }
        }
        end = start;
        if is_sparse {
            window = (window * 2).min(LONGEST_WINDOW);
        }
    }
    match missed_some {
        true => Err(format!(
            "more than {PAGE} traces matched in some seconds, and it took that many of each"
        )),
        false => Ok(()),
    }
}

async fn find(client: &Client, query: &str, start: u64, end: u64) -> Result<Vec<[u8; 16]>, String> {
    #[derive(Deserialize)]
    struct Found {
        #[serde(default)]
        traces: Vec<Trace>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Trace {
        #[serde(rename = "traceID")]
        id: String,
    }
    let parameters = [
        ("q", query.to_owned()),
        ("limit", PAGE.to_string()),
        ("spss", "1".to_owned()),
        ("start", start.to_string()),
        ("end", end.to_string()),
    ];
    let reply = client.get("search", "application/json", &parameters);
    let reply = reply.await?.ok_or("there is no Tempo at its address")?;
    let found: Found = serde_json::from_slice(&reply)
        .map_err(|error| format!("Tempo gave an unknown answer: {error}"))?;
    // It leaves out zeros at the start.
    let id = |trace: Trace| {
        u128::from_str_radix(&trace.id, 16)
            .map(u128::to_be_bytes)
            .ok()
    };
    Ok(found.traces.into_iter().filter_map(id).collect())
}

async fn fetch(client: &Client, id: [u8; 16]) -> Result<Vec<ResourceSpans>, String> {
    #[derive(Message)]
    struct Reply {
        #[prost(message, optional, tag = "1")]
        trace: Option<Trace>,
    }
    #[derive(Message)]
    struct Trace {
        #[prost(message, repeated, tag = "1")]
        resource_spans: Vec<ResourceSpans>,
    }
    let path = format!("v2/traces/{:032x}", u128::from_be_bytes(id));
    let reply = client.get(&path, "application/protobuf", &[]);
    // It may have been deleted since the search.
    let reply = reply.await?.unwrap_or_default();
    let reply =
        Reply::decode(&*reply).map_err(|error| format!("Tempo gave an unknown answer: {error}"))?;
    Ok(reply.trace.unwrap_or_default().resource_spans)
}

/// Speaks plain HTTP. It is not `reqwest`, because that has TLS in the OTel Arrow engine, and
/// then doesn't start on an image without certificates.
struct Client {
    agent: Agent,
    tempo: Tempo,
}

impl Client {
    fn new(tempo: &Tempo) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // Tempo is close by, and not behind a proxy that is meant for the internet.
            .proxy(None)
            .build()
            .new_agent();
        Self {
            agent,
            tempo: tempo.clone(),
        }
    }

    /// Tries again when Tempo is away or busy. `None` stands for what doesn't exist.
    async fn get(
        &self,
        path: &str,
        accept: &'static str,
        parameters: &[(&str, String)],
    ) -> Result<Option<Vec<u8>>, String> {
        let url = format!("{}/api/{path}", self.tempo.url.trim_end_matches('/'));
        let mut pauses = RETRIES.iter();
        loop {
            let mut request = self.agent.get(&url).header("accept", accept);
            if let Some(tenant) = &self.tempo.tenant {
                request = request.header("x-scope-orgid", tenant);
            }
            for (name, value) in parameters {
                request = request.query(name, value);
            }
            let reply = tokio::task::spawn_blocking(|| {
                let mut reply = request.call()?;
                let status = reply.status();
                let body = reply.body_mut().with_config().limit(LARGEST_REPLY);
                Ok::<_, ureq::Error>((status, body.read_to_vec()?))
            });
            let error = match reply.await.map_err(|error| error.to_string())? {
                Ok((status, body)) if status.is_success() => return Ok(Some(body)),
                Ok((StatusCode::NOT_FOUND, _)) => return Ok(None),
                Ok((status, body)) => {
                    let text = String::from_utf8_lossy(&body);
                    let error = format!("Tempo answered {status}: {:.200}", text.trim());
                    if !status.is_server_error() && status != StatusCode::TOO_MANY_REQUESTS {
                        return Err(error);
                    }
                    error
                }
                Err(error) => format!("Tempo does not answer: {error}"),
            };
            let Some(pause) = pauses.next() else {
                return Err(error);
            };
            tracing::warn!(error, "Tries again");
            tokio::time::sleep(Duration::from_secs(*pause)).await;
        }
    }
}

/// The TraceQL for all that a policy could match. It may find more, but never less.
fn query(policy: &Policy) -> Result<String, String> {
    let Match {
        service,
        attributes,
        span_name,
        error,
        min_duration_ms,
        min_severity,
        body_contains,
    } = &policy.r#match;
    if policy.decides == Decides::Logs || min_severity.is_some() || body_contains.is_some() {
        return Err("Tempo holds no log records".into());
    }
    let mut conditions = Vec::new();
    if let Some(service) = service {
        conditions.push(format!("resource.service.name = {}", quoted(service)));
    }
    if let Some(name) = span_name {
        conditions.push(format!("name = {}", quoted(name)));
    }
    if let Some(error) = error {
        let operator = if *error { "=" } else { "!=" };
        conditions.push(format!("status {operator} error"));
    }
    if let Some(duration) = min_duration_ms {
        conditions.push(format!("trace:duration >= {duration}ms"));
    }
    for (key, value) in attributes {
        // Policies compare text, and TraceQL compares values of the same type only.
        let name = format!("span.{}", quoted(key));
        let mut same = format!("{name} = {}", quoted(value));
        if value.parse::<f64>().is_ok_and(f64::is_finite) || matches!(&**value, "true" | "false") {
            same = format!("({same} || {name} = {value})");
        }
        conditions.push(same);
    }
    Ok(format!("{{ {} }}", conditions.join(" && ")))
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn query_for(matches: serde_json::Value) -> Result<String, String> {
        let policy = json!({ "owner": "test", "match": matches, "samplingPercentage": 100 });
        query(&serde_json::from_value(policy).unwrap())
    }

    #[test]
    fn a_policy_becomes_traceql() {
        let all = json!({ "service": "shop", "spanName": "GET /", "error": true,
            "minDurationMs": 200, "attributes": { "customer.id": "42", "sku": "a\"b" } });
        assert_eq!(
            query_for(all).unwrap(),
            "{ resource.service.name = \"shop\" && name = \"GET /\" && status = error \
             && trace:duration >= 200ms \
             && (span.\"customer.id\" = \"42\" || span.\"customer.id\" = 42) \
             && span.\"sku\" = \"a\\\"b\" }"
        );
        assert!(query_for(json!({ "bodyContains": "x" })).is_err());
    }
}
