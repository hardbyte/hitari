//! `kubectl hitari` makes, shows and ends overrides. It does nothing that `kubectl` can't do
//! with the same resources, but it waits for the service to confirm.

/// Prints a line. Whoever reads it may stop early, as `head` does, and that is no failure.
macro_rules! say {
    ($($line:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($line)*);
    }};
}

#[path = "../ui/mod.rs"]
mod ui;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use clap::{Parser, Subcommand};
use hitari_control::crd::{
    Phase, Reference, TelemetryOverride, TelemetryOverridePolicy, TelemetryOverrideSpec,
    TelemetryOverrideStatus,
};
use hitari_control::overrides::{OVER, OVER_UNCOUNTED, Wanted, check, is_over, read};
use hitari_control::trial::{self, TRIAL, is_lower, rate};
use hitari_core::Levels;
use k8s_openapi::api::authentication::v1::SelfSubjectReview;
use k8s_openapi::jiff::Timestamp;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams, ValidationDirective};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::core::Request;
use kube::{Api, Client, Config, Resource as _, ResourceExt};
use serde_json::json;

/// How the control service ends the message of an override without an effect.
const NOTHING_YET: &str = ", but it changed nothing yet";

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
    /// Show the services whose levels can be set, and their usual levels.
    Services {
        /// In all namespaces.
        #[arg(short = 'A', long)]
        all_namespaces: bool,
    },
    /// End an override early.
    End { name: String },
    /// Do all of this on a page in the browser, with your own rights in the cluster.
    Ui(ui::Options),
}

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("levels").args(["logs", "traces"]).required(true).multiple(true)))]
struct Set {
    /// What the service calls itself.
    service: String,
    /// Why, for whoever finds it later. It may be left out.
    #[arg(short, long, default_value = "", hide_default_value = true)]
    reason: String,
    /// The level for logs to go to, up or down: trace, debug, info, warn, error or off. For some
    /// modules only, as in RUST_LOG: shop::prices=trace,sqlx=warn. This never changes traces.
    #[arg(short, long, value_name = "LEVELS")]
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
    /// Try it for 30 seconds, and say how many extra records and spans there are per second. They
    /// are really written. Levels that are lower than usual can't be tried, as that loses records.
    #[arg(long = "try", conflicts_with_all = ["duration", "watch"])]
    is_trial: bool,
    /// The TelemetryOverridePolicy to use.
    #[arg(long, default_value = "default")]
    policy: String,
    /// How long to wait until every instance confirms it. If none runs by then, it is ended.
    #[arg(long, default_value = "30s", value_parser = humantime::parse_duration)]
    wait: Duration,
    /// How long to then wait for the first record or span that it changes. 0s doesn't wait.
    #[arg(long, default_value = "15s", value_parser = humantime::parse_duration)]
    watch: Duration,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{}", explain(&error));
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
            say!("{place}");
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
        Command::Services { all_namespaces } => {
            let policies: Api<TelemetryOverridePolicy> = if all_namespaces {
                Api::all(client)
            } else {
                Api::namespaced(client, &namespace)
            };
            services(&policies, all_namespaces).await
        }
        Command::End { name } => {
            say!("{place}");
            let change = overrides.get(&name).await?;
            if change.status.as_ref().is_some_and(is_over) {
                say!("{name} is over already.");
                return Ok(());
            }
            let service = change.spec.service;
            end(&overrides, &name, &user(&client).await?).await?;
            say!("{name} ends within 5 seconds.");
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
                    say!("{other} still sets {service}'s {levels}.");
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
    let policies: Api<TelemetryOverridePolicy> = Api::namespaced(client.clone(), namespace);
    // Whoever may use a policy need not be allowed to read it.
    if let Ok(policy) = policies.get_opt(&spec.policy_ref.name).await {
        let name = &spec.policy_ref.name;
        let policy =
            policy.with_context(|| format!("there is no TelemetryOverridePolicy {name} here"))?;
        // The control service may know what this command doesn't.
        if policy.spec.unknown.is_empty() {
            check(&spec, &policy.spec).map_err(|error| anyhow!(error))?;
        }
    }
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
        duration: if asked.is_trial {
            Some(TRIAL.into())
        } else {
            asked.duration
        },
        ended_by: None,
        unknown: BTreeMap::new(),
    };
    if asked.is_trial {
        may_try(client, &place.namespace, &spec).await?;
    }
    let change = create(client, &place.namespace, spec).await?;
    let name = change.name_any();
    let end = place.command(&format!("end {name}"));
    say!("Made {name}. End it early with: {end}");

