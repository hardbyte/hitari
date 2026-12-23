# hitari-tracing

Turns the logs and spans of a running service up for a while, without a restart. It is the Rust
library of [Hītari](https://github.com/hardbyte/hitari), for services that use [`tracing`](https://docs.rs/tracing). This is an
early preview.

    cargo add hitari-tracing

Give each layer that writes a filter from the service's `Dial`:

```rust
let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
tracing_subscriber::registry()
    .with(dial.spans())
    .with(tracing_subscriber::fmt::layer().with_filter(dial.filter()))
    .init();
dial.follow("http://hitari-control.hitari-system");
```

Then raise one module, for one customer, for 20 minutes:

    kubectl hitari up shop --target shop::prices --where customer.id=42 --for 20m --reason "wrong prices"

This needs Hītari's control service in the cluster. The [main README](https://github.com/hardbyte/hitari#readme) says how to set
that up. While nothing is raised, the usual levels hold and nothing is added.
