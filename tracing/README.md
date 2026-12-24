# hitari-tracing

Sets the levels of a running service's logs and traces for a while, without a restart. It is the Rust
library of [Hītari](https://github.com/hardbyte/hitari), for services that use [`tracing`](https://docs.rs/tracing). This is an
early preview.

    cargo add hitari-tracing tracing tracing-subscriber

Give each layer a filter from the service's `Dial`:

```rust
use hitari_tracing::Dial;
use tracing_subscriber::prelude::*;

let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
tracing_subscriber::registry()
    .with(dial.spans())
    .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
    // .with(tracing_opentelemetry::layer().with_tracer(tracer).with_filter(dial.traces()))
    .init();
dial.follow("http://hitari-control.hitari-system");
```

`shop` is the name to change it by. The second argument is the usual level, in the syntax of
`RUST_LOG` but without its conditions on spans.

- **`dial.logs()` is for a layer that writes or exports logs,** such as `fmt` or OpenTelemetry's bridge
  for logs. `--logs` changes it, and never the traces.
- **`dial.traces()` is for a layer that exports traces.** `--traces` changes which spans it makes and which
  events it puts on them, and never the logs.

Each layer needs its own. Then get more from one module, for one customer, for 20 minutes:

    kubectl hitari set shop --logs shop::prices=debug --when 'customer.id == "42"' --for 20m

This needs Hītari's control service in the cluster. [Install](https://github.com/hardbyte/hitari/blob/main/docs/install.md) says how
to set that up. Without an override, the usual levels hold.

## Good to know

- **Detailed levels can log passwords, tokens and personal data.** Redact them in your pipeline, or
  name the modules that nobody may change with `Dial::with_never`.
- **Each filter lets at most 1,000 extra events and spans through a second.**
  `Dial::with_extra_per_second` changes that.
- **`Dial::wait` helps with a service that fails as it starts.** It waits for the first answer of the
  control service, so it can change the level of the start too.
- **Remove an `EnvFilter` that is for all layers.** It would drop what an override adds.
- **The usual spans always stay in logs,** as they say where a record belongs. In traces, a level can
  hold them back. The spans inside then belong to the one around it.

## A queue for extra logs

OpenTelemetry's batch exporter has room for 2,048 records, and drops the rest. When the collector is
slow, the extra records of an override can take the place of usual ones. To prevent that, export
them through a second provider, which has its own queue:

```rust
let usual = SdkLoggerProvider::builder().with_batch_exporter(exporter()?).build();
let extra = SdkLoggerProvider::builder().with_batch_exporter(exporter()?).build();
tracing_subscriber::registry()
    .with(dial.spans())
    .with(OpenTelemetryTracingBridge::new(&usual).with_filter(dial.logs().without_extra()))
    .with(OpenTelemetryTracingBridge::new(&extra).with_filter(dial.logs().only_extra()))
    .init();
```

Give both the same resource. This is for logs only. For traces, the spans of both layers would have
to end up in the same trace, and OpenTelemetry's layer can't do that.
