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
    Level, Phase, Reference, TelemetryOverride, TelemetryOverrideSpec, TelemetryOverrideStatus,
};
use hitari_control::overrides::is_over;
use k8s_openapi::api::authentication::v1::SelfSubjectReview;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::Request;
use kube::{Api, Client, Config, Resource as _, ResourceExt};

/// Sets the log and trace level of a running service for a while, without a restart.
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
    /// Set the level of a service, and wait until its instances confirm it.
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
    /// Approve the override of someone else.
    Approve { name: String },
    /// Deny the override of someone else.
    Deny {
        name: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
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
    /// trace, debug, info or warn.
    #[arg(short, long, value_parser = level)]
    level: Level,
    /// Only this module, such as shop::prices. Can be repeated. Without it, all but the
    /// libraries that carry the telemetry itself, such as h2.
    #[arg(short, long)]
    target: Vec<String>,
    /// Only what has this attribute, such as customer.id=42. When repeated, it must have all.
    #[arg(short, long = "where", value_name = "NAME=VALUE", value_parser = attribute)]
    attribute: Vec<(String, String)>,
    /// How long, such as 20m. The policy has a default.
    #[arg(long = "for", value_name = "DURATION")]
    duration: Option<String>,
    /// The TelemetryPolicy to use.
    #[arg(long, default_value = "default")]
    policy: String,
    /// How long to wait until every instance confirms it.
    #[arg(long, default_value = "30s", value_parser = humantime::parse_duration)]
    wait: Duration,
}

fn level(text: &str) -> Result<Level, String> {
    let level = serde_json::from_value(text.to_lowercase().into());
    level.map_err(|_| "it is one of trace, debug, info and warn".into())
}

fn attribute(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.into(), value.into())),
        _ => Err("it looks like customer.id=42".into()),
    }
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
            let service = overrides.get(&name).await?.spec.service;
            overrides.delete(&name, &DeleteParams::default()).await?;
            println!("{name} ends within 5 seconds.");
            // Whoever may end it need not be allowed to list the others.
            let others = overrides.list(&ListParams::default()).await;
            for other in others.into_iter().flatten() {
                let active =
                    other.status.as_ref().map(|status| status.phase) == Some(Phase::Active);
                if active && other.spec.service == service && other.name_any() != name {
                    let (level, other) = (other.spec.level, other.name_any());
                    println!("{other} still sets {service} to {level}.");
                }
            }
            Ok(())
        }
        Command::Approve { name } => {
            println!("{place}");
            decide(&client, &overrides, &name, true, "").await
        }
        Command::Deny { name, reason } => {
            println!("{place}");
            decide(&client, &overrides, &name, false, &reason).await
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
    let mut change = TelemetryOverride::new("", spec);
    change.metadata.name = None;
    change.metadata.generate_name = Some(prefix(&change.spec.service));
    let url = TelemetryOverride::url_path(&(), Some(namespace));
    let body = serde_json::to_vec(&change)?;
    let mut request = Request::new(url).create(&PostParams::default(), body)?;
    *request.uri_mut() = format!("{}&fieldValidation=Strict", request.uri()).parse()?;
    Ok(client.request(request).await?)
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
        level: asked.level,
        targets: asked.target,
        attributes: asked.attribute.into_iter().collect::<BTreeMap<_, _>>(),
        duration: asked.duration,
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
        if status.phase == Phase::Active && instances > 0 && status.raised == Some(instances) {
            println!("It ends in {}.", ends_in(&status));
            return Ok(());
        }
        if start.elapsed() > asked.wait {
            return Err(match status.phase {
                Phase::PendingApproval => anyhow!(
                    "Not approved yet. Someone else can: {}",
                    place.command(&format!("approve {name}"))
                ),
                Phase::Active => anyhow!("Not every instance confirmed it yet. It stays in force."),
                _ => anyhow!("It is not in force yet, and goes on waiting."),
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn phase(status: &TelemetryOverrideStatus) -> &'static str {
    match status.phase {
        Phase::Pending => "Waiting",
        Phase::PendingApproval => "Waiting for approval",
        Phase::Active => "Active",
        Phase::Ended => "Ended",
        Phase::Denied => "Denied",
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
            "NAME", "SERVICE", "LEVEL", "WHAT", "BY", "ENDS IN", "ADDED", "STATUS", "REASON",
        ]
        .map(str::to_owned),
    ];
    for change in overrides.list(&ListParams::default()).await? {
        let status = change.status.clone().unwrap_or_default();
        if is_over(&status) && !ended {
            continue;
        }
        let name = change.name_any();
        let attributes = change.spec.attributes.iter();
        let attributes = attributes.map(|(name, value)| format!("{name}={value}"));
        let what: Vec<_> = change
            .spec
            .targets
            .iter()
            .cloned()
            .chain(attributes)
            .collect();
        rows.push([
            match change.namespace().filter(|_| namespaces) {
                Some(namespace) => format!("{namespace}/{name}"),
                None => name,
            },
            change.spec.service.clone(),
            change.spec.level.to_string(),
            if what.is_empty() {
                "all".into()
            } else {
                what.join(" ")
            },
            change.spec.requested_by.clone(),
            match status.phase {
                Phase::Active => ends_in(&status),
                _ => "-".into(),
            },
            status.added.map_or("-".into(), |added| added.to_string()),
            format!("{}: {}", phase(&status), status.message),
            change.spec.reason.replace(|c: char| c.is_control(), " "),
        ]);
    }
    if rows.len() == 1 {
        println!("There are no overrides now.");
        return Ok(());
    }
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: Vec<_> = (0..9).map(|column| width(column).unwrap_or(0)).collect();
    for row in &rows {
        let cells = row.iter().zip(&widths);
        let line: Vec<_> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        println!("{}", line.join("  ").trim_end());
    }
    Ok(())
}

async fn decide(
    client: &Client,
    overrides: &Api<TelemetryOverride>,
    name: &str,
    approved: bool,
    reason: &str,
) -> anyhow::Result<()> {
    let by = user(client).await?;
    let decision = serde_json::json!({"approved": approved, "by": by, "reason": reason});
    let patch = Patch::Merge(serde_json::json!({"status": {"decision": decision}}));
    let params = PatchParams::default();
    overrides.patch_status(name, &params, &patch).await?;
    println!(
        "{name} is {}.",
        if approved { "approved" } else { "denied" }
    );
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
