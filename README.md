# Rheostat

Change which traces are kept while everything is running.

Services send every trace. A stage in the pipeline holds each trace for a few seconds,
decides whether to keep it, and forwards it whole. The policies it decides by change
through an API, in seconds, without a deploy or a new collector config.

- **Reach back.** A new policy can also recover matching traces that were just dropped.
- **Preview.** Each change is first tried on recently dropped traces. One that would keep
  too much is refused.
- **Canary and rollback.** A change runs on one engine first, and is undone if that
  engine gets into trouble.

This is an early preview. The API has no access control yet, so don't expose it.

## Try it

    docker compose up --build

This starts a demo shop of two services, Grafana Alloy, two engines, the policy service,
and Tempo with Grafana on <http://localhost:3100>. Send some traffic:

    for i in $(seq 1 500); do curl -s -H "x-customer-id: $((i % 50))" localhost:3000/orders/$i; done

Only 5% of those traces are kept. Now keep all of customer 42's, for an hour, with those
from the last few minutes:

    curl -X PUT 'localhost:8090/policies/customer-42?look_back=true' \
      -H 'content-type: application/json' \
      -d '{
        "owner": "me",
        "reason": "slow orders",
        "match": {"attributes": {"customer.id": "42"}},
        "keep": 100,
        "expires_at": '$(($(date +%s) + 3600))'
      }'

The reply says what the policy would have kept. `curl localhost:8090/policies` shows the
change on one engine, and after 10 seconds on both. In Grafana, look for
`{span.customer.id="42"}` in Tempo.

## Policies

A policy has an `owner`, a `reason`, a `match`, the percentage to `keep`, and optionally
`expires_at` in Unix seconds. All conditions in `match` must hold:

| Condition | Holds when |
| --- | --- |
| `service` | a span comes from this service |
| `span_name` | a span has this name |
| `error` | a span has an error status, or for `false`, has none |
| `attributes` | a span has all of these attributes |
| `min_duration_ms` | the whole trace took at least this long |

The first four must hold for one same span. A trace that several policies match is kept at
the highest percentage of them, so their order doesn't matter. One that none matches is
kept at the baseline.

## API

| Request | Does |
| --- | --- |
| `GET /policies` | Shows the policies and the version on each engine |
| `PUT /policies/{id}` | Adds or replaces a policy |
| `DELETE /policies/{id}` | Removes a policy |
| `PUT /baseline/{percentage}` | Sets the share kept of all other traces |
| `POST /preview` | Shows what a whole policy set would keep, without applying it |
| `GET /versions` | Lists every change and how it ended |
| `POST /versions/{version}/restore` | Goes back at once, on every engine |

Changes take `?look_back=true` to recover dropped traces, `?now=true` to skip the canary,
and `?force=true` to skip the limits on how much is kept.

## How it works

    services → Alloy, by trace ID → engines → backend
                                       ↕
                                 policy service

`src/policy.rs` decides, and `src/engine.rs` holds traces, applies the policies and
remembers what it drops. Two engines are built on them:

- **The small engine,** `src/bin/rheostat-engine.rs`, is one binary with OTLP in and out.
- **The OTel Arrow engine,** `arrow-engine/`, is a processor in
  [OpenTelemetry's Rust collector](https://github.com/open-telemetry/otel-arrow). It is
  experimental, as is that collector. To use it:
  `docker compose -f compose.yaml -f compose.arrow.yaml up --build`

`src/service.rs` is the policy service. It compares each engine's version with the one it
should have, once a second, so an engine that restarts or joins catches up by itself.

## Limits

- An engine holds undecided traces in memory. If it crashes, it loses the last 5 seconds.
- Reaching back covers what fits in `HISTORY_MIB`, 256 MiB by default.
- All spans of a trace must reach the same engine. When engines are added or removed, some
  traces in flight are split between two.

## Development

    cargo test
    cargo build --release --manifest-path arrow-engine/Cargo.toml
    ENGINE=arrow ARROW_ENGINE=arrow-engine/target/release/arrow-engine cargo test --test control

`./compare.sh small 5000` and `./compare.sh arrow 5000` put each engine under the same
load. Build both first, with `--target-dir target` for the OTel Arrow one.

## License

[Apache-2.0](LICENSE)
