import logging
import os
import time

import pytest
from conftest import Kept, until

from hitari import Dial


@pytest.fixture
def root(fresh_logging, kept):
    fresh_logging.addHandler(kept)
    fresh_logging.setLevel(logging.INFO)
    return fresh_logging


def dial(**options):
    made = Dial("shop", namespace="a", **options)
    made.logging()
    return made


def test_one_module_is_raised_and_goes_back_by_itself(root, kept, control, follow):
    prices, cards = logging.getLogger("t1.prices"), logging.getLogger("t1.cards")
    shop = dial()
    control.raise_to(seconds=3, targets=["t1.prices"])
    follow(shop)
    kept.kept.clear()
    prices.debug("a price")
    prices.log(5, "too much")
    cards.debug("a card")
    cards.info("usual")
    assert kept.kept == ["a price", "usual"]
    until(lambda: control.report().get("added", 0) == 1)
    assert control.questions[-1]["instance"].endswith(f":{os.getpid()}")
    control.overrides = []
    until(lambda: not prices.isEnabledFor(logging.DEBUG))
    assert prices.level == logging.NOTSET and not kept.filters


def test_it_ends_without_the_control_service(root, kept, control, follow):
    log = logging.getLogger("t2")
    control.raise_to(seconds=3, targets=["t2"])
    follow(dial())
    control.server.shutdown()
    control.server.server_close()
    assert log.isEnabledFor(logging.DEBUG)
    end = control.overrides[0]["expiresAt"]
    until(lambda: not log.isEnabledFor(logging.DEBUG))
    assert end <= time.time() < end + 1


def test_levels_that_the_service_set_stay_the_usual(root, kept, control, follow):
    quiet = logging.getLogger("t3.quiet")
    quiet.setLevel(logging.ERROR)
    strict = Kept(logging.WARNING)
    root.addHandler(strict)
    control.raise_to(targets=["t3.loud"])
    follow(dial())
    kept.kept.clear()
    quiet.warning("not wanted")
    logging.getLogger("t3.loud").debug("added")
    logging.getLogger("t3.loud").warning("usual")
    assert kept.kept == ["added", "usual"]
    assert strict.kept == ["added", "usual"]


def test_other_handlers_get_no_more_than_usual(root, kept, control, follow):
    mail = Kept(logging.DEBUG)
    logging.getLogger("t4").addHandler(mail)
    control.raise_to(targets=["t4"])
    follow(dial())
    logging.getLogger("t4").debug("added")
    logging.getLogger("t4").info("usual")
    assert mail.kept == ["usual"]
    assert kept.kept[-2:] == ["added", "usual"]


def test_attributes(root, kept, control, follow):
    log = logging.getLogger("t5")
    control.raise_to(targets=["t5"], attributes={"customer": "42", "is_new": "true"})
    follow(dial())
    kept.kept.clear()
    log.debug("yes", extra={"customer": 42, "is_new": True})
    log.debug("no", extra={"customer": 41, "is_new": True})
    log.debug("not both", extra={"customer": 42})
    assert kept.kept == ["yes"]


def test_limit(root, kept, control, follow):
    log = logging.getLogger("t6")
    control.raise_to(targets=["t6"])
    follow(dial(extra_per_second=10))
    kept.kept.clear()
    for _ in range(1000):
        log.debug("much")
    # It can run into the next second.
    assert 10 <= len(kept.kept) <= 20
    until(lambda: control.report().get("skipped", 0) >= 980)


def test_carriers_are_only_raised_by_name(root, kept, control, follow):
    control.raise_to()
    follow(dial())
    kept.kept.clear()
    logging.getLogger("httpx").debug("headers")
    logging.getLogger("t7").debug("added")
    assert kept.kept == ["added"]
    control.raise_to(name="y", targets=["httpx"])
    until(lambda: control.report("y"))
    logging.getLogger("httpx").debug("headers")
    assert kept.kept[-1] == "headers"


def test_never(root, kept, control, follow):
    control.raise_to(targets=["t8.secrets"])
    follow(dial(never=["t8.secrets"]))
    logging.getLogger("t8.secrets").debug("a key")
    assert "a key" not in kept.kept
    until(control.report)
    assert control.report()["problem"] == "this service never raises t8.secrets"


def test_logger_that_is_made_later(root, kept, control, follow):
    control.raise_to(targets=["t9"])
    follow(dial())
    assert logging.getLogger("t9.new").isEnabledFor(logging.DEBUG)
    # One that doesn't take its level from the one above is found soon.
    logging.getLogger("t9.own").setLevel(logging.INFO)
    until(lambda: logging.getLogger("t9.own").isEnabledFor(logging.DEBUG))


def test_a_forked_process_follows_too(root, kept, control, follow):
    control.raise_to(targets=["t10"])
    follow(dial())
    pid = os.fork()
    if pid == 0:
        time.sleep(1.5)
        # Its counts are its own.
        os._exit(0 if logging.getLogger("t10").isEnabledFor(logging.DEBUG) else 1)
    until(lambda: len({q["instance"] for q in control.questions}) == 2)
    assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == 0
