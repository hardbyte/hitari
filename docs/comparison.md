# Hītari and other ways

Each of these can get you more detail, or less. Often the simplest one is enough.

| | Without a restart | Gets detail that the service doesn't usually write | For one customer | Ends by itself |
| --- | --- | --- | --- | --- |
| [Restart with `RUST_LOG`](#restart-with-rust_log) | no | yes | yes, by a field of a span | no |
| [Reload the filter](#reload-the-filter-yourself) | yes | yes | yes, by a field of a span | if you build that |
| [Filter in the Collector](#filter-in-the-collector) | yes | no | yes, by an attribute of the record | no |
| [Tail sampling](#tail-sampling) | yes | no | yes, whole traces | no |
| Hītari | yes | yes | yes, by a field of the record or a span | yes |

**Use Hītari** when a problem shows only in some running instances, a restart could make it go away, or people
who may not deploy need to look into it. It costs a library in each service and a control service in
the cluster. It is only for [Rust and Python on Kubernetes](troubleshooting.md#known-limits), and is an early
preview.

## Restart with `RUST_LOG`

`kubectl set env deployment/shop RUST_LOG=info,shop::prices=debug` needs nothing new, if the service reads
`RUST_LOG`.

- **It replaces every pod,** as any change to a Deployment's pod template
  [starts a rollout](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/). What was in
  memory is gone, and maybe the problem too.
- **It needs the right to change the Deployment,** and stays until someone changes it back.
- **It can be for one customer:** `info,[{customer.id=42}]=debug` is for all that happens inside a span
  with that field. A module in front of the bracket is
  [that of the span](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#directives),
  and not of the log record. So it can't say "only `shop::prices`, for customer 42" if the span is from another
  module.

**Choose it** on your own machine, in tests, when the problem comes back after a restart, and to change the
usual level for good.

## Reload the filter yourself

[`tracing_subscriber::reload`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/reload/index.html)
replaces a filter while the service runs. It understands the same as `RUST_LOG`. Python's `logging` can change
a logger's level at any time with
[`setLevel`](https://docs.python.org/3/library/logging.html#logging.Logger.setLevel).

- **It changes one process.** You add the way to ask for it, such as an endpoint, and call that on each
  instance. One that starts later doesn't know.
- **You also add** who may do it, when it ends, a limit, and a record of who did what.

**Choose it** for a service with one instance, one outside Kubernetes, or if you have a way to send settings
to all instances already.

## Filter in the Collector

The [filter processor](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/main/processor/filterprocessor)
drops log records, spans and metrics that a condition fits. It works for services in any language, without a
change to them.

- **It only takes away.** To get `debug` for one customer from it, the service must write and send `debug` for
  all, all the time.
- **It sees one record at a time.** A customer that is only on the span can't be found on the log record,
  unless the service puts it there too.
- **Dropping a span can leave those inside it without a parent.** Its documentation warns of that.
- **A change to it is a change to the Collector's configuration.** It holds for all that goes through that
  Collector, until the next change.

**Choose it** for what should never be stored, and for services that you can't change. It goes
well with Hītari: a filter that drops `debug` also drops what an override adds, so let that through.

## Tail sampling

The [tail sampling processor](https://github.com/open-telemetry/opentelemetry-collector-contrib/tree/main/processor/tailsamplingprocessor)
holds the spans of a trace for a while, 30 seconds by default, and then decides whether to keep it. So it can
keep traces with an error or a slow answer, and a few of the others.

- **It decides about traces that exist.** It adds no span that the service didn't make, and does nothing
  for logs.
- **It isn't certain to keep each error.** One that arrives after the decision doesn't change it. When more
  traces come than it has room for, it drops the oldest, unless it is set to block.
- **All spans of a trace must reach the same Collector instance.** With more than one, that takes a layer in
  front that sends them there.

**Choose it** to store fewer traces and still keep most that matter. Hītari does something else: it makes a trace
more detailed. Use both if you like, but add a rule that keeps the traces that you are looking into, or their
extra spans go with the rest.

## Head sampling

If the service itself decides at the start of a request that a trace isn't kept, Hītari doesn't change that.
Such a request gets no extra spans. Its logs do get the detail.
