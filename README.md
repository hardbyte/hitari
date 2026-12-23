# Hītari

Hītari sets the levels of a running service's logs and traces for a while. Then the service goes
back to its usual levels by itself. Nothing is restarted or redeployed. Its name is a
[Māori word](https://maoridictionary.co.nz/word/41222) for a sieve.

    $ kubectl hitari set shop --logs shop::prices=debug --when 'customer.id == "42"' --for 20m
    In shop on staging (https://staging.example.com:6443/)
    Made shop-dkn57. End it early with: kubectl hitari end shop-dkn57 --context staging -n shop
    Active: tells the service
    Active: in force on 2 of 2 instances, but it changed nothing yet
    It ends in 19m 55s.

- **One module, one customer, or all of a service.** What to write is chosen inside the service,
  so a busy one doesn't write everyone's detail.
- **More or less.** Turn on what helps to find a problem, or hold back what is too much.
- **Logs, traces or both.** Each has levels of its own, and those of one never change the other.
- **It confirms.** You see how many instances did it, how much it added or held back, and why it had
  no effect.
- **It always ends.** Each instance knows the end time, and needs nobody to tell it.
- **It needs little permission.** Whoever may set a level can't change anything else.
- **Any output.** Standard output, OpenTelemetry logs and traces, and whatever else uses
  `tracing` in Rust, or `logging` or loguru in Python.

It works for Rust services on Kubernetes that use [`tracing`](https://docs.rs/tracing), and for
Python services that use `logging` or [loguru](https://loguru.readthedocs.io). This is an early
preview. To see it before you set anything up,
[try it on your machine](#try-it-on-your-machine).

## Set up a service

Add [`hitari-tracing`](tracing/README.md), and give each layer a filter from its `Dial`: `logs()` for one
that writes or exports logs, and `traces()` for one that exports traces.

    use hitari_tracing::Dial;
    use tracing_subscriber::prelude::*;

    let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
    tracing_subscriber::registry()
        .with(dial.spans())
        .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
        .with(tracing_opentelemetry::layer().with_tracer(tracer).with_filter(dial.traces()))
        .init();
    dial.follow("http://hitari-control.hitari-system");

`shop` is the name to change it by, best the same as its `service.name`. The usual level is in the
syntax of `RUST_LOG`, but without its conditions on spans. If your service has an `EnvFilter` for all
layers now, remove it: it would drop what an override adds. The address is that of the control
service, which the next section installs. `demo/src/lib.rs` is a full example.

For Python, see [`python/README.md`](python/README.md).

## Set up the cluster

It needs Kubernetes 1.30 or later, and Helm 3.8 or later:

    helm install hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system --create-namespace

The image is `ghcr.io/hardbyte/hitari`, for x86_64 and ARM. If your cluster can't read from there,
copy it to a registry that it can read, and add `--set image=` with its new name.

To upgrade it later, update the resource definitions first, as Helm doesn't do that:

    helm show crds oci://ghcr.io/hardbyte/charts/hitari | kubectl apply --server-side --force-conflicts -f -
    helm upgrade hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system

Install the command line tool, here for a Mac with Apple silicon:

    curl -fsSL https://github.com/hardbyte/hitari/releases/latest/download/kubectl-hitari-aarch64-apple-darwin.tar.gz |
        sudo tar xz -C /usr/local/bin kubectl-hitari

For an Intel Mac, the name has `x86_64-apple-darwin` instead. For Linux, it is
`x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl`. The
[release](https://github.com/hardbyte/hitari/releases/latest) also has their checksums. With Rust
1.95 or later, `cargo install hitari-control --bin kubectl-hitari` builds it instead.

A `TelemetryOverridePolicy` says what may be changed in its namespace. Without one, nothing can be. For
services in the namespace `shop`:

    kubectl apply -n shop -f https://raw.githubusercontent.com/hardbyte/hitari/main/examples/policies.yaml

| Field | Says | Default |
| --- | --- | --- |
| `services` | which services | all in the namespace |
| `maxLevel` | the most detailed level, for logs and for traces | `trace` |
| `except` | modules to leave alone | none |
| `duration.default`, `duration.max` | how long, at most 7 days | `30m`, `8h` |
| `maxActiveEach` | how many overrides one person can have at a time. More wait. | 5 |

So `spec: {}` lets whoever may use it set anything to any level. Deleting a policy, or making it
stricter, ends the overrides that it no longer allows.

The verb `use` on a `TelemetryOverridePolicy` says who may set levels with it, and end any of its
overrides early. `examples/policies.yaml` has a role for that. Bind it to whoever needs it:

    kubectl create rolebinding levels --role=hitari-requester --user=ana -n shop

## Set a level

`kubectl hitari set` makes a `TelemetryOverride`, like the one in `examples/override.yaml`. An alert,
a script or an agent can make it too, and `status` says what became of it. `kubectl hitari list`
shows them, with who made each and when it ends.

- **It changes the cluster of your current context,** and prints which that is. `--context` names
  another one. Options come after `hitari`, as kubectl takes none before the name of a plugin.
- **A reason is optional.** `--reason` keeps one for whoever finds the override later.

**`--logs` and `--traces` say what to change.** Use one of them, or both:

| | `--logs` | `--traces` |
| --- | --- | --- |
| Is about | log records, on standard output and in OpenTelemetry logs | spans, and the events that are put on them |
| `debug` | adds the records at `debug` | adds the spans at `debug`, and puts the events at `debug` on them |
| `off` | holds back all records | makes no spans, so there are no traces |
| Never changes | what is traced | what is logged |
| Left out | logs stay as usual | traces stay as usual |

- **`tracing` in Rust has events and spans.** An event usually goes to both: it is a log record, and it
  is on its span in the trace. `--logs` decides about the first, and `--traces` about the second.
- **Holding back spans can break a trace.** The spans inside of one that is held back belong to the one
  around it. If that is the outermost span of a service, the trace falls apart there. So lower the
  traces of single modules, and not of all.
- **In Python, spans have no level of their own.** Usual ones count as `info`, and those that the
  service sets apart as too detailed count as `debug`. [`python/README.md`](python/README.md) says how to
  set up both.
- **A service can have only one of the two,** such as logs but no traces. Then the command and the status
  say so. The status of the `TelemetryOverridePolicy` has the usual levels of both for each service.

**The levels are in the syntax of `RUST_LOG`,** for both:

| Levels | Means |
| --- | --- |
| `debug` | everything at `debug` |
| `shop::prices=trace,sqlx=debug` | more from two modules, and the usual from others |
| `debug,shop::noisy=off` | everything at `debug`, and nothing from one module |
| `sqlx=warn` | less from one module |

A name is the start of a target, and the longest one that fits decides.

**`--when` says for which records and spans,** in [CEL](https://cel.dev):

| Condition | Holds for |
| --- | --- |
| `customer.id == "42"` | one customer |
| `region in ["eu", "uk"] && !has(cache.hit)` | two regions, without what came from the cache |
| `order.total > 500 \|\| message.contains("timeout")` | large orders, and any message about a timeout |
| `target.startsWith("sqlx") \|\| customer.id == "42"` | all of one module, and all of one customer |

- **A name is an attribute:** a field of the record, or of a span around it. `target` is the module,
  and `message` is the text. Write `attributes["x-tenant"]` for a name that CEL can't.
- **It can use** `&&`, `||`, `!`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `has`, `startsWith`,
  `endsWith` and `contains`. The rest of CEL is refused, as the services check the condition for each
  record.
- **An attribute that isn't there** makes a comparison neither true nor false, as in CEL. So
  `customer.id != "42"` doesn't hold where no customer is known. Add `|| !has(customer.id)` for that.
- **Text and numbers are the same,** unlike in CEL: `customer.id == 42` and `customer.id == "42"` both
  find either. If a record and the spans around it have several values, one that fits is enough.
- **It covers requests that start after it.** The attributes of older spans are not known.

And in general:

- **Of several overrides, the one that asks for the most detail wins,** wherever they are about the
  same record. So nobody can hide what someone else looks for.
- **`debug` can also mean less,** for a module that usually writes `trace`.
- **Libraries that carry the telemetry itself,** such as `h2` and `tonic`, and Tokio are left alone
  unless they are named. The first log more with each export, and Tokio writes thousands of records
  a second for tokio-console. `--logs h2=debug` names one of them.
- **An override can't be edited.** End it and make another one.
- **Whoever may use its policy can end it early,** also when someone else made it.
- **It starts within a few seconds, and ends on time.** When it is ended early, that takes up to 5
  seconds.

## On a page

    kubectl hitari ui

This serves a page on your own machine and prints its address. It shows the services of a
namespace, which levels are changed on each and for how long, and has a form to set one. It also
shows the same as a command that names the cluster, and has a button to end each.

- **It acts as you.** It uses your kubeconfig and your rights, so the cluster needs nothing more.
- **Only you can use it.** It listens on this machine only, and the address has a secret that each
  request must carry.
- **Fields or text.** The fields cover one level, some modules, and conditions joined with "all" or
  "any". "Edit as text" is for the rest: different levels for logs and traces, or any condition in CEL.
  It is checked as you type.
- **It lists the services that ask for levels.** The control service writes them in the status
  of each `TelemetryOverridePolicy`.

`kubectl hitari ui --demo` shows it with made-up services, without a cluster.

`grafana/` has an early Grafana plugin that does the same from a log line, a span, a panel or an alert.

## Try it on your machine

    demo/local.sh

This builds the image, installs Hītari and a demo shop on the local cluster of your current
context, sends the shop some orders and starts the page. `CONTEXT=orbstack demo/local.sh` uses
another context. It works with OrbStack, Docker Desktop and kind, and refuses any other. It needs
`docker`, `kubectl`, `helm` and `cargo`.
`demo/local.sh down` removes it, except the resource definitions and an empty namespace.

`examples/bookapp` does the same with a larger app that has its own Grafana, Loki and Tempo, where you
see what is raised arrive.

## Safety

- **It can hide errors.** `--logs off` holds back all log records, and `--logs shop=off` those of one
  module.
- **It has a limit.** Each output of an instance gets at most 1,000 extra records, spans and
  events on spans a second. The status says how many were skipped. `Dial::with_extra_per_second` changes it, or
  `extra_per_second` in Python.
- **What it adds can push out usual logs.** An exporter keeps records in a queue and drops what doesn't
  fit, so a slow collector loses usual records too. The status still counts what the queue drops. For
  logs, give what is added [a queue of its own](tracing/README.md#a-queue-for-extra-logs). For traces
  that isn't possible yet, so keep the limit low if the collector has little room.
- **Secrets.** Detailed levels can log passwords, tokens and personal data, and Hītari can't
  recognise them. So redact in the pipeline, as for all other logs. Standard output doesn't pass
  through that. A policy can also limit the level or leave out modules, and `Dial::with_never`, or
  `never` in Python, protects a module in the service's own code. None of this is on by default.
- **It leaves a record.** Overrides stay for 3 days after their end, but one that is ended early is
  deleted at once. The control service logs both. Who ended it is only in the audit log of
  Kubernetes.
- **The control service has few rights.** It reads the two resources, writes their status
  and deletes old ones.

| What fails | What happens |
| --- | --- |
| The control service | What is changed stays so until its end. New overrides wait. An instance that starts meanwhile has its usual level, until the service is back. |
| The Kubernetes API | The same, but instances that start still hear what was in force. |
| An instance | It takes up what is in force when it starts, from its first record on if it calls `Dial::wait`. |

## How it works

    kubectl hitari → TelemetryOverride → control service ⇄ the library in each instance

Each instance asks `POST /v1/overrides`, and says what it has in force and its usual levels:

    {"namespace": "shop", "service": "shop", "instance": "shop-7d9f-x2x4k",
     "version": "0.3.0", "usualLogs": "info,sqlx=warn", "usualTraces": "info", "overrides": [
      {"uid": "5f0c2f6e", "logsAdded": 120, "logsRemoved": 0, "spansAdded": 8,
       "spansRemoved": 0, "skipped": 0}]}

The answer has all that is in force for the service:

    {"askEvery": 5, "overrides": [{"name": "shop-dkn57", "uid": "5f0c2f6e", "endsIn": 1193.4,
     "logs": [{"target": "shop::prices", "level": "debug"}],
     "traces": [{"target": "shop::prices", "level": "debug"}], "except": [],
     "when": {"attribute": {"name": "customer.id", "is": "equal", "value": "42"}}}]}

The control service has read the CEL, so a library for another language needs no parser. `when` is
a tree of `all`, `any`, `not`, `attribute` and `target`, and `core/src/condition.rs` has all of it.
Without `when` it is about every record and span. Without `logs` or
`traces`, that one stays as usual. A service that has no such output leaves out `usualLogs` or
`usualTraces`, and says so with `"problem": {"cause": "noTraces"}`. `askEvery` and `endsIn` are in seconds. Clocks differ between
machines, so a library counts from when it asked, with a clock that nobody sets. It ends an override
after a week whatever the answer says.

If an override has a field, a level or a test that the library doesn't know, it must not follow it,
and says so with `"isRefused": true` and
`"problem": {"cause": "tooOld", "about": "share"}`. What it doesn't know could narrow the override,
and without it too much would change. It goes on with the others.

The request needs no token. So anything that can reach the control service can read which levels
are changed and for which attributes, and can claim to be an instance. Limit that with a
NetworkPolicy if it matters.

`control/src/overrides.rs` decides about overrides, and `control/src/main.rs` runs that. `core/` is
what the libraries share, `tracing/` is the one for Rust, and `python/` the one for Python.

Each package is in a layer, and depends only on the layers below. [`LAYERS.md`](LAYERS.md) has the
graph, and `cargo test` checks it. A new package needs a layer in `layers/src/lib.rs`.

## Limits

- Only Rust and Python, and only Kubernetes.
- When a service head samples its traces, an override doesn't sample more of them. So a request that
  isn't sampled gets no extra spans either. Logs are not affected.
- A Collector that drops detailed logs still does.
- Each service must know the attribute itself. A customer that only the front end knows can't be
  chosen in the services behind it.
- An added span is judged by the spans around it, as its own fields are not known in time. If a
  condition depends on those, the span is not made.
- The control service runs once. When its machine fails, Kubernetes takes a minute or two to start
  another.

## The gateway

`gateway/` is a tail sampling gateway for traces and logs whose policies change live. It is an
experiment, and work on it is paused. Nothing above needs it.

## Development

    cargo test --workspace
    tests/cluster.sh
    cd python && uv run pytest

`tests/cluster.sh` needs a kind cluster that has the images `hitari:test` and `hitari-python:test`, and the command line tool
in `target/release` or `$HITARI`. After a change to `control/src/crd.rs`, write the resources again:

    cargo run -p hitari-control --example crdgen > chart/crds/hitari.yaml

To release a version, see [`RELEASING.md`](RELEASING.md).

## License

[Apache-2.0](LICENSE)
