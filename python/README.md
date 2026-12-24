# Hītari for Python

Sets the levels of a running Python service's logs and traces for a while, without a restart. The
[main README](https://github.com/hardbyte/hitari#readme) says how to ask for that, and how to set up
the control service that this needs in the cluster.

    pip install hitari

For another library than `logging`, name it: `hitari[loguru]`, `hitari[structlog]` or
`hitari[opentelemetry]`. Then you get a version that works.

It needs Python 3.10 or later, on Linux or macOS. This is an early preview. It is a thin layer over
[`core/`](https://github.com/hardbyte/hitari/tree/main/core), the Rust crate that the Rust library
uses too, and is built with [maturin](https://www.maturin.rs): `uv build --wheel python`.

## With `logging`

    import logging
    from hitari import Dial

    logging.basicConfig(level=logging.INFO)
    dial = Dial("shop")
    dial.attach_logging()
    dial.follow("http://hitari-control.hitari-system")

`shop` is the name to change it by, best the same as its `service.name`.

This works the same with Django, uvicorn and gunicorn, which give handlers to loggers of their own. It
is for the handlers of all loggers, and it doesn't matter whether they are configured before or after.

- **Handlers with a level of `ERROR` or above are left as they are,** such as one that sends mail. To
  choose handlers yourself, give them to `dial.attach_logging`.
- **With a `QueueHandler`, give it the handler that the listener has:** `dial.attach_logging(writes)`. An
  override then adds to it directly, and can't hold back what comes through the queue.

## Following

- **`dial.follow()` without an address uses the environment variable `HITARI_URL`.** Where that isn't
  set, it does nothing. So the same code runs on a developer's machine.
- **`dial.close()` goes back to the usual levels at once.** A script or a test can use
  `with Dial("shop") as dial:` instead.
- **`dial.wait(timeout=1)` waits up to a second for the first answer** of the control service. After
  `dial.follow()`, it lets an override show how the service starts. In asyncio, use
  `await asyncio.to_thread(dial.wait, 1)`.

## With loguru

Call `dial.add_loguru` where you call `logger.add`, with the same options:

    import sys
    from hitari import Dial
    from loguru import logger

    logger.remove()
    dial = Dial("shop")
    dial.add_loguru(sys.stdout, level="INFO", filter={"sqlalchemy": "WARNING"})
    dial.attach_logging_to_loguru()
    dial.follow("http://hitari-control.hitari-system")

`dial.attach_logging_to_loguru` is for libraries that use `logging`. What an override adds from them
goes to loguru too. What they usually write stays where it goes now, and isn't held back.

## With structlog

Call `dial.attach_structlog` after `structlog.configure`, which stays as it is:

    import logging
    import structlog
    from hitari import Dial

    structlog.configure(wrapper_class=structlog.make_filtering_bound_logger(logging.INFO))
    dial = Dial("shop")
    dial.attach_structlog()
    dial.follow("http://hitari-control.hitari-system")

- **If structlog passes its events on to `logging`, call `dial.attach_logging()` too,** after
  `logging.basicConfig`. This is the case with `structlog.stdlib.LoggerFactory`.
- **The `wrapper_class` must have levels.** So it is one of `make_filtering_bound_logger`, or
  `structlog.stdlib.BoundLogger`, or a class of your own on top of either.
- **Loggers that were made before are changed too,** also with `cache_logger_on_first_use`.
- **It needs structlog 25.1 or later.**

## With OpenTelemetry

OpenTelemetry's spans have no level, so Hītari gives them one, and goes by the name of their tracer.

**`dial.attach_tracing(provider)` lets an override hold back the spans that are usually made.** They
count as `info`, so `warn`, `error` and `off` all hold them back:

    dial.attach_tracing(provider)

    kubectl hitari set shop --traces opentelemetry.instrumentation.redis=off --for 10m

- **It also lets an override ask for an attribute of any span around a record.** Otherwise only the
  innermost span is looked at. `provider.add_span_processor(dial.span_processor())` does this alone.
- **Name OpenTelemetry's instrumentation in full,** as here. `--traces off` alone leaves it as it is,
  like all libraries that carry telemetry.
- **A condition only looks at the spans around,** and not at the attributes of the span itself.
- **It needs `opentelemetry-sdk` 1.40 or later.** The SDK can switch tracers, but that isn't stable in
  OpenTelemetry yet. If a later version changes it, the service logs a warning and makes its spans as
  usual.

**`dial.tracer_provider()` is for spans that are too detailed to make at all times.** They count as
`debug`, so they are only made while an override asks for that. This also works for a library's
instrumentation:

    SQLAlchemyInstrumentor().instrument(tracer_provider=dial.tracer_provider())

    kubectl hitari set shop --traces opentelemetry.instrumentation.sqlalchemy=debug --for 10m

[`demo/quotes.py`](https://github.com/hardbyte/hitari/blob/main/python/demo/quotes.py) is a full example.

## A queue for what overrides add

OpenTelemetry's batch processors have room for 2,048 records or spans, and drop the oldest when they are
full. When the collector is slow, what an override adds can push out the usual ones. To prevent that,
export it through a queue of its own:

    usual, added = BatchSpanProcessor(OTLPSpanExporter()), BatchSpanProcessor(OTLPSpanExporter())
    provider.add_span_processor(dial.span_queues(usual, added))

Both kinds are in the same traces. For logs, name a second handler, which has a provider and an exporter
of its own and which no logger has:

    dial.attach_logging(added={exports: exports_added})

All other handlers, such as the console's, still write both. With loguru, it is a second sink:
`dial.add_loguru(exports, added=exports_added)`.

## What to ask for

- **`--logs` is for what `logging`, loguru and structlog write,** and never changes which spans are
  made.
- **`--traces` is for spans,** and never changes what is logged. It adds those of
  `dial.tracer_provider()`, and holds back others after `dial.attach_tracing(provider)`. A service that
  uses neither says that it has no traces to change.
- **A module is the start of a logger's name,** such as `shop.prices`. With loguru it is the module
  that logs. With structlog it is the logger's name if it has one, as those of `logging` do, and
  else the module that logs.
- **An attribute is one of `extra`,** of loguru's `bind` and `contextualize`, of what structlog has
  bound or gets with the event, or of a span around. `message` is the text of the record, which
  structlog calls `event`. What structlog's processors add is not known yet.
- **`trace` is everything below `debug`.** loguru has such a level, and `logging` has not.
- **The libraries that carry telemetry stay as they are unless they are named,** such as `httpx`,
  `urllib3` and `grpc`. `hitari.BY_NAME` has all of them.

## Options

- **`Dial("shop", never=["shop.cards"])` protects modules** that nobody may change. Detailed levels
  can log passwords, tokens and personal data, so also redact them in your pipeline.
- **`Dial("shop", extra_per_second=200)` changes the limit.** Each output gets at most 1,000 records
  a second beyond the usual, unless this says otherwise.

## Good to know

- **It costs nothing while no override is in force.** Python skips a detailed call as early as before.
  While one asks for more, each `logger.debug` of loguru takes several microseconds in all
  modules, because loguru decides about modules late.
- **It works with gevent and eventlet.** Patch before you make the `Dial`.
- **Each process counts as an instance,** as a pod can have several. It works in forked processes
  too.
- **A file that loguru rotates can't be changed.** Two handlers write to the sink, so it must be
  open already.
- **Some libraries look at the level only once.** SQLAlchemy does for each connection, so its log
  can start late. Its spans don't.
- **Levels that the service changes while an override is in force are kept.**
