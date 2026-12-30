# Protocol

    kubectl hitari → TelemetryOverride → control service ⇄ the library in each instance

This page is for writing a library in another language. The ones for Rust and Python share the crate in
[`core/`](../core), which does all of this. The one for [Blood](../blood/README.md) does it by itself, so it is an
example to follow.

## Asking

Each instance asks `POST /v1/overrides`, and says what it has in force and its usual levels:

```json
{"namespace": "shop", "service": "shop", "instance": "shop-7d9f-x2x4k",
 "version": "0.3.0", "usualLogs": "info,sqlx=warn", "usualTraces": "info", "overrides": [
  {"uid": "5f0c2f6e", "logsAdded": 120, "logsRemoved": 0, "spansAdded": 8,
   "spansRemoved": 0, "skipped": 0}]}
```

A service that has no output for logs or for traces leaves out `usualLogs` or `usualTraces`. For an
override that asks for it anyway, it says so with `"problem": {"cause": "noTraces"}`.

The request needs no token. See [Safety](safety.md#the-network).

## The answer

It has all that is in force for the service:

```json
{"askEvery": 5, "overrides": [{"name": "shop-dkn57", "uid": "5f0c2f6e", "endsIn": 1193.4,
 "logs": [{"target": "shop::prices", "level": "debug"}],
 "traces": [{"target": "shop::prices", "level": "debug"}], "except": [],
 "when": {"attribute": {"name": "customer.id", "is": "equal", "value": "42"}}}]}
```

- **`askEvery` and `endsIn` are in seconds.** Clocks differ between machines, so a library counts from when
  it asked, with a clock that nobody sets. It ends an override after a week whatever the answer says.
- **Without `logs` or `traces`,** that one stays as usual.
- **`when` is a tree** of `all`, `any`, `not`, `attribute` and `target`. The control service has read the CEL,
  so a library needs no parser. Without `when`, it is about every record and span.
  [`core/src/condition.rs`](../core/src/condition.rs) has all of the tree.
- **Without an answer,** what is in force stays so until its end.

## What a library doesn't know

If an override has a field, a level or a test that the library doesn't know, it must not follow it. What it
doesn't know could narrow the override, and without it too much would change. It says so, and goes on with
the others:

```json
{"uid": "5f0c2f6e", "isRefused": true, "problem": {"cause": "tooOld", "about": "share"}}
```
