import io
import logging

import pytest
from conftest import equal, until
from loguru import logger

from hitari import Dial


@pytest.fixture
def out():
    logger.remove()
    yield io.StringIO()
    logger.remove()


FORMAT = "{name}|{level}|{message}|{extra}"


def lines(out):
    return out.getvalue().splitlines()


def named(name):
    return logger.patch(lambda record: record.update(name=name))


def test_only_what_is_asked_for_is_added(out, control, follow):
    dial = Dial("shop")
    usual = {"lib": "WARNING", "off": False}
    dial.add_loguru(out, format=FORMAT, level="INFO", filter=usual)
    control.ask(logs="shop=debug,lib=debug", when=equal("customer", "42"))
    logger.debug("before")
    assert logger._core.min_level == 20
    follow(dial)
    assert control.questions[-1]["usualLogs"] == "info,lib=warn,off=off"
    out.truncate(0), out.seek(0)
    with logger.contextualize(customer=42):
        named("shop.prices").debug("a price")
        named("lib.sql").info("a query")
        named("other").debug("not asked for")
        named("shop.prices").info("usual")
    named("shop.prices").debug("another customer")
    assert [line.split("|{")[0] for line in lines(out)] == [
        "shop.prices|DEBUG|a price",
        "lib.sql|INFO|a query",
        "shop.prices|INFO|usual",
    ]
    control.overrides = []
    # Then loguru skips the calls early again.
    until(lambda: logger._core.min_level == 20)


def test_less_than_usual(out, control, follow):
    dial = Dial("shop")
    dial.add_loguru(out, format=FORMAT, level="INFO")
    other = {"not": equal("customer", 42)}
    control.ask(logs="shop=off", when={"all": [other, equal("message", "sold")]})
    follow(dial)
    out.truncate(0), out.seek(0)
    named("shop").bind(customer=42).info("sold")
    named("shop").bind(customer=41).info("sold")
    named("shop").debug("sold")
    named("shop").info("bought")
    kept = ["shop|INFO|sold", "shop|INFO|bought"]
    assert [line.split("|{")[0] for line in lines(out)] == kept
    control.overrides = []
    until(lambda: dial._state.lowest("logs") is None)
    named("shop").info("sold")
    assert len(lines(out)) == 3


def test_libraries_that_use_logging(out, fresh_logging, control, follow, capsys):
    fresh_logging.setLevel(logging.WARNING)
    dial = Dial("shop")
    dial.add_loguru(out, format=FORMAT, level="INFO")
    dial.attach_logging_to_loguru()
    control.ask(logs="client=debug")
    follow(dial)
    client = logging.getLogger("client.http")
    client.debug("sent %s", 3, extra={"to": "stock"})
    client.info("done")
    client.warning("slow")
    assert lines(out) == [
        "client.http|DEBUG|sent 3|{'to': 'stock'}",
        "client.http|INFO|done|{}",
    ]
    # As without Hītari.
    assert capsys.readouterr().err == "slow\n"
    until(lambda: control.report().get("logsAdded", 0) == 2)


@pytest.mark.parametrize("all_of_them", [True, False])
def test_a_sink_that_the_service_removes_stays_removed(all_of_them, out, control, follow):
    dial = Dial("shop")
    usual = dial.add_loguru(out, format=FORMAT, level="INFO")
    control.ask(logs="debug")
    follow(dial)
    logger.debug("added")
    assert len([line for line in lines(out) if "added" in line]) == 1
    logger.remove(*[] if all_of_them else [usual])
    logger.debug("after")
    control.ask(name="y", logs="trace")
    until(lambda: control.report("y"))
    logger.debug("after")
    assert not any("after" in line for line in lines(out))


def test_a_path_is_refused(tmp_path):
    with pytest.raises(TypeError, match="open the file yourself"):
        Dial("shop").add_loguru(tmp_path / "log")


@pytest.mark.parametrize(
    "wanted",
    [
        None,
        "",
        "a.b",
        {"a": "WARNING", "a.b": False},
        {"": "ERROR", "a": True},
        {None: 0},
    ],
)
def test_filters_mean_what_they_mean_to_loguru(wanted, out):
    from hitari._loguru import _filter

    theirs = []
    logger.add(lambda m: theirs.append(m.record), filter=wanted, level=0)
    all_of_them = []
    logger.add(lambda m: all_of_them.append(m.record), level=0)
    for name in [None, "a", "a.b", "a.b.c", "a.bc", "z"]:
        for level in ["DEBUG", "WARNING", "ERROR"]:
            named(name).log(level, "x")

    def key(record):
        return record["name"], record["level"].name

    ours = [key(r) for r in all_of_them if _filter(wanted)(r)]
    assert ours == [key(r) for r in theirs]
