//! `kubectl hitari ui`: a page on this machine that does what the other commands do. It acts as
//! whoever started it, with their own rights, so the cluster needs nothing more.

use std::net::Ipv4Addr;
use std::sync::Arc;

use anyhow::Context as _;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use hitari_control::crd::{TelemetryOverride, TelemetryOverridePolicy, TelemetryOverrideSpec};
use hitari_control::expression::condition;
use hitari_core::Levels;
use kube::api::ListParams;
use kube::{Api, Client, ResourceExt};
use serde::Deserialize;
use serde_json::{Value, json};

const PAGE: &str = include_str!("page.html");
/// It answers instead of a cluster.
const DEMO: &str = include_str!("demo.js");

#[derive(clap::Args)]
pub struct Options {
    /// Where to serve the page, on this machine only.
    #[arg(long, default_value_t = 8377)]
    port: u16,
    /// Show made-up services instead of a cluster.
    #[arg(long)]
    demo: bool,
}

struct Ui {
    client: Client,
    user: String,
    place: crate::Place,
    /// Other people and programs on this machine, and other pages in the browser, can reach the
    /// port too. Only who has this may act as the user.
    token: String,
}

fn random() -> anyhow::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).context("no random numbers")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The page itself has no secrets. The nonce keeps any other script from running in it.
fn page(demo: bool) -> anyhow::Result<Response> {
    let nonce = random()?;
    let demo = if demo { DEMO } else { "" };
    let page = PAGE.replace("/*demo*/", demo).replace("{nonce}", &nonce);
    let policy = format!(
        "default-src 'none'; connect-src 'self'; img-src data:; style-src 'nonce-{nonce}'; \
         script-src 'nonce-{nonce}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8".to_owned()),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::CACHE_CONTROL, "no-store".to_owned()),
    ];
    Ok((headers, page).into_response())
}

async fn show(demo: bool) -> Response {
    page(demo).unwrap_or_else(|error| {
        (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
    })
}

async fn listen(port: u16) -> anyhow::Result<tokio::net::TcpListener> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await;
    listener.with_context(|| format!("can't use port {port}, choose another with --port"))
}

/// Serves the page with made-up services, which needs no cluster.
pub async fn demo(options: &Options) -> anyhow::Result<()> {
    let listener = listen(options.port).await?;
    println!("Open http://{}/", listener.local_addr()?);
    let app = Router::new().route("/", get(async || show(true).await));
    Ok(axum::serve(listener, app).await?)
}

pub fn is_demo(options: &Options) -> bool {
    options.demo
}

pub async fn serve(client: Client, place: crate::Place, options: &Options) -> anyhow::Result<()> {
    let ui = Arc::new(Ui {
        user: crate::user(&client).await?,
        client,
        place,
        token: random()?,
    });
    let listener = listen(options.port).await?;
    println!("Open http://{}/#{}", listener.local_addr()?, ui.token);
    println!("It acts as {}. {}.", ui.user, ui.place);
    println!("Stop it with Ctrl+C.");
    Ok(axum::serve(listener, app(ui)).await?)
}

fn app(ui: Arc<Ui>) -> Router {
    let api = Router::new()
        .route("/me", get(me))
        // No namespace is called `-`.
        .route("/-/check", post(check))
        .route("/{namespace}", get(state))
        .route("/{namespace}/overrides", post(set))
        .route("/{namespace}/overrides/{name}", delete(end))
        .layer(middleware::from_fn_with_state(ui.clone(), only_with_token))
        .with_state(ui);
    Router::new()
        .route("/", get(async || show(false).await))
        .nest("/api", api)
}

async fn only_with_token(
    State(ui): State<Arc<Ui>>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    let sent = headers.get("x-hitari-token").map(|sent| sent.as_bytes());
    if sent != Some(ui.token.as_bytes()) {
        let why = "open the address that kubectl hitari ui printed last";
        return (StatusCode::UNAUTHORIZED, why).into_response();
    }
    next.run(request).await
}

