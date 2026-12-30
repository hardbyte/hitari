# Hītari

Hītari changes the log and trace levels of a running service for a while, then puts them back.
Nothing is restarted or redeployed. It is named after the
[Māori word](https://maoridictionary.co.nz/word/41222) for a sieve.

![A terminal: one customer's price calculations appear in a shop's logs for a minute, then stop](docs/images/levels.gif)

- **As narrow as you like.** Pick a module, a customer, or any condition on a log record or a span.
  The service itself decides what to write, so a busy one doesn't write everyone's detail.
- **More or less.** Turn detail on, or hold back what is too noisy.
- **It confirms.** You see how many instances did it, and how much that added or held back.
- **It always ends.** Each instance knows the end time, and needs nobody to tell it.
- **It needs little permission.** Whoever may set a level can't change anything else.

**[See it work](https://hardbyte.github.io/hitari/)**, with a guide to OpenTelemetry for Rust.

It works on Kubernetes, for Rust services that use [`tracing`](https://docs.rs/tracing) and Python
services that use `logging`, [loguru](https://loguru.readthedocs.io) or
[structlog](https://www.structlog.org). There is also a library for [Blood](blood/README.md). It changes OpenTelemetry's logs and traces as well as standard
output. This is an early preview.

## Try it

See [the page](docs/command.md#the-page) with made-up services. This needs no cluster, and changes nothing.
On a Mac with Apple silicon:

    curl -fsSL https://github.com/hardbyte/hitari/releases/latest/download/kubectl-hitari-aarch64-apple-darwin.tar.gz |
        tar xz kubectl-hitari
    ./kubectl-hitari ui --demo

[Try it](docs/try-it.md) has the same for other machines, and a demo shop for a local cluster, where you see
real logs change.

## Use it

1. Install it in the cluster. This needs Kubernetes 1.30 or later. [Install](docs/install.md)

       helm install hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system --create-namespace

2. Say what may be changed, and by whom. **Without this, no level can be set.** [Permissions](docs/permissions.md)

       kubectl apply -n shop -f https://raw.githubusercontent.com/hardbyte/hitari/main/examples/policies.yaml
       kubectl create rolebinding levels --role=hitari-requester --user=ana -n shop

3. Give each layer of your service's telemetry a filter from a `Dial`. [Set up a service](docs/services.md)

   ```rust
   let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
   tracing_subscriber::registry()
       .with(dial.spans())
       .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
       .init();
   dial.follow("http://hitari-control.hitari-system");
   ```

4. Set a level, with [the command line tool](docs/install.md#4-the-command-line-tool).
   [Levels and conditions](docs/levels.md)

       kubectl hitari set shop --logs shop::prices=debug --when 'customer.id == "42"' --for 20m

Or run `kubectl hitari ui` for a page on your own machine, which acts with your own rights:

![The page: the services of a namespace, the levels set on them with the time left, and a form to set one](docs/images/page.png)

Detailed levels can log passwords and personal data. Read [Safety](docs/safety.md) before you use it for
a service that matters.

## Documentation

[docs/](docs/README.md) has all of it: installing, the command, permissions, what happens when something
fails, the resources and the protocol. [Hītari and other ways](docs/comparison.md) says when to use something
else, such as `RUST_LOG`, a filter in the Collector or tail sampling. To work on Hītari itself, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[Apache-2.0](LICENSE)
