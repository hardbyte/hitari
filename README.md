# Hītari

Hītari is a tail sampling gateway for traces and logs, whose sampling policies change while
everything is running. Its name is a [Māori word](https://maoridictionary.co.nz/word/41222) for a
sieve.

Services export all of their telemetry. The gateway holds each trace and its logs for a few
seconds, decides whether they are sampled, and exports them whole. Its policies change through
an API, in seconds, without a deploy or a new Collector config.

In OpenTelemetry's terms, it is the second tier of a
[gateway deployment](https://opentelemetry.io/docs/collector/deploy/gateway/). A first tier of
Collectors routes each trace to one of its instances, which are called engines here.

- **Look back.** What isn't sampled is held for a while before it is deleted, so a new policy can
  still sample it. Engines hold minutes in memory, and a Tempo can hold a day of traces.
- **Preview.** Each change is first tried on recently dropped data. One that would keep too
  much is refused.
- **Turn a service up.** A boost can also raise the log and trace level inside a running
  service, for as long as it lasts.
- **Trial and rollback.** A change runs on one engine first, and is undone if that engine
  gets into trouble.

It runs on Kubernetes with an operator, or anywhere with a policy service. This is an early
preview.

## Try it

    docker compose up --build

This starts a demo shop of two services, Grafana Alloy, two engines, the policy service,
and a backend with Grafana on <http://localhost:3100>. The services log at debug level.
Keep only what is `info` or worse, except where a policy says otherwise:

    change() { curl -X "$1" "localhost:8090/$2" -H 'content-type: application/json' -d "$3"; }
    change PUT 'policies/info-logs?now=true' '{
      "owner": "me", "decides": "logs", "match": {"minSeverity": "info"}, "samplingPercentage": 100}'
    change PUT 'baseline/logs/0?now=true'

Send some traffic. Of these traces, 5% are kept, and all of their logs:

    for i in $(seq 1 500); do curl -s -H "x-customer-id: $((i % 50))" localhost:3000/orders/$i; done

Now keep all of customer 42's traces for an hour, with those from the last few minutes:

    change PUT 'policies/customer-42?lookBack=true' '{
      "owner": "me",
      "reason": "slow orders",
      "match": {"attributes": {"customer.id": "42"}},
      "samplingPercentage": 100,
      "expiresAt": '$(($(date +%s) + 3600))'}'

The reply says what the policy would have kept. `curl localhost:8090/policies` shows the
change on one engine, and after 10 seconds on both. In Grafana, look for
`{span.customer.id="42"}` in Tempo. The debug logs of those traces are in Loki.

## On Kubernetes

    helm install hitari chart -n hitari-system --create-namespace

No images are published yet. Build them from the `Dockerfile`, and set `images` in
`chart/values.yaml`. There are four resources:

| Resource | Says |
| --- | --- |
| `SamplingGateway` | which engines run, where they export to, and the baseline |
| `SamplingPolicy` | a lasting sampling policy |
| `SamplingAllowance` | what boosts may do: services, the highest percentage and level, duration, and whether someone must approve |
| `SamplingBoost` | more detail for a while, within an allowance |

`kubectl explain samplinggateway.spec` describes the fields, and `examples/` has one of each. The
operator makes a Service `<gateway>-engines` for the collector in front, which must route
by trace as `config/alloy.alloy` does.

    kubectl apply -f examples/gateway.yaml -f examples/allowances.yaml
    kubectl create -f examples/boost.yaml
    kubectl get samplingboosts --watch

A boost goes through these phases:

    Pending → PendingApproval → Trial → Active → Ended
                    ↓             ↓
                  Denied        Failed

It gets its end before it reaches an engine, and engines hold to it even when the operator
is down. A boost can't be edited, and deleting it ends it early. To approve one:

    kubectl patch samplingboost NAME --subresource=status --type=merge \
      -p '{"status": {"decision": {"approved": true, "by": "YOUR USER NAME"}}}'

Who may do what follows from verbs on the `SamplingAllowance`: `use` to ask for boosts and
`approve` to decide on them. Admission policies check them, that `requestedBy` and `by`
are true, and that nobody approves their own request.

A lasting policy that is edited goes through a trial too. If it fails, its last good
version stays, its `Applied` condition says why, and it is tried again after 10 minutes.

## Without Kubernetes

The policy service in the demo has an HTTP API instead of resources. It has no access
control, except for one `API_TOKEN` that it shares with the engines, so don't expose it.

