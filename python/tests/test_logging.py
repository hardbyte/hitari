import logging
import logging.config
import logging.handlers
import os
import queue
import time

import pytest
from conftest import Kept, equal, until

from hitari import Dial
from hitari._core import Follower


@pytest.fixture
def root(fresh_logging, kept):
    fresh_logging.addHandler(kept)
    fresh_logging.setLevel(logging.INFO)
    return fresh_logging


def dial(**options):
    made = Dial("shop", namespace="a", **options)
    made.attach_logging()
    return made


def test_one_module_is_raised_and_goes_back_by_itself(root, kept, control, follow):
    prices, cards = logging.getLogger("t1.prices"), logging.getLogger("t1.cards")
    shop = dial()
    control.ask(seconds=3, logs="t1.prices=debug")
    follow(shop)
    kept.kept.clear()
    prices.debug("a price")
    prices.log(5, "too much")
    cards.debug("a card")
    cards.info("usual")
    assert kept.kept == ["a price", "usual"]
    until(lambda: control.report().get("logsAdded", 0) == 1)
    assert control.questions[-1]["instance"].endswith(f":{os.getpid()}")
    control.overrides = []
    until(lambda: not prices.isEnabledFor(logging.DEBUG))
    assert prices.level == logging.NOTSET and not kept.filters


def test_it_ends_without_the_control_service(root, kept, control, follow):
    log = logging.getLogger("t2")
    control.ask(seconds=3, logs="t2=debug")
    follow(dial())
    control.server.shutdown()
    control.server.server_close()
    assert log.isEnabledFor(logging.DEBUG)
    end = control.overrides[0]["endsAt"]
    until(lambda: not log.isEnabledFor(logging.DEBUG))
    # The time that the answer took is taken off.
    assert end - 0.1 <= time.time() < end + 1


def test_a_filter_that_fails_keeps_nothing_in_force(root, kept, control, follow, capfd):
    """What the library logs goes through the service's own filters too."""
    log = logging.getLogger("t2b")

    def needs_an_id(record):
        record.request_id = record.args["id"]
        return True

    kept.addFilter(needs_an_id)
    control.ask(seconds=3, logs="t2b=debug")
    follow(dial())
    until(lambda: not log.isEnabledFor(logging.DEBUG))
    control.ask(seconds=60, logs="t2b=debug")
    until(lambda: log.isEnabledFor(logging.DEBUG))
    assert "needs_an_id" in capfd.readouterr().err


def test_a_question_that_panics_is_not_the_last(root, kept, control, follow, monkeypatch, capfd):
    class Panic(BaseException):
        """What PyO3 makes of a panic is not an `Exception` either."""

    class Panics:
        def __init__(self, *args):
            self.follower, self.has_failed = Follower(*args), False

        def __getattr__(self, name):
            return getattr(self.follower, name)

        def ask(self):
            if not self.has_failed:
                self.has_failed = True
                raise Panic
            return self.follower.ask()

    monkeypatch.setattr("hitari.Follower", Panics)
    control.ask(logs="t2c=debug")
    dialed = dial()
    dialed.follow(control.url)
    until(lambda: logging.getLogger("t2c").isEnabledFor(logging.DEBUG))
    assert "Panic" in capfd.readouterr().err
    dialed.close()


def test_a_service_starts_without_a_thread_to_spare(root, kept, control, monkeypatch):
    def start(_):
        raise RuntimeError("can't start new thread")

    monkeypatch.setattr("threading.Thread.start", start)
    dial().follow(control.url)
    assert "can't start new thread" in kept.kept[0]


def test_levels_that_the_service_set_stay_the_usual(root, kept, control, follow):
    quiet = logging.getLogger("t3.quiet")
    quiet.setLevel(logging.ERROR)
    strict = Kept(logging.WARNING)
    root.addHandler(strict)
    control.ask(logs="t3.loud=debug")
    follow(dial())
    kept.kept.clear()
    quiet.warning("not wanted")
    usual = control.questions[-1]["usualLogs"].split(",")
    assert usual[0] == "info" and "t3.quiet=error" in usual
    logging.getLogger("t3.loud").debug("added")
    logging.getLogger("t3.loud").info("added too")
    logging.getLogger("t3.loud").warning("usual")
    assert kept.kept == ["added", "added too", "usual"]
    assert strict.kept == ["added", "added too", "usual"]


