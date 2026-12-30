# Set up a service

A service makes one `Dial`. It gives each output of its telemetry a filter, and follows the control
service. Until someone sets a level, the usual ones hold.

Three things are the same in each language:

- **The name,** `shop` below, is what people set levels by. It is best the same as the service's
  `service.name`.
- **The address** is that of the control service. This one is right if you [installed](install.md) it as
  `hitari` in `hitari-system`.
- **The namespace** is that of the pod. `POD_NAMESPACE` sets another one.

## Rust

    cargo add hitari-tracing tracing tracing-subscriber

Use `dial.logs()` for a layer that writes or exports logs, and `dial.traces()` for one that exports
traces:

```rust
use hitari_tracing::Dial;
use tracing_subscriber::prelude::*;

let dial = Dial::new("shop", "info,sqlx=warn".parse()?);
tracing_subscriber::registry()
    .with(dial.spans())
    .with(tracing_subscriber::fmt::layer().with_filter(dial.logs()))
    .with(tracing_opentelemetry::layer().with_tracer(tracer).with_filter(dial.traces()))
    .init();
dial.follow("http://hitari-control.hitari-system");
```

- **The usual level is in the syntax of `RUST_LOG`,** but without its conditions on spans.
- **Remove an `EnvFilter` that is for all layers.** It would drop what an override adds.

[`demo/src/lib.rs`](../demo/src/lib.rs) is a full example, and
[`tracing/README.md`](../tracing/README.md) has the options.

## Python

    pip install hitari

```python
import logging
from hitari import Dial

logging.basicConfig(level=logging.INFO)
dial = Dial("shop")
dial.attach_logging()
dial.follow("http://hitari-control.hitari-system")
```

[`python/README.md`](../python/README.md) says how to do this with loguru, structlog and OpenTelemetry's
traces, and has the options.

## Blood

The filter is a layer of `std.Log`, after the sinks:

```blood
let dial = hitari.Dial.new("shop", "info,sql=warn")?
defer dial.close()
provide { std.sys.Host, std.tasks.PoolTasks, std.Log.Null, log.Stderr(log.Stderr.Config { min_level: .Trace }) } {
    hitari.follow(dial, "http://hitari-control.hitari-system") { =>
        provide { hitari.Filter(dial) } { serve()? }
    }
}
```

[`blood/README.md`](../blood/README.md) says how to add the package, and what it doesn't have yet.

## A queue for what overrides add

If the service exports with OpenTelemetry, give what overrides add a queue of its own. Otherwise it can
push out usual records and spans when the collector is slow. This takes a few lines:

- **Rust:** [`tracing/README.md`](../tracing/README.md#a-queue-for-what-overrides-add)
- **Python:** [`python/README.md`](../python/README.md#a-queue-for-what-overrides-add)

Logs that only go to standard output don't need it.

## Check it

    kubectl hitari services -n shop

This lists the service with its usual levels, a few seconds after it starts. If it isn't there, see
[Troubleshooting](troubleshooting.md#the-service-isnt-listed).

An override can also show how a service starts. For that, call `Dial::wait` after `follow`, or
`dial.wait` in Python. It waits for the first answer of the control service.
