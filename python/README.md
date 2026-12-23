# Hītari for Python

Turns the logs and spans of a running Python service up for a while, without a restart. The
[main README](https://github.com/hardbyte/hitari#readme) says how to ask for that, and how to set up
the control service that this needs in the cluster.

    pip install hitari

It needs Python 3.10 or later, on Linux or macOS. This is an early preview. It is a thin layer over
[`core/`](https://github.com/hardbyte/hitari/tree/main/core), the Rust crate that the Rust library
uses too, and is built with [maturin](https://www.maturin.rs): `uv build --wheel python`.

## With `logging`

    import logging
    from hitari import Dial

    logging.basicConfig(level=logging.INFO)
    dial = Dial("shop")
    dial.logging()
    dial.follow("http://hitari-control.hitari-system")

`shop` is the name to raise it by, best the same as its `service.name`.

It raises the handlers that the root logger has, or those that you give to `dial.logging`. Other
handlers, such as one that sends mail, never get more than usual.

## With loguru

Call `dial.loguru` where you call `logger.add`, with the same options:

    import sys
    from hitari import Dial
    from loguru import logger

    logger.remove()
    dial = Dial("shop")
    dial.loguru(sys.stdout, level="INFO", filter={"sqlalchemy": "WARNING"})
    dial.logging_to_loguru()
    dial.follow("http://hitari-control.hitari-system")

`dial.logging_to_loguru` is for libraries that use `logging`. What an override adds from them
goes to loguru too. What they usually write stays where it goes now.

## With OpenTelemetry

`dial.spans()` lets an override ask for an attribute of any span around a record. Without it, only
the innermost span is looked at:

    provider.add_span_processor(dial.spans())

OpenTelemetry's spans have no level, so all of them are made at all times. For those that are too
detailed for that, use a tracer from `dial.tracer_provider()`. Its spans are only made while an
override raises the tracer's name to `debug`. This also works for a library's instrumentation:

    SQLAlchemyInstrumentor().instrument(tracer_provider=dial.tracer_provider())

    kubectl hitari up shop -t opentelemetry.instrumentation.sqlalchemy --for 10m --reason "slow"

[`demo/quotes.py`](https://github.com/hardbyte/hitari/blob/main/python/demo/quotes.py) is a full example.

## What to ask for

- **A module is the start of a logger's name,** such as `shop.prices`. With loguru it is the module
  that logs.
- **An attribute is one of `extra`,** of loguru's `bind` and `contextualize`, or of a span around.
- **`trace` is everything below `debug`.** loguru has such a level, and `logging` has not.
- **Without a module, the libraries that carry telemetry stay as they are,** such as `httpx`,
  `urllib3` and `grpc`. `hitari.BY_NAME` has all of them. Naming one raises it.

## Options

- **`Dial("shop", never=["shop.cards"])` protects modules** that nobody may raise. Detailed levels
  can log passwords, tokens and personal data, so also redact them in your pipeline.
- **`Dial("shop", extra_per_second=200)` changes the limit.** Each output gets at most 1,000 records
  a second beyond the usual, unless this says otherwise.
- **`dial.wait(1)` waits up to a second for the first answer** of the control service. After
  `dial.follow`, it lets an override show how the service starts.

## Good to know

- **It costs nothing while nothing is raised.** Python skips a detailed call as early as before.
  While something is raised, each `logger.debug` of loguru takes several microseconds in all
  modules, because loguru decides about modules late.
- **Each process counts as an instance,** as a pod can have several. It works in forked processes
  too.
- **A file that loguru rotates can't be raised.** Two handlers write to the sink, so it must be
  open already.
- **Some libraries look at the level only once.** SQLAlchemy does for each connection, so its log
  can start late. Its spans don't.
- **Levels that the service changes while something is raised are kept.**