def test_other_handlers_get_no_more_than_usual(root, kept, control, follow):
    other = Kept(logging.DEBUG)
    logging.getLogger("t4").addHandler(other)
    control.ask(logs="t4=debug")
    shop = Dial("shop", namespace="a")
    shop.attach_logging(kept)
    follow(shop)
    logging.getLogger("t4").debug("added")
    logging.getLogger("t4").info("usual")
    assert other.kept == ["usual"]
    assert kept.kept[-2:] == ["added", "usual"]


def test_attributes(root, kept, control, follow):
    log = logging.getLogger("t5")
    both = [equal("customer", "42"), equal("is_new", "true")]
    control.ask(logs="t5=debug", when={"all": both})
    follow(dial())
    kept.kept.clear()
    log.debug("yes", extra={"customer": 42, "is_new": True})
    log.debug("no", extra={"customer": 41, "is_new": True})
    log.debug("not both", extra={"customer": 42})
    assert kept.kept == ["yes"]


def test_limit(root, kept, control, follow):
    log = logging.getLogger("t6")
    control.ask(logs="t6=debug")
    follow(dial(extra_per_second=10))
    kept.kept.clear()
    for _ in range(1000):
        log.debug("much")
    # It can run into the next second.
    assert 10 <= len(kept.kept) <= 20
    until(lambda: control.report().get("skipped", 0) >= 980)


def test_carriers_are_only_raised_by_name(root, kept, control, follow):
    control.ask(logs="debug")
    follow(dial())
    kept.kept.clear()
    logging.getLogger("httpx").debug("headers")
    logging.getLogger("t7").debug("added")
    assert kept.kept == ["added"]
    control.ask(name="y", logs="httpx=debug")
    until(lambda: control.report("y"))
    logging.getLogger("httpx").debug("headers")
    assert kept.kept[-1] == "headers"


def test_never(root, kept, control, follow):
    control.ask(logs="t8.secrets=debug")
    follow(dial(never=["t8.secrets"]))
    logging.getLogger("t8.secrets").debug("a key")
    assert "a key" not in kept.kept
    until(control.report)
    assert control.report()["problem"] == {"cause": "never", "about": "t8.secrets"}


def test_logger_that_is_made_later(root, kept, control, follow):
    control.ask(logs="t9=debug")
    follow(dial())
    assert logging.getLogger("t9.new").isEnabledFor(logging.DEBUG)
    # One that doesn't take its level from the one above is found soon.
    logging.getLogger("t9.own").setLevel(logging.INFO)
    until(lambda: logging.getLogger("t9.own").isEnabledFor(logging.DEBUG))


def test_a_forked_process_follows_too(root, kept, control, follow):
    control.ask(logs="t10=debug")
    follow(dial())
    pid = os.fork()
    if pid == 0:
        time.sleep(1.5)
        # Its counts are its own.
        os._exit(0 if logging.getLogger("t10").isEnabledFor(logging.DEBUG) else 1)
    until(lambda: len({q["instance"] for q in control.questions}) == 2)
    assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == 0


def test_less_than_usual(root, kept, control, follow):
    other = Kept()
    logging.getLogger("t11").addHandler(other)
    noisy = {"attribute": {"name": "message", "is": "startsWith", "value": "tick"}}
    control.ask(logs="t11=warn", seconds=4, when=noisy)
    shop = Dial("shop", namespace="a")
    shop.attach_logging(kept)
    follow(shop)
    log = logging.getLogger("t11")
    kept.kept.clear()
    log.info("tick %d", 1)
    log.warning("tick %d", 2)
    log.info("a price")
    log.debug("not usual")
    # Its arguments don't fit, which is for the handler to report.
    assert kept.filter(
        logging.makeLogRecord({"name": "t11", "levelno": 20, "msg": "%d", "args": "x"})
    )
    assert kept.kept == ["tick 2", "a price"]
    assert other.kept[0] == "tick 1"
    until(lambda: control.report().get("logsRemoved") == 1)
    until(lambda: not kept.filters)
    log.info("tick %d", 3)
    assert kept.kept[-1] == "tick 3"


