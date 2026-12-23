import io
import logging

import pytest
from conftest import until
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
    dial.loguru(out, format=FORMAT, level="INFO", filter=usual)
    control.raise_to(targets=["shop", "lib"], attributes={"customer": "42"})
    logger.debug("before")
    assert logger._core.min_level == 20
    follow(dial)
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


def test_libraries_that_use_logging(out, fresh_logging, control, follow, capsys):
    fresh_logging.setLevel(logging.WARNING)
    dial = Dial("shop")
    dial.loguru(out, format=FORMAT, level="INFO")
    dial.logging_to_loguru()
    control.raise_to(targets=["client"])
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
    until(lambda: control.report().get("added", 0) == 2)


def test_a_path_is_refused(tmp_path):
    with pytest.raises(TypeError, match="open the file yourself"):
        Dial("shop").loguru(tmp_path / "log")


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
