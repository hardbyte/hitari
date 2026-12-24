import asyncio
import json
import logging

import pytest
import structlog
from conftest import equal, until

from hitari import Dial


@pytest.fixture
def make():
    """Makes a dial, and closes it, as the classes that it changes are there for all tests."""
    dials = []

    def make(**options):
        dials.append(Dial("shop", **options))
        dials[-1].attach_structlog()
        return dials[-1]

    yield make
    for dial in dials:
        dial.close()
    structlog.reset_defaults()
    structlog.contextvars.clear_contextvars()


@pytest.fixture
def lines():
    return []


def configure(lines, level=logging.INFO, **more):
    """As a service that writes JSON, whose loggers are kept once they are used."""

    class Lines:
        def msg(self, line):
            lines.append(json.loads(line))

        debug = info = warning = error = critical = msg

    options = {
        "wrapper_class": structlog.make_filtering_bound_logger(level),
        "processors": [
            structlog.contextvars.merge_contextvars,
            structlog.processors.add_log_level,
            structlog.processors.JSONRenderer(),
        ],
        "logger_factory": lambda *_: Lines(),
        "cache_logger_on_first_use": True,
    }
    structlog.configure(**options | more)


def in_module(name, code, **names):
    """Runs a line of another module."""
    return eval(code, {"__name__": name, **names})


def events(lines):
    return [line["event"] for line in lines]


def test_one_module_is_raised_and_goes_back(lines, control, follow, make):
    configure(lines)
    before = dict(vars(structlog.make_filtering_bound_logger("info")))
    dial = make()
    log = structlog.get_logger().bind(shop="a")
    log.debug("before")
    log.info("usual")
    control.ask(logs="shop.prices=debug")
    follow(dial)
    assert control.questions[-1]["usualLogs"] == "info"
    assert log.is_enabled_for(logging.DEBUG)
    in_module("shop.prices", "log.debug('a price of %d', 3, unit='nzd')", log=log)
    in_module("shop.prices", "log.log(10, 'by number')", log=log)
    in_module("shop.cards", "log.debug('a card')", log=log)
    in_module("shop.cards", "log.info('usual')", log=log)
    assert events(lines) == ["usual", "a price of 3", "by number", "usual"]
    assert lines[1] == {"event": "a price of 3", "level": "debug", "shop": "a", "unit": "nzd"}
    until(lambda: control.report().get("logsAdded", 0) == 2)
    control.overrides = []
    until(lambda: not log.is_enabled_for(logging.DEBUG))
    in_module("shop.prices", "log.debug('after')", log=log)
    assert len(lines) == 4
    # Then a skipped call costs what it does without Hītari.
    assert dict(vars(structlog.make_filtering_bound_logger("info"))) == before


def test_an_override_that_asks_for_less_after_one_for_more(lines, control, follow, make):
    configure(lines)
    dial = make()
    control.ask(logs="debug")
    follow(dial)
    log = structlog.get_logger()
    # Services use such names too.
    log.debug("added", logger="a", name="b")
    control.ask(name="y", logs="error")
    until(lambda: not log.is_enabled_for(logging.DEBUG))
    log.info("held back")
    log.error("usual")
    assert events(lines) == ["added", "usual"]


def test_less_than_usual(lines, control, follow, make):
    configure(lines)
    dial = make()
    control.ask(logs="warn", when=equal("message", "tick 1"))
    follow(dial)
    log = structlog.get_logger()
    log.info("tick %d", 1)
    log.info("tick %d", 2)
    log.warning("tick %d", 1)
    try:
        raise ValueError
    except ValueError:
        log.exception("tick 1")
    assert [(line["event"], line["level"]) for line in lines] == [
        ("tick 2", "info"),
        ("tick 1", "warning"),
        ("tick 1", "error"),
    ]
    until(lambda: control.report().get("logsRemoved") == 1)


@pytest.mark.parametrize("where", ["bound", "own", "context"])
def test_attributes(where, lines, control, follow, make):
    configure(lines)
    dial = make()
    control.ask(logs="debug", when=equal("customer", "42"))
    follow(dial)
    for customer in [41, 42]:
        log, own = structlog.get_logger(), {}
        if where == "bound":
            log = log.bind(customer=customer)
        elif where == "own":
            own = {"customer": customer}
        else:
            structlog.contextvars.bind_contextvars(customer=customer)
        log.debug("sold", **own)
    assert [line["customer"] for line in lines] == [42]


