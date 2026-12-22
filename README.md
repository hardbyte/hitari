# Hītari

Hītari changes which traces and logs are kept while everything is running. Its name is a
[Māori word](https://maoridictionary.co.nz/word/41222) for a sieve.

Services send everything. A stage in the pipeline holds each trace and its logs for a few
seconds, decides whether to keep them, and forwards them whole. The policies it decides by
change through an API, in seconds, without a deploy or a new collector config.

- **Reach back.** A new policy can also recover matching traces and logs that were just
  dropped.
- **Preview.** Each change is first tried on recently dropped data. One that would keep too
  much is refused.
- **Trial and rollback.** A change runs on one engine first, and is undone if that engine
  gets into trouble.

This is an early preview. The API has no access control yet, so don't expose it.

## Try it

    docker compose up --build

This starts a demo shop of two services, Grafana Alloy, two engines, the policy service,
and a backend with Grafana on <http://localhost:3100>. The services log at debug level.
Keep only what is `info` or worse, except where a policy says otherwise:

    change() { curl -X "$1" "localhost:8090/$2" -H 'content-type: application/json' -d "$3"; }
    change PUT 'policies/info-logs?now=true' '{
      "owner": "me", "decides": "logs", "match": {"min_severity": "info"}, "keep": 100}'
    change PUT 'baseline/logs/0?now=true'

Send some traffic. Of these traces, 5% are kept, and all of their logs:

    for i in $(seq 1 500); do curl -s -H "x-customer-id: $((i % 50))" localhost:3000/orders/$i; done

Now keep all of customer 42's traces for an hour, with those from the last few minutes:

    change PUT 'policies/customer-42?look_back=true' '{
      "owner": "me",
      "reason": "slow orders",
      "match": {"attributes": {"customer.id": "42"}},
      "keep": 100,
      "expires_at": '$(($(date +%s) + 3600))'}'

The reply says what the policy would have kept. `curl localhost:8090/policies` shows the
change on one engine, and after 10 seconds on both. In Grafana, look for
`{span.customer.id="42"}` in Tempo. The debug logs of those traces are in Loki.

## Policies

A policy has an `owner`, a `reason`, a `match`, the percentage to `keep`, and optionally
`expires_at` in Unix seconds. It `decides` whole `traces`, which is the default, or single
records in `logs`. All conditions in `match` must hold:

| Condition | Holds when |
| --- | --- |
| `service` | it comes from this service |
| `attributes` | it has all of these attributes |
| `span_name` | a span has this name |
| `error` | a span has an error status, or for `false`, has none |
| `min_duration_ms` | the whole trace took at least this long |
| `min_severity` | a log record is this severe or worse: `trace`, `debug`, `info`, `warn`, `error` or `fatal` |
| `body_contains` | a log record's text contains this |

For a trace, the conditions about spans must hold for one same span, and those about log
records for one same record. So a policy with `min_severity: error` keeps each trace that
logged an error. A policy for logs can't use the conditions about spans.

What several policies match is kept at the highest percentage of them, so their order
doesn't matter. What none matches is kept at the baseline: 5% of traces and all logs, unless
changed. A log record is kept at the higher of its own percentage and its trace's, so a kept
trace has all its logs.

The percentage is recorded on what is kept, so that counts can be corrected: as `ot=th:` in
the trace state of spans, and as `sampling.threshold` on log records.

## API

| Request | Does |
| --- | --- |
| `GET /policies` | Shows the policies and the version on each engine |
| `PUT /policies/{id}` | Adds or replaces a policy |
| `DELETE /policies/{id}` | Removes a policy |
| `PUT /baseline/{traces or logs}/{percentage}` | Sets the share kept of what no policy matches |
| `POST /preview` | Shows what a whole policy set would keep, without applying it |
| `GET /versions` | Lists every change and how it ended |
| `POST /versions/{version}/restore` | Goes back at once, on every engine |

Changes take `?look_back=true` to recover what was dropped, `?now=true` to skip the trial,
and `?force=true` to skip the limits on how much is kept.

## How it works

    services → Alloy, by trace ID → engines → backend
                                       ↕
                                 policy service

`src/policy.rs` decides, and `src/engine.rs` holds traces and logs, applies the policies and
remembers what it drops. Two engines are built on them:

- **The small engine,** `src/bin/hitari-engine.rs`, is one binary with OTLP in and out.
- **The OTel Arrow engine,** `arrow-engine/`, is a processor in
  [OpenTelemetry's Rust collector](https://github.com/open-telemetry/otel-arrow). It is
  experimental, as is that collector. To use it:
  `docker compose -f compose.yaml -f compose.arrow.yaml up --build`

`src/service.rs` is the policy service. It compares each engine's version with the one it
should have, once a second, so an engine that restarts or joins catches up by itself.

## Limits

- An engine holds what is undecided in memory. If it crashes, it loses the last 5 seconds.
- Log records wait for their trace, for up to 30 seconds, unless they are kept anyway.
- Reaching back covers what fits in `HISTORY_MIB`, 256 MiB by default.
- All spans and logs of a trace must reach the same engine. The collector's load balancing
  exporter doesn't do that for logs
  [by itself](https://github.com/open-telemetry/opentelemetry-collector-contrib/issues/53563),
  so `config/alloy.alloy` routes by an attribute. When engines are added or removed, some
  traces in flight are split between two.

## Development

    cargo test
    cargo build --release --manifest-path arrow-engine/Cargo.toml
    ENGINE=arrow ARROW_ENGINE=arrow-engine/target/release/arrow-engine cargo test --test control

`./compare.sh small 5000` and `./compare.sh arrow 5000` put each engine under the same
load. Build both first, with `--target-dir target` for the OTel Arrow one.

## License

[Apache-2.0](LICENSE)
