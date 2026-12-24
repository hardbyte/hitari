//! `kubectl hitari` makes, shows and ends overrides. It does nothing that `kubectl` can't do
//! with the same resources, but it waits for the service to confirm.

#[path = "../ui/mod.rs"]
mod ui;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use clap::{Parser, Subcommand};
use hitari_control::crd::{
    Phase, Reference, TelemetryOverride, TelemetryOverrideSpec, TelemetryOverrideStatus,
};
use hitari_control::overrides::{is_over, read};
use k8s_openapi::api::authentication::v1::SelfSubjectReview;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, ValidationDirective};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::Request;
use kube::{Api, Client, Config, Resource as _, ResourceExt};
use serde_json::json;

/// Sets the levels of a running service's logs and traces for a while, without a restart.
#[derive(Parser)]
#[command(name = "kubectl hitari", version)]
struct Cli {
    /// The namespace of the service. The one of the current context by default.
    #[arg(short, long, global = true)]
    namespace: Option<String>,
    /// The context of the kubeconfig to use. The current one by default.
    #[arg(long, global = true)]
    context: Option<String>,
    /// The kubeconfig to use. What `KUBECONFIG` names, or ~/.kube/config, by default.
    #[arg(long, global = true, value_name = "FILE")]
    kubeconfig: Option<PathBuf>,
    /// Act as this user, if you may.
    #[arg(long = "as", global = true)]
    impersonate: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set the levels of a service's logs, its traces or both, and wait until its instances confirm it.
    Set(Set),
    /// Show the overrides.
    List {
        /// In all namespaces.
        #[arg(short = 'A', long)]
        all_namespaces: bool,
        /// Those that are over too.
        #[arg(long)]
        ended: bool,
    },
    /// End an override early.
    End { name: String },
    /// Do all of this on a page in the browser, with your own rights in the cluster.
    Ui(ui::Options),
}

#[derive(clap::Args)]
struct Set {
    /// What the service calls itself.
    service: String,
    /// Why, for whoever finds it later. It may be left out.
    #[arg(short, long, default_value = "", hide_default_value = true)]
    reason: String,
    /// The level for logs to go to, up or down: trace, debug, info, warn, error or off. For some
    /// modules only, as in RUST_LOG: shop::prices=trace,sqlx=warn. This never changes traces.
    #[arg(short, long, value_name = "LEVELS", required_unless_present = "traces")]
    logs: Option<String>,
    /// The same for traces. This never changes logs.
    #[arg(short, long, value_name = "LEVELS")]
    traces: Option<String>,
    /// Only where this holds, in CEL, such as 'customer.id == "42" && !has(cache.hit)'.
    #[arg(short, long, value_name = "CEL")]
    when: Option<String>,
    /// How long, such as 20m. The policy has a default.
    #[arg(long = "for", value_name = "DURATION")]
    duration: Option<String>,
    /// The TelemetryOverridePolicy to use.
    #[arg(long, default_value = "default")]
    policy: String,
    /// How long to wait until every instance confirms it.
    #[arg(long, default_value = "30s", value_parser = humantime::parse_duration)]
    wait: Duration,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", explain(&error));
            ExitCode::FAILURE
        }
    }
}