def test_a_handler_that_no_logger_has_gets_only_what_is_added(root, kept, control, follow):
    extra, shop = Kept(), Dial("shop", namespace="a")
    log = logging.getLogger("t9")
    # Not the root's, which the dial of an earlier test may still hold.
    log.setLevel(logging.INFO)
    shop.attach_logging(extra)
    control.ask(logs="debug")
    follow(shop)
    kept.kept.clear()
    extra.kept.clear()
    log.info("usual")
    log.debug("detail")
    assert (kept.kept, extra.kept) == (["usual"], ["detail"])


def web_server():
    """Configures logging as uvicorn does, whose loggers don't pass on to the root logger."""
    config = {
        "version": 1,
        "disable_existing_loggers": False,
        "handlers": {"default": {"()": Kept}, "mail": {"()": Kept, "level": "ERROR"}},
        "loggers": {
            "t12": {"handlers": ["default", "mail"], "level": "INFO", "propagate": False},
        },
    }
    logging.config.dictConfig(config)
    return logging.getLogger("t12").handlers


@pytest.mark.parametrize("when", ["before", "after"])
def test_handlers_of_a_web_server(when, root, control, follow):
    shop = Dial("shop", namespace="a")
    if when == "before":
        written, mail = web_server()
    shop.attach_logging()
    if when == "after":
        written, mail = web_server()
    control.ask(logs="t12=debug")
    follow(shop)
    logging.getLogger("t12.access").debug("added")
    logging.getLogger("t12.access").info("usual")
    assert written.kept == ["added", "usual"]
    assert (mail.kept, mail.level) == ([], logging.ERROR)
    shop.close()
    assert not logging.getLogger("t12.access").isEnabledFor(logging.DEBUG)
    assert not written.filters


def test_without_a_handler_it_says_so(root, control, follow, capfd):
    root.handlers = []
    for name in ["t4", "t11", "t12"]:
        logging.getLogger(name).handlers = []
    control.ask(logs="t13=debug")
    follow(dial())
    assert "No logger has a handler" in capfd.readouterr().err


@pytest.mark.parametrize("respects_level", [True, False])
def test_the_handler_of_a_queue_listener(respects_level, root, control, follow):
    """The usual way to log from asyncio: only the listener has the handler that writes."""
    writes, lines = Kept(logging.INFO), queue.SimpleQueue()
    root.handlers = [logging.handlers.QueueHandler(lines)]
    listener = logging.handlers.QueueListener(lines, writes, respect_handler_level=respects_level)
    listener.start()
    shop = Dial("shop", namespace="a")
    shop.attach_logging(writes)
    control.ask(logs="t14=debug")
    follow(shop)
    logging.getLogger("t14").debug("added")
    logging.getLogger("t14").info("usual")
    listener.stop()
    assert sorted(line for line in writes.kept if "level" not in line) == ["added", "usual"]


def test_close_goes_back_at_once(root, control, follow):
    log = logging.getLogger("t15")
    with dial() as shop:
        control.ask(logs="t15=debug")
        follow(shop)
        assert log.isEnabledFor(logging.DEBUG)
        assert repr(shop) == f"<Dial 'shop' following {control.url}, in force: ['x']>"
    assert not log.isEnabledFor(logging.DEBUG)
    asked = len(control.questions)
    time.sleep(1.5)
    assert len(control.questions) <= asked + 1
    assert not log.isEnabledFor(logging.DEBUG)


def test_the_address_can_come_from_the_environment(monkeypatch, control):
    monkeypatch.delenv("HITARI_URL", raising=False)
    with Dial("shop") as shop:
        shop.follow()
        assert not shop.wait()
        monkeypatch.setenv("HITARI_URL", control.url)
        shop.follow()
        assert shop.wait(5)


def test_mistakes_are_said_at_once():
    with pytest.raises(ValueError, match="starts with http://"):
        Dial("shop").follow("https://hitari-control")
    with pytest.raises(ValueError, match="starts with http://"):
        Dial("shop").follow("hitari-control:80")
    with pytest.raises(TypeError, match="list of modules"):
        Dial("shop", never="shop.cards")
    with pytest.raises(ValueError, match="name"):
        Dial("")
    with pytest.raises(ValueError, match="LOUD.*use one of"):
        Dial("shop").tracer_provider(level="LOUD")
