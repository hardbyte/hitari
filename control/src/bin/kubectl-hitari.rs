//! `kubectl hitari` makes, shows and ends boosts. It does nothing that `kubectl` can't do
//! with the same resources, but it waits for the service to confirm.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use clap::{Parser, Subcommand};
use hitari_control::boosts::is_over;
use hitari_control::crd::{Level, LevelBoost, LevelBoostSpec, LevelBoostStatus, Phase, Reference};
use k8s_openapi::api::authentication::v1::SelfSubjectReview;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Client, Config, ResourceExt};

/// Turns the detail of a running service up for a while, without a restart.
#[derive(Parser)]
#[command(name = "kubectl hitari", version)]
struct Cli {
    /// The namespace of the service. The one of the current context by default.
    #[arg(short, long, global = true)]
    namespace: Option<String>,
    #[arg(long, global = true)]
    context: Option<String>,
    /// Act as this user, if you may.
    #[arg(long = "as", global = true)]
    impersonate: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Raise the level of a service, and wait until its instances confirm it.
    Up(Up),
    /// Show the boosts.
    List {
        /// In all namespaces.
        #[arg(short = 'A', long)]
        all_namespaces: bool,
        /// Those that are over too.
        #[arg(long)]
        ended: bool,
    },
    /// End a boost early.
    End { name: String },
    /// Approve the boost of someone else.
    Approve { name: String },
    /// Deny the boost of someone else.
    Deny {
        name: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
}

#[derive(clap::Args)]
struct Up {
    service: String,
    /// Why, for whoever finds it later.
    #[arg(short, long)]
    reason: String,
    /// trace, debug, info or warn.
    #[arg(short, long, default_value = "debug", value_parser = level)]
    level: Level,
    /// Only this module, such as shop::prices. Can be repeated.
    #[arg(short, long)]
    target: Vec<String>,
    /// Only what has this attribute, such as customer.id=42. When repeated, it must have all.
    #[arg(short, long = "where", value_name = "NAME=VALUE", value_parser = attribute)]
    attribute: Vec<(String, String)>,
    /// How long, such as 20m. The allowance has a default.
    #[arg(long = "for", value_name = "DURATION")]
    duration: Option<String>,
    /// The LevelAllowance to use.
    #[arg(long, default_value = "default")]
    allowance: String,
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
        Some(kube::Error::Api(status)) => status.message.clone(),
        _ => format!("{error:#}"),
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let mut config = match Kubeconfig::read() {
        Ok(file) => {
            let options = KubeConfigOptions {
                context: cli.context,
                ..KubeConfigOptions::default()
            };
            Config::from_custom_kubeconfig(file, &options).await?
        }
        // Such as an agent that runs in the cluster.
        Err(_) => Config::infer().await?,
    };
    config.auth_info.impersonate = cli.impersonate;
    let namespace = cli.namespace.unwrap_or(config.default_namespace.clone());
    let client = Client::try_from(config)?;
    let boosts: Api<LevelBoost> = Api::namespaced(client.clone(), &namespace);
    match cli.command {
        Command::Up(up) => raise(&client, &boosts, up).await,
        Command::List {
            all_namespaces,
            ended,
        } => {
            let boosts = if all_namespaces {
                Api::all(client)
            } else {
                boosts
            };
            list(&boosts, all_namespaces, ended).await
        }
        Command::End { name } => {
            boosts.delete(&name, &DeleteParams::default()).await?;
            println!("{name} ends. Its instances go back within 5 seconds.");
            Ok(())
        }
        Command::Approve { name } => decide(&client, &boosts, &name, true, "").await,
        Command::Deny { name, reason } => decide(&client, &boosts, &name, false, &reason).await,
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
        "" => "boost-".into(),
        name => format!("{name}-"),
    }
}

async fn raise(client: &Client, boosts: &Api<LevelBoost>, up: Up) -> anyhow::Result<()> {
    let spec = LevelBoostSpec {
        allowance_ref: Reference { name: up.allowance },
        requested_by: user(client).await?,
        reason: up.reason,
        service: up.service.clone(),
        level: up.level,
        targets: up.target,
        attributes: up.attribute.into_iter().collect::<BTreeMap<_, _>>(),
        duration: up.duration,
    };
    let mut boost = LevelBoost::new("", spec);
    boost.metadata.name = None;
    boost.metadata.generate_name = Some(prefix(&up.service));
    let boost = boosts.create(&PostParams::default(), &boost).await?;
    let name = boost.name_any();
    println!("Made {name}. End it early with: kubectl hitari end {name}");

    let start = Instant::now();
    let mut told = String::new();
    loop {
        let boost = boosts.get(&name).await?;
        let status = boost.status.unwrap_or_default();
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
        if start.elapsed() > up.wait {
            return Err(match status.phase {
                Phase::PendingApproval => anyhow!(
                    "Not approved yet. Someone else can: kubectl hitari approve {name} -n {}",
                    boost.metadata.namespace.unwrap_or_default()
                ),
                Phase::Active => anyhow!("Not every instance confirmed it yet. It stays in force."),
                _ => anyhow!("It is not in force yet, and goes on waiting."),
            });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn phase(status: &LevelBoostStatus) -> &'static str {
    match status.phase {
        Phase::Pending => "Waiting",
        Phase::PendingApproval => "Waiting for approval",
        Phase::Active => "Active",
        Phase::Ended => "Ended",
        Phase::Denied => "Denied",
    }
}

fn ends_in(status: &LevelBoostStatus) -> String {
    let left = status
        .expires_at
        .as_ref()
        .map_or(0, |at| at.0.as_second() - Timestamp::now().as_second());
    humantime::format_duration(Duration::from_secs(left.max(0) as u64)).to_string()
}

async fn list(boosts: &Api<LevelBoost>, namespaces: bool, ended: bool) -> anyhow::Result<()> {
    let mut rows = vec![
        [
            "NAME", "SERVICE", "LEVEL", "WHAT", "BY", "ENDS IN", "STATUS", "REASON",
        ]
        .map(str::to_owned),
    ];
    for boost in boosts.list(&ListParams::default()).await? {
        let status = boost.status.clone().unwrap_or_default();
        if is_over(&status) && !ended {
            continue;
        }
        let name = boost.name_any();
        let attributes = boost.spec.attributes.iter();
        let attributes = attributes.map(|(name, value)| format!("{name}={value}"));
        let what: Vec<_> = boost
            .spec
            .targets
            .iter()
            .cloned()
            .chain(attributes)
            .collect();
        rows.push([
            match boost.namespace().filter(|_| namespaces) {
                Some(namespace) => format!("{namespace}/{name}"),
                None => name,
            },
            boost.spec.service.clone(),
            boost.spec.level.to_string(),
            if what.is_empty() {
                "all".into()
            } else {
                what.join(" ")
            },
            boost.spec.requested_by.clone(),
            match status.phase {
                Phase::Active => ends_in(&status),
                _ => "-".into(),
            },
            format!("{}: {}", phase(&status), status.message),
            boost.spec.reason.replace(|c: char| c.is_control(), " "),
        ]);
    }
    if rows.len() == 1 {
        println!("Nothing is raised.");
        return Ok(());
    }
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: Vec<_> = (0..8).map(|column| width(column).unwrap_or(0)).collect();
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
    boosts: &Api<LevelBoost>,
    name: &str,
    approved: bool,
    reason: &str,
) -> anyhow::Result<()> {
    let by = user(client).await?;
    let decision = serde_json::json!({"approved": approved, "by": by, "reason": reason});
    let patch = Patch::Merge(serde_json::json!({"status": {"decision": decision}}));
    let params = PatchParams::default();
    boosts.patch_status(name, &params, &patch).await?;
    println!(
        "{name} is {}.",
        if approved { "approved" } else { "denied" }
    );
    Ok(())
}
