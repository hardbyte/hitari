# Hītari for OpenTelemetry in Rust

Gives the spans that an override adds a queue of their own, so that they can't push out a service's usual
spans when the collector is slow. [`hitari-tracing`](https://github.com/hardbyte/hitari/tree/main/tracing)
adds the spans, and this is an option next to it.

    cargo add hitari-opentelemetry

```rust
use hitari_opentelemetry::SpanQueues;

let usual = BatchSpanProcessor::builder(exporter()?).build();
let added = BatchSpanProcessor::builder(exporter()?).build();
let provider = SdkTracerProvider::builder()
    .with_span_processor(SpanQueues::new(&dial, usual, added))
    .build();
let traces = tracing_opentelemetry::layer()
    .with_tracer(provider.tracer("shop"))
    .with_level(true);
tracing_subscriber::registry()
    .with(dial.spans())
    .with(traces.with_filter(dial.traces()))
    .init();
```

- **The layer needs `with_level(true)`.** The level and the target of a span say whether it is a usual one.
  Without the level, all spans count as usual, and the service logs a warning.
- **Both kinds are in the same traces.** When an added span is dropped, a usual one inside it has a parent
  that is missing.
- **If the filter is from `Dial::traces_with`,** give the same levels to `SpanQueues::with_usual`.
- **When the service stops, the usual spans are sent first.**
- **This version is for `opentelemetry_sdk` 0.33.** The SDK often changes, which is why this is a crate of
  its own.

For logs, see [`hitari-tracing`](https://github.com/hardbyte/hitari/tree/main/tracing#a-queue-for-what-overrides-add).

## What it prevents

Measured on 2026-12-24 with Grafana Alloy 1.23, which took a second for each batch. The service made 400 usual
spans a second for 40 seconds, and an override added 1,000 a second. Each number is from one run:

| | Usual spans lost | Most memory of the service |
| --- | --- | --- |
| Without an override | 0% | 8 MB |
| One queue for all | 60% | 11 MB |
| `SpanQueues` | 0% | 15 MB |

`opentelemetry/bench/run.sh` measures it again.
