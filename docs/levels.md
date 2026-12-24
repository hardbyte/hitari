# Levels and conditions

What an override can ask for. The [README](../README.md) says how to set up a service and the cluster.

    kubectl hitari set shop --logs shop::prices=debug --when 'customer.id == "42"' --for 20m

These are the fields `logs`, `traces` and `when` of a `TelemetryOverride` too.

## What to change

`--logs` and `--traces` say what to change. Use one of them, or both:

| | `--logs` | `--traces` |
| --- | --- | --- |
| Is about | log records, on standard output and in OpenTelemetry logs | spans, and the events that are put on them |
| `debug` | adds the records at `debug` | adds the spans at `debug`, and puts the events at `debug` on them |
| `off` | holds back all records | makes no spans, so there are no traces |
| Never changes | what is traced | what is logged |
| Left out | logs stay as usual | traces stay as usual |

- **`tracing` in Rust has events and spans.** An event usually goes to both: it is a log record, and it
  is on its span in the trace. `--logs` decides about the first, and `--traces` about the second.
- **Holding back spans can break a trace.** The spans inside of one that is held back belong to the one
  around it. If that is the outermost span of a service, the trace falls apart there. So lower the
  traces of single modules, and not of all.
- **In Python, spans have no level of their own.** Usual ones count as `info`, and those that the
  service sets apart as too detailed count as `debug`. [`python/README.md`](../python/README.md) says how to
  set up both.
- **A service can have only one of the two,** such as logs but no traces. Then the command and the status
  say so. `kubectl hitari services` shows the usual levels of both for each service, from the status of
  the `TelemetryOverridePolicy`.

## Levels

Both are in the syntax of `RUST_LOG`:

| Levels | Means |
| --- | --- |
| `debug` | everything at `debug` |
| `shop::prices=trace,sqlx=debug` | more from two modules, and the usual from others |
| `debug,shop::noisy=off` | everything at `debug`, and nothing from one module |
| `sqlx=warn` | less from one module |

A name is the start of a target, and the longest one that fits decides.

## Conditions

`--when` says for which records and spans, in [CEL](https://cel.dev):

| Condition | Holds for |
| --- | --- |
| `customer.id == "42"` | one customer |
| `region in ["eu", "uk"] && !has(cache.hit)` | two regions, without what came from the cache |
| `order.total > 500 \|\| message.contains("timeout")` | large orders, and any message about a timeout |
| `target.startsWith("sqlx") \|\| customer.id == "42"` | all of one module, and all of one customer |

- **A name is an attribute:** a field of the record, or of a span around it. `target` is the module,
  and `message` is the text. Write `attributes["x-tenant"]` for a name that CEL can't.
- **It can use** `&&`, `||`, `!`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `in`, `has`, `startsWith`,
  `endsWith` and `contains`. The rest of CEL is refused, as the services check the condition for each
  record.
- **An attribute that isn't there** makes a comparison neither true nor false, as in CEL. So
  `customer.id != "42"` doesn't hold where no customer is known. Add `|| !has(customer.id)` for that.
- **Text and numbers are the same,** unlike in CEL: `customer.id == 42` and `customer.id == "42"` both
  find either. If a record and the spans around it have several values, one that fits is enough.
- **It covers requests that start after it.** The attributes of older spans are not known.

## In general

- **Of several overrides, the one that asks for the most detail wins,** wherever they are about the
  same record. So nobody can hide what someone else looks for.
- **`debug` can also mean less,** for a module that usually writes `trace`.
- **Libraries that carry the telemetry itself,** such as `h2` and `tonic`, and Tokio are left alone
  unless they are named. The first log more with each export, and Tokio writes thousands of records
  a second for tokio-console. `--logs h2=debug` names one of them.
- **An override can't be edited.** End it and make another one. To end one without the command, set
  `spec.endedBy` to your own user name:
  `kubectl patch telemetryoverride shop-dkn57 --type=merge -p '{"spec": {"endedBy": "ana"}}'`
- **Whoever may use its policy can end it early,** also when someone else made it.
- **`kubectl hitari list --ended` has it for 3 days after its end,** with who ended it early.
- **`set` waits up to 15 seconds for a first effect,** once every instance has confirmed. Then it says
  what the override did so far. `--watch 0s` doesn't wait, such as in a script.
- **`set` ends the override again if no instance of the service runs** within `--wait`, which is 30
  seconds by default. To set a level for a service that starts later, use a longer one.
- **A reason is optional.** `--reason` keeps one for whoever finds the override later.