/// What the API server said, in its own words.
struct Refused(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for Refused {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let code = match self.0.downcast_ref::<kube::Error>() {
            Some(kube::Error::Api(status)) => StatusCode::from_u16(status.code).ok(),
            _ => None,
        };
        let code = code.unwrap_or(StatusCode::BAD_GATEWAY);
        (code, crate::explain(&self.0)).into_response()
    }
}

type Answer = Result<Json<Value>, Refused>;

async fn me(State(ui): State<Arc<Ui>>) -> Json<Value> {
    // Only namespaces with a policy allow to set a level. Many people may not list them all.
    let policies: Api<TelemetryOverridePolicy> = Api::all(ui.client.clone());
    let policies = policies.list(&ListParams::default()).await;
    let mut namespaces: Vec<_> = policies
        .into_iter()
        .flatten()
        .filter_map(|policy| policy.namespace())
        .chain([ui.place.namespace.clone()])
        .collect();
    namespaces.sort();
    namespaces.dedup();
    Json(json!({
        "user": ui.user,
        "context": ui.place.context.as_deref().unwrap_or("this cluster"),
        "cluster": ui.place.cluster(),
        "namespace": ui.place.namespace,
        "namespaces": namespaces,
    }))
}

async fn state(State(ui): State<Arc<Ui>>, Path(namespace): Path<String>) -> Answer {
    let policies: Api<TelemetryOverridePolicy> = Api::namespaced(ui.client.clone(), &namespace);
    let overrides: Api<TelemetryOverride> = Api::namespaced(ui.client.clone(), &namespace);
    let all = ListParams::default();
    let (policies, overrides) = tokio::join!(policies.list(&all), overrides.list(&all));
    let overrides = overrides?;
    let policies = match policies {
        // Someone may be allowed to see the overrides only.
        Err(kube::Error::Api(status)) if status.code == 403 => None,
        policies => Some(policies?),
    };
    let policies = policies.map(|policies| {
        let shown = policies.into_iter().map(|policy| {
            let services = policy.status.clone().unwrap_or_default().services;
            json!({"name": policy.name_any(), "spec": policy.spec, "services": services})
        });
        shown.collect::<Vec<_>>()
    });
    let overrides = overrides.into_iter().map(|change| {
        json!({
            "name": change.name_any(),
            "created": change.creation_timestamp(),
            "spec": change.spec,
            "status": change.status.clone().unwrap_or_default(),
        })
    });
    Ok(Json(json!({
        "policies": policies,
        "overrides": overrides.collect::<Vec<_>>(),
    })))
}

async fn set(
    State(ui): State<Arc<Ui>>,
    Path(namespace): Path<String>,
    Json(mut spec): Json<TelemetryOverrideSpec>,
) -> Answer {
    spec.requested_by.clone_from(&ui.user);
    // It comes along when an earlier override is used again.
    spec.ended_by = None;
    let made = crate::create(&ui.client, &namespace, spec).await?;
    Ok(Json(json!({"name": made.name_any()})))
}

#[derive(Deserialize)]
struct Rule {
    logs: Option<String>,
    traces: Option<String>,
    when: Option<String>,
}

/// Says what is wrong with a rule before it is sent.
async fn check(Json(rule): Json<Rule>) -> Json<Value> {
    let levels = |name: &str, text: &Option<String>| {
        let levels = text.as_deref().map(str::parse::<Levels>).transpose();
        levels.map_err(|error| format!("{name}: {error}")).err()
    };
    let level = levels("logs", &rule.logs).or_else(|| levels("traces", &rule.traces));
    let when = rule.when.as_deref().map(condition).transpose();
    let when = when.map_err(|error| format!("when: {error}"));
    Json(json!({"error": level.or(when.err())}))
}

async fn end(State(ui): State<Arc<Ui>>, Path((namespace, name)): Path<(String, String)>) -> Answer {
    let overrides: Api<TelemetryOverride> = Api::namespaced(ui.client.clone(), &namespace);
    crate::end(&overrides, &name, &ui.user).await?;
    Ok(Json(json!({})))
}
