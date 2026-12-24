# The filter

This filters logs and traces between a service and the collector. The service needs no library, and sends
everything. The filter holds back all but the usual levels, and follows the same `TelemetryOverride`s as the
libraries. It is an **experiment**, to find out whether Hītari should work this way.

    service (all levels) → OTLP → filter → OTLP → collector

    LISTEN=0.0.0.0:4327 OTLP_ENDPOINT=http://collector:4317 \
    HITARI_URL=http://hitari-control.hitari-system cargo run --release -p hitari-filter

A service says its usual levels in `OTEL_RESOURCE_ATTRIBUTES`, as `hitari.usual_logs` and
`hitari.usual_traces`. A comma in a value is written as `%2C`. The SDK for Rust doesn't
read that, so there a value has one level only. Without them, it is `USUAL`,
which is `info` unless set. The service is found by `service.name` and `k8s.namespace.name`.

## What it can't do

- **A condition on an attribute of a span finds no log records,** as a record doesn't carry the attributes of
  the spans around it. It does work if the service copies them to its records. OpenTelemetry's appender for
  `tracing` can do that, with an experimental feature.
- **Holding back a span in the middle of a trace leaves those in it without their parent.** A library gives them
  the parent around it. The filter can't, as a span is sent after the spans in it.
- **Spans have no level.** One without the attribute `level` counts as `info`.
- **The status counts the filter, and not the service's instances.** The limit of 1,000 extra records a second
  is for all of them together.
- **A service must not have a library too.** With a condition on a span, the filter drops what the library let
  through.

## What it costs

Measured on 2026-12-24 with OpenTelemetry 0.33 for Rust and 1.46 for Python, on a virtual machine with 4 processors.
Each request writes one usual record and two usual spans, one detailed span, and some records at `debug`.
Each number is from one run of 8 seconds, so differences of a few percent mean nothing.

Processor time of the service, for each request:

| Records at `debug` | Rust, library | Rust, everything | Python, library | Python, everything |
| --- | --- | --- | --- | --- |
| 0 | 100 µs | 106 µs | 550 µs | 613 µs |
| 10 | 91 µs | 196 µs | 563 µs | 1,188 µs |
| 50 | 103 µs | 544 µs | 625 µs | 3,250 µs |

- **A record that nobody wants costs about 9 µs in Rust and 53 µs in Python,** and about 380 bytes. The filter
  takes about 4 µs more for it.
- **Response times** hardly change in Rust. In Python, with 50 records, the median went from 2.4 to 4.2 ms.
- **At `trace`, a service can feed itself.** Its exporter logs each export at that level. An idle service
  without exclusions for `h2`, `hyper` and `tonic` used a whole processor and sent about 75 MB a second.

Usual log records that were lost, in Rust at 500 requests and 5,000 `debug` records a second:

| The collector answers after | Library | Library, with an override for all | Everything | Everything, two queues |
| --- | --- | --- | --- | --- |
| 0 ms | 0% | 0% | 0% | 0% |
| 200 ms | 0% | 0% | 52% | 0% |
| 1,000 ms | 0% | 41% | 87% | 0% |

The last has a queue of its own for what is below `info`. That is a change in the service's setup.

With an override for one customer, whose id is on a span, 400 records were wanted. The library added all 400.
The filter added none, or all 400 when the service copied the attribute to its records.

## Measure again

    cargo build --release -p hitari-filter --bins --examples
    python3 filter/bench/run.py cost       # or detail, slow, override or idle

It needs Linux, 4 processors and free ports. For Python, add `--python` with one that has `hitari`,
`opentelemetry-sdk`, `opentelemetry-exporter-otlp-proto-grpc` and `opentelemetry-instrumentation-logging`.
