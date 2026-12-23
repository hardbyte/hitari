# Hītari

Hītari sets the log and trace levels of a running service for a while. Then the service goes back
to its usual levels by itself. Nothing is restarted or redeployed. Its name is a
[Māori word](https://maoridictionary.co.nz/word/41222) for a sieve.

    $ kubectl hitari set shop --level debug --target shop::prices --where customer.id=42 --for 20m
    In shop on staging (https://staging.example.com:6443/)
    Made shop-dkn57. End it early with: kubectl hitari end shop-dkn57 --context staging -n shop
    Active: tells the service
    Active: in force on 2 of 2 instances
    It ends in 19m 55s.

- **One module, one customer, or all of a service.** What to write is chosen inside the service,
  so a busy one doesn't write everyone's detail.
- **It confirms.** You see how many instances did it, how much it added, and why it had no effect.
- **It always ends.** Each instance knows the end time, and needs nobody to tell it.
- **It needs little permission.** Whoever may set a level can't change anything else.
- **Any output.** Standard output, OpenTelemetry logs and traces, and whatever else uses
  `tracing` in Rust, or `logging` or loguru in Python.

It works for Rust services on Kubernetes that use [`tracing`](https://docs.rs/tracing), and for
Python services that use `logging` or [loguru](https://loguru.readthedocs.io). This is an early
preview. To see it before you set anything up,
[try it on your machine](#try-it-on-your-machine).

## Set up a service

Add [`hitari-tracing`](tracing/README.md), and give each layer that writes a filter from its `Dial`:

    use hitari_tracing::Dial;
    use tracing_subscriber::prelude::*;

    let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
    tracing_subscriber::registry()
        .with(dial.spans())
        .with(tracing_subscriber::fmt::layer().with_filter(dial.filter()))
        .with(tracing_opentelemetry::layer().with_tracer(tracer).with_filter(dial.filter()))
        .init();
    dial.follow("http://hitari-control.hitari-system");

`shop` is the name to raise it by, best the same as its `service.name`. The usual level is in the
syntax of `RUST_LOG`, but without its conditions on spans. The address is that of the control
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

A `TelemetryPolicy` says what may be raised in its namespace. Without one, nothing can be. For
services in the namespace `shop`:

    kubectl apply -n shop -f https://raw.githubusercontent.com/hardbyte/hitari/main/examples/policies.yaml

| Field | Says | Default |
| --- | --- | --- |
| `services` | which services | all in the namespace |
| `maxLevel` | the most detailed level | `trace` |
| `except` | modules to leave alone | none |
| `duration.default`, `duration.max` | how long, at most 7 days | `30m`, `8h` |
| `maxActiveEach` | how many overrides one person can have at a time. More wait. | 5 |
| `approval.mode` | `Required` if someone else must approve | `Automatic` |
| `approval.within` | how long a request can wait before it is denied | `15m` |

So `spec: {}` lets whoever may use it raise anything to any level. Deleting a policy, or making it
stricter, ends the overrides that it no longer allows.

Who may do what follows from verbs on the `TelemetryPolicy`: `use` to raise services, and `approve`
to decide on requests. `examples/policies.yaml` has a role for each. Bind them to whoever needs
them:

    kubectl create rolebinding raise --role=hitari-requester --user=ana -n shop

## Set a level

`kubectl hitari set` makes a `TelemetryOverride`, like the one in `examples/override.yaml`. An alert,
a script or an agent can make it too, and `status` says what became of it. `kubectl hitari list`
shows them, with who made each and when it ends.

- **It changes the cluster of your current context,** and prints which that is. `--context` names
  another one. Options come after `hitari`, as kubectl takes none before the name of a plugin.
- **A reason is optional.** `--reason` keeps one for whoever finds the override later.
- **For now it only adds detail.** A service that already writes more than the level goes on doing so.

- **An override can't be edited.** End it and make another one.
- **Only whoever made it, or an approver, can end it early.**
- **Without a module, it raises all of them,** except the libraries that carry the telemetry
  itself, such as `h2` and `tonic`, and Tokio. The first log more with each export, and Tokio
  writes thousands of records a second for tokio-console. `--target h2` raises one of them.
- **An attribute is a field of an event, or of a span around it.** With several, an event and the
  spans around it must have all of them between them.
- **It covers requests that start after it.** The attributes of older spans are not known.
- **It starts within a few seconds, and ends on time.** When it is ended early, that takes up to 5
  seconds.

## On a page

    kubectl hitari ui

This serves a page on your own machine and prints its address. It shows the services of a
namespace, which levels are changed on each and for how long, and has a form to set one. It also
shows the same as a command that names the cluster, and has the buttons to end, approve and deny.

- **It acts as you.** It uses your kubeconfig and your rights, so the cluster needs nothing more.
- **Only you can use it.** It listens on this machine only, and the address has a secret that each
  request must carry.
- **It lists the services that ask what to raise.** The control service writes them in the status
  of each `TelemetryPolicy`.

`kubectl hitari ui --demo` shows it with made-up services, without a cluster.

## Try it on your machine

    demo/local.sh

This builds the image, installs Hītari and a demo shop on the local cluster of your current
context, sends the shop some orders and starts the page. `CONTEXT=orbstack demo/local.sh` uses
another context. It works with OrbStack, Docker Desktop and kind, and refuses any other. It needs
`docker`, `kubectl`, `helm` and `cargo`.
`demo/local.sh down` removes it, except the resource definitions and an empty namespace.

## Safety

- **It only adds.** The usual level is always written.
- **It has a limit.** Each output of an instance gets at most 1,000 extra events and spans a
  second. The status says how many were skipped. `Dial::with_extra_per_second` changes it, or
  `extra_per_second` in Python.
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
| The control service | What is raised stays so until its end. New overrides wait. An instance that starts meanwhile has its usual level, until the service is back. |
| The Kubernetes API | The same, but instances that start still hear what was in force. |
| An instance | It takes up what is in force when it starts, from its first record on if it calls `Dial::wait`. |

## How it works

    kubectl hitari → TelemetryOverride → control service ⇄ the library in each instance

Each instance asks `POST /overrides` every 5 seconds, and says what it has in force:

    {"namespace": "shop", "service": "shop", "instance": "shop-7d9f-x2x4k",
     "overrides": [{"name": "shop-dkn57", "added": 120, "skipped": 0}]}

The answer has all that is in force for the service:

    {"overrides": [{"name": "shop-dkn57", "level": "debug", "targets": ["shop::prices"], "except": [],
     "attributes": {"customer.id": "42"}, "expiresAt": 1798000000}]}

A library for another language only has to do the same. If an override has a field that the library
doesn't know, it must not follow it, and says so in `problem`. The field could narrow the override,
and without it too much would be raised.

The request needs no token. So anything that can reach the control service can read which levels
are raised and for which attributes, and can claim to be an instance. Limit that with a
NetworkPolicy if it matters.

`control/src/overrides.rs` decides about overrides, and `control/src/main.rs` runs that. `core/` is
what the libraries share, `tracing/` is the one for Rust, and `python/` the one for Python.

Each package is in a layer, and depends only on the layers below. [`LAYERS.md`](LAYERS.md) has the
graph, and `cargo test` checks it. A new package needs a layer in `layers/src/lib.rs`.

## Limits

- Only Rust and Python, and only Kubernetes.
- When a service head samples its traces, an override doesn't sample more of them. Logs are not
  affected.
- A Collector that drops detailed logs still does.
- Each service must know the attribute itself. A customer that only the front end knows can't be
  chosen in the services behind it.
- A raised span is judged by the spans around it, as its own fields are not known in time.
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