def test_async_methods(lines, control, follow, make):
    configure(lines)
    dial = make()
    control.ask(logs="shop.prices=debug")
    follow(dial)
    log = structlog.get_logger()

    code = "async def work():\n    await log.adebug(__name__)\n    await log.ainfo('usual')"
    for name in ["shop.prices", "shop.cards"]:
        module = {"__name__": name, "log": log}
        exec(code, module)
        asyncio.run(module["work"]())
    assert events(lines) == ["shop.prices", "usual", "usual"]


def test_a_class_of_the_service_on_top(lines, control, follow, make):
    class Mine(structlog.make_filtering_bound_logger("info")):
        def debug(self, event, **own):
            return super().debug(f"mine: {event}", **own)

    configure(lines, wrapper_class=Mine)
    dial = make()
    log = structlog.get_logger()
    log.debug("before")
    control.ask(logs="debug")
    follow(dial)
    log.debug("added")
    assert events(lines) == ["mine: added"]


def test_limit(lines, control, follow, make):
    configure(lines)
    dial = make(extra_per_second=10)
    control.ask(logs="debug")
    follow(dial)
    log = structlog.get_logger()
    for _ in range(1000):
        log.debug("much")
    # It can run into the next second.
    assert 10 <= len(lines) <= 20


@pytest.mark.parametrize(
    "wrapper", [structlog.stdlib.BoundLogger, structlog.make_filtering_bound_logger("info")]
)
@pytest.mark.parametrize("is_text", [True, False], ids=["text", "dict"])
def test_events_that_go_through_logging(
    wrapper, is_text, fresh_logging, kept, control, follow, make
):
    """`logging` gets the event as text, or as a dict that its formatter renders."""
    fresh_logging.addHandler(kept)
    fresh_logging.setLevel(logging.INFO)
    last = (
        structlog.processors.JSONRenderer()
        if is_text
        else structlog.stdlib.ProcessorFormatter.wrap_for_formatter
    )
    structlog.configure(
        wrapper_class=wrapper,
        logger_factory=structlog.stdlib.LoggerFactory(),
        processors=[structlog.stdlib.filter_by_level, last],
    )
    dial = make()
    dial.attach_logging()
    # Of its own, as the loggers are there for all tests.
    shop = f"s1.{wrapper.__name__}.{is_text}"
    both = [equal("customer", "42"), equal("message", "sold")]
    control.ask(logs=f"{shop}.prices=debug", when={"all": both})
    follow(dial)
    assert control.questions[-1]["usualLogs"].split(",")[0] == "info"
    kept.kept.clear()
    prices, cards = (structlog.get_logger(f"{shop}.{name}") for name in ["prices", "cards"])
    prices.bind(customer=42).debug("sold")
    prices.bind(customer=41).debug("sold")
    prices.bind(customer=42).debug("bought")
    cards.bind(customer=42).debug("sold")
    cards.info("usual")
    found = [json.loads(line.replace("'", '"')) for line in kept.kept]
    assert found == [{"customer": 42, "event": "sold"}, {"event": "usual"}]
    until(lambda: control.report().get("logsAdded") == 1)


def test_what_logs_while_an_event_is_written_is_not_the_event(
    fresh_logging, kept, control, follow, make
):
    other = logging.getLogger("s2.other")

    def also_logs(_logger, _method, event):
        other.debug("not the event")
        return event

    fresh_logging.addHandler(kept)
    fresh_logging.setLevel(logging.INFO)
    structlog.configure(
        wrapper_class=structlog.stdlib.BoundLogger,
        logger_factory=structlog.stdlib.LoggerFactory(),
        processors=[also_logs, structlog.stdlib.render_to_log_kwargs],
    )
    dial = make()
    dial.attach_logging()
    control.ask(logs="s2=debug", when=equal("customer", "42"))
    follow(dial)
    kept.kept.clear()
    structlog.get_logger("s2.shop").debug("sold", customer=42)
    assert kept.kept == ["sold"]


def test_a_class_without_levels_is_refused():
    structlog.configure(wrapper_class=structlog.BoundLogger)
    with pytest.raises(TypeError, match="make_filtering_bound_logger"):
        Dial("shop").attach_structlog()