/// The API server's own words say why it refuses something.
fn explain(error: &anyhow::Error) -> String {
    match error.downcast_ref::<kube::Error>() {
        Some(kube::Error::Api(status)) => {
            let text = &status.message;
            let is_old = ["unknown field", "reason: Required value"];
            if is_old.iter().any(|sign| text.contains(sign)) {
                format!(
                    "{text}\nThe resource definitions in the cluster are older than this command. \
                     Upgrade Hītari there, and its definitions first, as Helm leaves them as they are."
                )
            } else {
                text.clone()
            }
        }
        _ => format!("{error:#}"),
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    if let Command::Ui(options) = &cli.command
        && ui::is_demo(options)
    {
        return ui::demo(options).await;
    }
    let (mut config, context) = connect(cli.context, cli.kubeconfig.as_deref()).await?;
    config.auth_info.impersonate = cli.impersonate;
    let namespace = cli.namespace.unwrap_or(config.default_namespace.clone());
    let place = Place {
        context,
        kubeconfig: cli.kubeconfig,
        server: config.cluster_url.to_string(),
        namespace,
    };
    let namespace = place.namespace.clone();
    let client = Client::try_from(config)?;
    let overrides: Api<TelemetryOverride> = Api::namespaced(client.clone(), &namespace);
    match cli.command {
        Command::Set(asked) => {
            println!("{place}");
            set(&client, &overrides, asked, &place).await
        }
        Command::List {
            all_namespaces,
            ended,
        } => {
            let overrides = if all_namespaces {
                Api::all(client)
            } else {
                overrides
            };
            list(&overrides, all_namespaces, ended).await
        }
        Command::End { name } => {
            println!("{place}");
            let change = overrides.get(&name).await?;
            if change.status.as_ref().is_some_and(is_over) {
                println!("{name} is over already.");
                return Ok(());
            }
            let service = change.spec.service;
            end(&overrides, &name, &user(&client).await?).await?;
            println!("{name} ends within 5 seconds.");
            // Whoever may end it need not be allowed to list the others.
            let others = overrides.list(&ListParams::default()).await;
            for other in others.into_iter().flatten() {
                let active =
                    other.status.as_ref().map(|status| status.phase) == Some(Phase::Active);
                if active && other.spec.service == service && other.name_any() != name {
                    let spec = &other.spec;
                    let levels = [("logs", &spec.logs), ("traces", &spec.traces)];
                    let levels = levels.into_iter().filter_map(|(of, levels)| {
                        levels.as_ref().map(|levels| format!("{of} to {levels}"))
                    });
                    let levels: Vec<_> = levels.collect();
                    let (other, levels) = (other.name_any(), levels.join(" and "));
                    println!("{other} still sets {service}'s {levels}.");
                }
            }
            Ok(())
        }
        Command::Ui(options) => ui::serve(client, place, &options).await,
    }
}

/// The configuration, and the name of its context if it has one.
async fn connect(
    context: Option<String>,
    kubeconfig: Option<&Path>,
) -> anyhow::Result<(Config, Option<String>)> {
    let file = match kubeconfig {
        Some(path) => Kubeconfig::read_from(path),
        None => Kubeconfig::read(),
    };
    let file = match file {
        Ok(file) => file,
        // Such as an agent that runs in the cluster. Whoever names a cluster must not get another.
        Err(_) if context.is_none() && kubeconfig.is_none() => {
            return Ok((Config::infer().await?, None));
        }
        Err(error) => return Err(error.into()),
    };
    let name = context.clone().or(file.current_context.clone());
    let options = KubeConfigOptions {
        context,
        ..KubeConfigOptions::default()
    };
    let config = Config::from_custom_kubeconfig(file, &options).await?;
    Ok((config, name))
}

/// Where a change is made.
struct Place {
    context: Option<String>,
    kubeconfig: Option<PathBuf>,
    server: String,
    namespace: String,
}

impl Place {
    /// The options that name the same cluster in another terminal, whatever its current context.
    fn cluster(&self) -> Vec<String> {
        let mut words = Vec::new();
        if let Some(path) = &self.kubeconfig {
            let path = std::path::absolute(path).unwrap_or(path.clone());
            words.extend(["--kubeconfig".into(), path.display().to_string()]);
        }
        if let Some(context) = &self.context {
            words.extend(["--context".into(), context.clone()]);
        }
        words
    }

    /// A command for the same namespace. Its options come last, as kubectl takes none before the
    /// name of a plugin.
    fn command(&self, words: &str) -> String {
        let cluster = self.cluster().into_iter();
        let options = cluster.chain(["-n".into(), self.namespace.clone()]);
        let options: Vec<_> = options.map(|word| quote(&word)).collect();
        format!("kubectl hitari {words} {}", options.join(" "))
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let context = self.context.as_deref().unwrap_or("this cluster");
        write!(f, "In {} on {context} ({})", self.namespace, self.server)
    }
}

/// Makes one word of it in a shell.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_.:=/-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

async fn user(client: &Client) -> anyhow::Result<String> {
    let reviews: Api<SelfSubjectReview> = Api::all(client.clone());
    let review = reviews
        .create(&PostParams::default(), &SelfSubjectReview::default())
        .await?;
    let user = review.status.and_then(|status| status.user_info?.username);
    user.context("the API server doesn't say who you are")
}

/// The start of a name, of which the API server makes the rest.
fn prefix(service: &str) -> String {
    let plain = |c: char| match c.to_ascii_lowercase() {
        c @ ('a'..='z' | '0'..='9') => c,
        _ => '-',
    };
    let name: String = service.chars().map(plain).take(50).collect();
    match name.trim_matches('-') {
        "" => "override-".into(),
        name => format!("{name}-"),
    }
}

/// Makes an override. A resource definition that lacks one of its fields refuses it. Without
/// `Strict`, the API server would drop the field, and with it perhaps the condition that keeps the
/// override to one customer.
async fn create(
    client: &Client,
    namespace: &str,
    spec: TelemetryOverrideSpec,
) -> anyhow::Result<TelemetryOverride> {
    // The control service would refuse it too, but only after it is made.
    read(&spec).map_err(|error| anyhow!(error))?;
    let mut change = TelemetryOverride::new("", spec);
    change.metadata.name = None;
    change.metadata.generate_name = Some(prefix(&change.spec.service));
    let url = TelemetryOverride::url_path(&(), Some(namespace));
    let body = serde_json::to_vec(&change)?;
    let mut request = Request::new(url).create(&PostParams::default(), body)?;
    *request.uri_mut() = format!("{}&fieldValidation=Strict", request.uri()).parse()?;
    Ok(client.request(request).await?)
}

/// Ends an override early, and leaves a record of who did.
async fn end(overrides: &Api<TelemetryOverride>, name: &str, user: &str) -> anyhow::Result<()> {
    let ended = Patch::Merge(json!({"spec": {"endedBy": user}}));
    let params = PatchParams {
        field_validation: Some(ValidationDirective::Strict),
        ..PatchParams::default()
    };
    match overrides.patch(name, &params, &ended).await {
        // Before 0.3.1, there was no such field, and roles had no right to patch. Ending it matters
        // more than the record.
        Err(kube::Error::Api(status))
            if status.code == 403 || status.message.contains("unknown field") =>
        {
            overrides.delete(name, &DeleteParams::default()).await?;
        }
        ended => {
            ended?;
        }
    }
    Ok(())
}

async fn set(
    client: &Client,
    overrides: &Api<TelemetryOverride>,
    asked: Set,
    place: &Place,
) -> anyhow::Result<()> {
    let spec = TelemetryOverrideSpec {
        policy_ref: Reference { name: asked.policy },
        requested_by: user(client).await?,
        reason: asked.reason,
        service: asked.service,
        logs: asked.logs,
        traces: asked.traces,
        when: asked.when,
        duration: asked.duration,
        ended_by: None,
        unknown: BTreeMap::new(),
    };
    let change = create(client, &place.namespace, spec).await?;
    let name = change.name_any();
    let end = place.command(&format!("end {name}"));
    println!("Made {name}. End it early with: {end}");

    let start = Instant::now();
    let mut told = String::new();
    loop {
        let change = overrides.get(&name).await?;
        let status = change.status.unwrap_or_default();
        if !status.message.is_empty() && status.message != told {
            println!("{}: {}", phase(&status), status.message);
            told.clone_from(&status.message);
        }
        if is_over(&status) {
            bail!("{name} is not in force");
        }
        let instances = status.instances.unwrap_or(0);
        if status.phase == Phase::Active && instances > 0 && status.confirmed == Some(instances) {
            println!("It ends in {}.", ends_in(&status));
            return Ok(());
        }
        let refused = status.refused.unwrap_or(0);
        let answered = status.confirmed.unwrap_or(0) + refused;
        let is_late = start.elapsed() > asked.wait;
        if status.phase == Phase::Active && refused > 0 && (answered >= instances || is_late) {
            let problem = status.problem.unwrap_or_default();
            let rest = match status.confirmed {
                Some(1..) => " It stays in force on the others.",
                _ => "",
            };
            bail!("{refused} of {instances} instances refused it: {problem}.{rest}");
        }
        if is_late {
            return Err(match status.phase {
                Phase::Active => anyhow!("Not every instance confirmed it yet. It stays in force."),
                _ => anyhow!("It is not in force yet, and goes on waiting."),
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn phase(status: &TelemetryOverrideStatus) -> &'static str {
    match status.phase {
        Phase::Active => "Active",
        Phase::Ended => "Ended",
        Phase::Denied => "Denied",
        _ => "Waiting",
    }
}

fn ends_in(status: &TelemetryOverrideStatus) -> String {
    let left = status
        .expires_at
        .as_ref()
        .map_or(0, |at| at.0.as_second() - Timestamp::now().as_second());
    humantime::format_duration(Duration::from_secs(left.max(0) as u64)).to_string()
}

async fn list(
    overrides: &Api<TelemetryOverride>,
    namespaces: bool,
    ended: bool,
) -> anyhow::Result<()> {
    let mut rows = vec![
        [
            "NAME",
            "SERVICE",
            "LOGS",
            "TRACES",
            "WHEN",
            "BY",
            "ENDS IN",
            "LOGS +/-",
            "SPANS +/-",
            "STATUS",
            "REASON",
        ]
        .map(str::to_owned),
    ];
    let count = |added: Option<u64>, removed: Option<u64>| match (added, removed) {
        (None, None) => "-".into(),
        (added, removed) => format!("{}/{}", added.unwrap_or(0), removed.unwrap_or(0)),
    };
    let text = |text: &Option<String>| text.clone().unwrap_or_else(|| "-".into());
    for change in overrides.list(&ListParams::default()).await? {
        let status = change.status.clone().unwrap_or_default();
        if is_over(&status) && !ended {
            continue;
        }
        let name = change.name_any();
        rows.push([
            match change.namespace().filter(|_| namespaces) {
                Some(namespace) => format!("{namespace}/{name}"),
                None => name,
            },
            change.spec.service.clone(),
            text(&change.spec.logs),
            text(&change.spec.traces),
            text(&change.spec.when),
            change.spec.requested_by.clone(),
            match status.phase {
                Phase::Active => ends_in(&status),
                _ => "-".into(),
            },
            count(status.logs_added, status.logs_removed),
            count(status.spans_added, status.spans_removed),
            format!("{}: {}", phase(&status), status.message),
            change.spec.reason.replace(|c: char| c.is_control(), " "),
        ]);
    }
    if rows.len() == 1 {
        println!("There are no overrides now.");
        return Ok(());
    }
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: Vec<_> = (0..11).map(|column| width(column).unwrap_or(0)).collect();
    for row in &rows {
        let cells = row.iter().zip(&widths);
        let line: Vec<_> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_to_copy_names_its_cluster_after_the_plugin() {
        let mut place = Place {
            context: Some("orbstack".into()),
            kubeconfig: None,
            server: "https://127.0.0.1:26443/".into(),
            namespace: "shop".into(),
        };
        assert_eq!(
            place.command("end shop-x"),
            "kubectl hitari end shop-x --context orbstack -n shop"
        );
        place.context = Some("ana's cluster".into());
        place.kubeconfig = Some("/tmp/other config".into());
        assert_eq!(
            place.command("end shop-x"),
            r"kubectl hitari end shop-x --kubeconfig '/tmp/other config' --context 'ana'\''s cluster' -n shop"
        );
    }

    #[tokio::test]
    async fn a_named_cluster_that_is_not_found_is_never_replaced_by_another() {
        let missing = Path::new("/does/not/exist");
        assert!(connect(None, Some(missing)).await.is_err());
    }
}