| Request | Does |
| --- | --- |
| `GET /policies` | Shows the policies and the version on each engine |
| `PUT /policies/{id}` | Adds or replaces a policy |
| `DELETE /policies/{id}` | Removes a policy |
| `PUT /baseline/{traces or logs}/{percentage}` | Sets the share kept of what no policy matches |
| `POST /preview` | Shows what a whole policy set would keep, without applying it |
| `GET /versions` | Lists every change and how it ended |
| `POST /versions/{version}/restore` | Goes back at once, on every engine |

Changes take `?lookBack=true` to [recover what was dropped](#look-back-a-day), `?now=true` to skip the trial,
and `?force=true` to skip the limits on how much is kept.

## Policies

A policy has a `match`, a `samplingPercentage`, and a `reason`. In the HTTP API it also has
an `owner`, and optionally `expiresAt` in Unix seconds. It `decides` whole `traces`, which is
the default, or single records in `logs`. All conditions in `match` must hold:

| Condition | Holds when |
| --- | --- |
| `service` | it comes from this service |
| `attributes` | it has all of these attributes |
| `spanName` | a span has this name |
| `error` | a span has an error status, or for `false`, has none |
| `minDurationMs` | the whole trace took at least this long |
| `minSeverity` | a log record has this severity or a higher one: `trace`, `debug`, `info`, `warn`, `error` or `fatal` |
| `bodyContains` | a log record's body contains this |

For a trace, the conditions about spans must hold for one same span, and those about log
records for one same record. So a policy with `minSeverity: error` keeps each trace that
logged an error. A policy for logs can't use the conditions about spans.

What several policies match is sampled at the highest percentage of them, so their order doesn't
matter. A `SamplingBoost`, or a policy with `"boost": true`, only ever raises the percentage.
It can't hide anything, whatever it asks for. What none matches is sampled at the baseline: 5% of
traces and all logs, unless changed. A log record is sampled at the higher of its own
percentage and its trace's, so a sampled trace has all its logs.

The sampling threshold is recorded on what is sampled, so that counts can be corrected: as
`ot=th:` in the trace state of spans, and as `sampling.threshold` on log records.

## How it works

    services → Alloy, by trace ID → engines → backend
                                       ↕
                           operator or policy service

`src/policy.rs` decides, and `src/engine.rs` holds traces and logs, applies the policies and
remembers what it drops. Two engines are built on them:

- **The small engine,** `src/bin/hitari-engine.rs`, is one binary with OTLP in and out.
- **The OTel Arrow engine,** `arrow-engine/`, is a processor in
  [OpenTelemetry's Rust collector](https://github.com/open-telemetry/otel-arrow). It is
  experimental, as is that collector. To use it:
  `docker compose -f compose.yaml -f compose.arrow.yaml up --build`

`src/service.rs` rolls changes out, for the operator in `operator/` and for the policy
service. It compares each engine's version with the one it
should have, once a second, so an engine that restarts or joins catches up by itself.

## Turn a service up

By default a boost keeps more of what services send already. With `level`, it also raises the
service itself, without a restart:

    spec:
      allowanceRef: {name: look-closer}
      requestedBy: ana
      reason: prices look wrong for customer 42
      match: {service: shop, attributes: {customer.id: "42"}}
      samplingPercentage: 100
      level: trace
      targets: [shop]

Here the shop logs at trace level for everyone, but the engines keep only what belongs to
customer 42's traces, and to the few that are kept anyway. Without `targets`, all of the
service is raised, except for the libraries that send its telemetry. The allowance sets the
most detailed level with `maxLevel`, and without it no level can be raised.

The service needs `hitari-tracing`, a small library for Rust services that use `tracing`. It
is in `tracing/`, and `src/demo.rs` shows how to set it up. It asks the engines every 5
seconds, and works like this:

- **It ends by itself.** Each boost comes with its end, so the service goes back on time even
  when no engine answers.
- **It never sends less than usual.** A boost can only add.
- **It shows whether it worked.** A boost's status counts the `instances` that took up its
  level. When there are none, its message says so, such as for a service without the library.
- **It has a limit.** A filter lets through at most 1,000 events and spans a second beyond the
  usual, and says how many it skipped.
- **The console stays as it is,** unless its layer uses the filter too.

In the HTTP API, a policy can have `level` and `targets` too, if it has `"boost": true`,
`expiresAt` and `match.service`. Services ask at `GET /levels?service=NAME` on the engines'
port 8080. It needs no token, and doesn't say who asked for a boost, or why.

## Look back a day

A boost with `lookBack: true` brings back what the engines still hold in memory, which is
minutes. To go back further, let a [Tempo](https://grafana.com/docs/tempo/) hold every trace for
a day, and tell the gateway where it is:

    spec:
      lookBack:
        tempo:
          url: http://tempo:3200
          tenant: recent

The collector sends each trace there too, as `config/look-back.alloy` shows. The engines send
what they keep to `forwardTo` as before, which can be another tenant of the same Tempo.
`tests/cluster/tempo.yaml` has a tenant that keeps a day.

When a boost becomes active, one engine searches Tempo from now back to `hours` ago, 24 by
default. The policy decides about each whole trace that the search finds, and what it would have
kept goes to `forwardTo`. The boost's status shows it under `fromTempo`, and its message says when
it stopped early, and why.

- **It has a limit.** One boost brings back at most `maxTraces`, 10,000 by default. The newest
  come first.
- **Some traces can arrive twice,** if they were kept before. Tempo merges them.
- **It brings back traces only.** Tempo has no logs, so those only come from memory. A policy for
  logs, or with `minSeverity` or `bodyContains`, doesn't look in Tempo.
- **It speaks plain HTTP,** without a login.

Without Kubernetes, set `LOOK_BACK_TEMPO` of the policy service to the same fields as JSON.

## When something fails

Nothing below needs tuning. `MEMORY_MIB`, or `memoryMib` of a `SamplingGateway`, is the one
setting for how long an outage of the backend can last. It is 1024 MiB for each engine by
default.

| What fails | What happens |
| --- | --- |
| The backend | Engines hold what they keep and try again. Once half their memory is full they refuse more, and the collectors hold it. |
| An engine crashes | It loses what it had not decided on yet, about 5 seconds of its share of the traces. The collectors send the rest to the others, and it catches up when it is back. |
| An engine hangs | The same, without the loss. Changes go on without it. |
| The engine that tries a change | The trial starts again on another one. If that fails too, the change is undone. |
| The operator or policy service | Policies stay in force and boosts end on time. A trial that nobody watches ends by itself. |
| The Kubernetes API server | The same. The operator finishes a trial that is under way, but no new changes can be made. |
| The Tempo that boosts look back in | They bring back what is in memory, and say that Tempo didn't answer. Nothing else depends on it. |
| DNS | Engines go on. Changes wait. |
| The ConfigMap or Secret is broken or deleted | The operator writes it again. |

A collector sends a batch again if it isn't sure that it arrived, so some spans can arrive
twice after a failure.

These claims are tested. `tests/model.rs` goes through every order of failures during a
rollout, up to three of them. `tests/engine.rs` checks with random input that an engine loses
nothing, sends nothing twice and keeps traces whole. `tests/chaos.sh` breaks each part
on a real cluster and counts what arrives.

## Limits

- Only Rust services can be raised so far. `match` limits what is kept, not what the service does.
- An engine holds what is undecided in memory only.
- Log records wait for their trace, for up to 30 seconds, unless they are kept anyway.
- Looking back covers what fits in a quarter of an engine's memory, unless there is a Tempo.
- All spans and logs of a trace must reach the same engine. The collector's load balancing
  exporter doesn't do that for logs
  [by itself](https://github.com/open-telemetry/opentelemetry-collector-contrib/issues/53563),
  so `config/alloy.alloy` routes by an attribute. When engines are added or removed, some
  traces in flight are split between two.
- The load balancing exporter also drops what an engine doesn't take, unless it has a queue of
  its own as in `config/alloy.alloy`. That queue is in memory too.
- The operator rolls out one change at a time, so ten edits take ten trials.

## Development

    cargo test --workspace
    cargo build --release --manifest-path arrow-engine/Cargo.toml
    ENGINE=arrow ARROW_ENGINE=arrow-engine/target/release/arrow-engine cargo test --test control

`tests/cluster.sh` tests the operator on a kind cluster that has the images `hitari:test` and
`hitari-arrow:test`, and `tests/chaos.sh` breaks that cluster. After a change to
`operator/src/crd.rs`, write the resources again:

    cargo run -p hitari-operator --bin crdgen > chart/crds/hitari.yaml

`./compare.sh small 5000` and `./compare.sh arrow 5000` put each engine under the same
load. Build both first, with `--target-dir target` for the OTel Arrow one.

## License

[Apache-2.0](LICENSE)