    let start = Instant::now();
    let mut told = String::new();
    let mut confirmed: Option<Instant> = None;
    loop {
        let change = overrides.get(&name).await?;
        let status = change.status.unwrap_or_default();
        // It is too early to say so. The end of this says it if it stays so.
        let message = status.message.replace(NOTHING_YET, "");
        if !message.is_empty() && message != told && confirmed.is_none() {
            say!("{}: {message}", phase(&status));
            told = message;
        }
        if let Some(confirmed) = confirmed {
            let effect = effect(&status);
            let is_done = effect.is_some() || is_over(&status);
            if !is_done && confirmed.elapsed() < asked.watch {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            match effect {
                Some(effect) => say!("So far it {effect}."),
                None if asked.watch.is_zero() => {}
                None => {
                    let list = place.command("list");
                    say!(
                        "It changed nothing yet. That is as expected if nothing happened that it is \
                         about. If something did, check the names of modules and attributes, and what \
                         is usual in: {}\nSee later what it did with: {list}",
                        place.command("services")
                    );
                }
            }
            if is_over(&status) {
                say!("It has ended: {}.", status.message);
            } else {
                say!("It ends in {}.", ends_in(&status));
            }
            return Ok(());
        }
        if is_over(&status) {
            bail!("{name} is not in force");
        }
        let instances = status.instances.unwrap_or(0);
        if status.phase == Phase::Active && instances > 0 && status.confirmed == Some(instances) {
            if asked.is_trial {
                return observe(overrides, &name, &status).await;
            }
            confirmed = Some(Instant::now());
            continue;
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
        if is_late && status.phase == Phase::Active && status.instances == Some(0) {
            // It would take one of the places of whoever made it, often for a misspelt name.
            overrides.delete(&name, &DeleteParams::default()).await?;
            bail!(
                "Ended {name} again, as there is nothing to change. To wait for the service to \
                 start, use a longer --wait."
            );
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

/// Fails if the service would write less than usual.
async fn may_try(
    client: &Client,
    namespace: &str,
    spec: &TelemetryOverrideSpec,
) -> anyhow::Result<()> {
    let Wanted { logs, traces, .. } = read(spec).map_err(|error| anyhow!(error))?;
    let name = &spec.service;
    let policies: Api<TelemetryOverridePolicy> = Api::namespaced(client.clone(), namespace);
    let policy = policies.get_opt(&spec.policy_ref.name).await;
    if let Ok(None) = policy {
        // Making it says so.
        return Ok(());
    }
    let services = policy.ok().flatten().and_then(|policy| policy.status);
    let mut services = services.unwrap_or_default().services.into_iter();
    let Some(service) = services.find(|service| service.name == *name) else {
        bail!(
            "Nothing shows what is usual for {name}, so a trial could lose records. Set the levels \
             with --for {TRIAL} if that is fine."
        );
    };
    for (of, asked, usual) in [
        ("logs", logs, service.usual_logs),
        ("traces", traces, service.usual_traces),
    ] {
        // Without a usual level, the service has none that can change. It says so itself.
        let Some(asked) = asked.filter(|_| !usual.is_empty()) else {
            continue;
        };
        let levels: Result<Levels, _> = usual.parse();
        if levels.is_err() || is_lower(&asked, &levels.unwrap_or_default()) {
            bail!(
                "The {of} of {name} are usually at {usual}, and a trial would lose some of them. Set \
                 the levels with --for {TRIAL} if that is fine."
            );
        }
    }
    Ok(())
}

/// Waits for the end of a trial, and says how much it added in the meantime.
async fn observe(
    overrides: &Api<TelemetryOverride>,
    name: &str,
    first: &TelemetryOverrideStatus,
) -> anyhow::Result<()> {
    say!("Counts for {TRIAL}.");
    // What was there at the first count is from a time that nobody knows.
    let start = Instant::now();
    let (mut last, mut lasted) = (first.clone(), Duration::ZERO);
    // When every instance was last heard of, and whether there was a gap in that.
    let (mut heard, mut is_partial) = (start, false);
    let (spec, end) = loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let change = overrides.get(name).await?;
        let status = change.status.unwrap_or_default();
        if is_over(&status) {
            break (change.spec, status);
        }
        if start.elapsed() > trial::GIVES_UP {
            bail!(
                "The control service is away, so nobody knows how much it added. The levels are as \
                 usual again, as each instance ends a trial by itself."
            );
        }
        if status.instances > Some(0) && status.confirmed == status.instances {
            heard = Instant::now();
        }
        is_partial |= heard.elapsed() > trial::GAP;
        (last, lasted) = (status, start.elapsed());
    };
    is_partial |= end.message == OVER_UNCOUNTED;
    if ![OVER, OVER_UNCOUNTED].contains(&end.message.as_str()) {
        say!("It has ended: {}.", end.message);
    }
    for (what, asked, from, to) in [
        ("log records", spec.logs, first.logs_added, last.logs_added),
        ("spans", spec.traces, first.spans_added, last.spans_added),
    ] {
        if asked.is_none() {
            continue;
        }
        let count = to.unwrap_or(0).saturating_sub(from.unwrap_or(0));
        let rate = match rate(count, lasted) {
            _ if is_partial => "nobody knows, as not all of it was counted. Try it again".into(),
            Some(rate) => rate,
            None => "the trial was too short to say".into(),
        };
        say!("Extra {what}, over all instances: {rate}.");
    }
    if let Some(skipped @ 1..) = end.skipped {
        say!(
            "{skipped} more records and spans were over the limit of an instance and not written. So \
             there would be more than this."
        );
    }
    say!("Set the levels again without --try, to keep them for longer.");
    Ok(())
}

/// What it did so far, such as `added 12 log records`.
fn effect(status: &TelemetryOverrideStatus) -> Option<String> {
    let counts = [
        ("added", status.logs_added, "log record"),
        ("held back", status.logs_removed, "log record"),
        ("added", status.spans_added, "span"),
        ("held back", status.spans_removed, "span"),
        ("skipped over the limit", status.skipped, "record or span"),
    ];
    let done = counts.into_iter().filter_map(|(did, count, what)| {
        let count = count.filter(|count| *count > 0)?;
        let what = match (count, what) {
            (1, _) => what.to_owned(),
            (_, "record or span") => "records and spans".into(),
            _ => format!("{what}s"),
        };
        Some(format!("{did} {count} {what}"))
    });
    let done: Vec<_> = done.collect();
    (!done.is_empty()).then(|| done.join(", "))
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
    let mut skipped = false;
    for change in overrides.list(&ListParams::default()).await? {
        let status = change.status.clone().unwrap_or_default();
        if is_over(&status) && !ended {
            skipped = true;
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
        say!("{}", empty_list(ended, skipped));
        return Ok(());
    }
    table(&rows);
    Ok(())
}

fn empty_list(ended: bool, skipped: bool) -> &'static str {
    if ended {
        "There are no overrides."
    } else if skipped {
        "No overrides are in force. Use --ended to see those that are over."
    } else {
        "No overrides are in force."
    }
}

async fn services(policies: &Api<TelemetryOverridePolicy>, namespaces: bool) -> anyhow::Result<()> {
    let policies = policies.list(&ListParams::default()).await?.items;
    if policies.is_empty() {
        say!("There is no TelemetryOverridePolicy here, so no level can be set.");
        return Ok(());
    }
    // More than one policy can cover the same service.
    let mut found = BTreeMap::new();
    for policy in policies {
        let namespace = policy.namespace().unwrap_or_default();
        for service in policy.status.unwrap_or_default().services {
            found.insert((namespace.clone(), service.name.clone()), service);
        }
    }
    if found.is_empty() {
        say!("No service that runs here asks for levels.");
        return Ok(());
    }
    let mut rows = vec![["SERVICE", "INSTANCES", "USUAL LOGS", "USUAL TRACES"].map(str::to_owned)];
    let usual = |levels: String| Some(levels).filter(|levels| !levels.is_empty());
    for ((namespace, name), service) in found {
        rows.push([
            if namespaces {
                format!("{namespace}/{name}")
            } else {
                name
            },
            service.instances.to_string(),
            usual(service.usual_logs).unwrap_or_else(|| "-".into()),
            usual(service.usual_traces).unwrap_or_else(|| "-".into()),
        ]);
    }
    table(&rows);
    Ok(())
}

/// Prints the rows with their columns lined up.
fn table<const N: usize>(rows: &[[String; N]]) {
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max();
    let widths: Vec<_> = (0..N).map(|column| width(column).unwrap_or(0)).collect();
    for row in rows {
        let cells = row.iter().zip(&widths);
        let line: Vec<_> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        say!("{}", line.join("  ").trim_end());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_list_suggests_ended_only_when_it_would_show_more() {
        assert_eq!(empty_list(false, false), "No overrides are in force.");
        assert_eq!(
            empty_list(false, true),
            "No overrides are in force. Use --ended to see those that are over."
        );
        assert_eq!(empty_list(true, false), "There are no overrides.");
    }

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

    #[test]
    fn it_says_what_an_override_did() {
        let mut status = TelemetryOverrideStatus::default();
        assert_eq!(effect(&status), None);
        (status.logs_added, status.logs_removed) = (Some(12), Some(0));
        status.spans_removed = Some(1);
        assert_eq!(
            effect(&status).unwrap(),
            "added 12 log records, held back 1 span"
        );
    }

    #[test]
    fn logs_or_traces_are_enough() {
        let error = |words: &[&str]| Cli::try_parse_from(words).err().map(|e| e.to_string());
        let missing = error(&["hitari", "set", "shop"]).unwrap();
        assert!(missing.contains("--logs") && missing.contains("--traces"));
        assert_eq!(error(&["hitari", "set", "shop", "--traces", "debug"]), None);
        let both = [
            "hitari", "set", "shop", "--logs", "debug", "--traces", "off",
        ];
        assert_eq!(error(&both), None);
    }

    #[tokio::test]
    async fn a_named_cluster_that_is_not_found_is_never_replaced_by_another() {
        let missing = Path::new("/does/not/exist");
        assert!(connect(None, Some(missing)).await.is_err());
    }
}
