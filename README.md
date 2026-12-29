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
[structlog](https://www.structlog.org). It changes OpenTelemetry's logs and traces as well as standard
output. This is an early preview.

## Try it

On a local cluster, such as OrbStack, Docker Desktop or kind:

    git clone https://github.com/hardbyte/hitari && cd hitari
    demo/local.sh

This installs Hītari and a demo shop, and opens the page below. [More about the demo](docs/try-it.md)

## Use it

1. Install it in the cluster, and say who may set levels. [Install](docs/install.md)

       helm install hitari oci://ghcr.io/hardbyte/charts/hitari -n hitari-system --create-namespace

2. Give each layer of your service's telemetry a filter from a `Dial`. [Set up a service](docs/services.md)

   ```rust
   let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
   tracing_subscriber::registry()
       .with(dial.spans())
       .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
       .init();
   dial.follow("http://hitari-control.hitari-system");
   ```

3. Set a level. [Levels and conditions](docs/levels.md)

       kubectl hitari set shop --logs shop::prices=debug --when 'customer.id == "42"' --for 20m

Or run `kubectl hitari ui` for a page on your own machine, which acts with your own rights:

![The page: the services of a namespace, the levels set on them with the time left, and a form to set one](docs/images/page.png)

Detailed levels can log passwords and personal data. Read [Safety](docs/safety.md) before you use it for
a service that matters.

## Documentation

[docs/](docs/README.md) has all of it: installing, the command, permissions, what happens when something
fails, the resources and the protocol. To work on Hītari itself, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[Apache-2.0](LICENSE)
