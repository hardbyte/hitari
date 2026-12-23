# hitari-tracing

Turns the logs and spans of a running service up for a while, without a restart. It is the Rust
library of [Hītari](https://github.com/hardbyte/hitari), for services that use [`tracing`](https://docs.rs/tracing). This is an
early preview.

    cargo add hitari-tracing tracing tracing-subscriber

Give each layer that writes a filter from the service's `Dial`:

```rust
use hitari_tracing::Dial;
use tracing_subscriber::prelude::*;

let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
tracing_subscriber::registry()
    .with(dial.spans())
    .with(tracing_subscriber::fmt::layer().with_filter(dial.filter()))
    .init();
dial.follow("http://hitari-control.hitari-system");
```

`shop` is the name to raise it by. The second argument is the usual level, in the syntax of
`RUST_LOG` but without its conditions on spans.

Then raise one module, for one customer, for 20 minutes:

    kubectl hitari up shop --target shop::prices --where customer.id=42 --for 20m --reason "wrong prices"

This needs Hītari's control service in the cluster. The [main README](https://github.com/hardbyte/hitari#readme) says how to set
that up. While nothing is raised, the usual levels hold and nothing is added.

## Good to know

- **Detailed levels can log passwords, tokens and personal data.** Redact them in your pipeline, or
  name the modules that nobody may raise with `Dial::with_never`.
- **Each filter lets at most 1,000 extra events and spans through a second.**
  `Dial::with_extra_per_second` changes that.
- **`Dial::wait` helps with a service that fails as it starts.** It waits for the first answer of the
  control service, so the start can be raised too.
- **OpenTelemetry layers work the same way.** Give each a `dial.filter()` of its own.
