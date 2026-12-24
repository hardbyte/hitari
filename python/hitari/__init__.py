"""Changes the levels of a running service's logs and traces for a while, without a restart.

A service keeps its usual level. The `Dial` asks Hītari's control service every few seconds
whether an override wants more or less from it, and goes back by itself when the override ends. That
works without the control service too, since each override comes with its end.

    dial = Dial("shop")
    dial.logging()
    dial.follow("http://hitari-control.hitari-system")
"""

from __future__ import annotations

import logging
import os
import socket
import sys
import threading
import time
import traceback
import weakref
from collections.abc import Callable
from typing import TYPE_CHECKING, Any, Protocol

from hitari import _attributes
from hitari._core import Follower, State

if TYPE_CHECKING:
    from opentelemetry.sdk.trace import SpanProcessor
    from opentelemetry.trace import TracerProvider

__all__ = ["BY_NAME", "Dial"]

_log = logging.getLogger("hitari")

BY_NAME = (
    "asyncio",
    "grpc",
    "h11",
    "h2",
    "hitari",
    "hpack",
    "httpcore",
    "httpx",
    "opentelemetry",
    "requests",
    "urllib3",
)
"""Libraries that carry the telemetry itself, or run under it. An override that doesn't name
them leaves them alone, because each export would cause more records."""


def _start_real_thread() -> Callable[..., Any] | None:
    """What starts a thread, where gevent or eventlet has replaced threads.

    All of a process's work shares one thread there. A question to a control service that doesn't
    answer would hold it up until the question is given up.
    """
    gevent = sys.modules.get("gevent.monkey")
    if gevent is not None and gevent.is_module_patched("threading"):
        return gevent.get_original("_thread", "start_new_thread")
    eventlet = sys.modules.get("eventlet.patcher")
    if eventlet is not None and eventlet.is_monkey_patched("thread"):
        return eventlet.original("_thread").start_new_thread
    return None


class _Raised(Protocol):
    def update(self) -> None:
        """Makes the change that the overrides now in force need."""

    def usual_levels(self) -> list[tuple[str, int]]:
        """The levels at other times, by the starts of names. The empty one is for all others."""


class Dial:
    """The level of a service's telemetry.

    `service` is what an override calls it, best the same as its `service.name`. The
    Kubernetes namespace comes from `POD_NAMESPACE`, or else from the service account that
    Kubernetes mounts, unless `namespace` says it. Without any of these it is `default`.

    `never` has modules that no override changes, such as one that logs credentials. Each is
    the start of a logger's name. Each output gets at most `extra_per_second` records beyond
    the usual, or 1,000 when it is None.
    """

    def __init__(
        self,
        service: str,
        *,
        namespace: str | None = None,
        never: tuple[str, ...] | list[str] = (),
        extra_per_second: int | None = None,
    ) -> None:
        self._state = State(service, namespace, list(never), list(BY_NAME), extra_per_second)
        self._raised: list[_Raised] = []
        self._usual_spans: int | None = None
        self._lock = threading.Lock()
        self._url: str | None = None
        self._follower: Follower | None = None
        self._stopped = threading.Event()
        self._answered = threading.Event()

    def logging(self, *handlers: logging.Handler) -> None:
        """Lets overrides change the loggers of the standard library, for these handlers.

        Without any, it is for those that the root logger has now. A handler that no logger has
        gets only what an override adds. Other handlers get what they usually do.
        """
        from hitari._logging import RaisedLogging

        self._add(RaisedLogging(self._state, handlers or tuple(logging.root.handlers)))

    def loguru(self, sink: Any, **options: Any) -> int:
        """`loguru.logger.add` for a sink that overrides can change.

        It takes the same options, and returns the same. For a file, open it yourself: two
        writers can't share a file that loguru rotates.
        """
        from hitari._loguru import RaisedLoguru

        raised = RaisedLoguru(self._state, sink, options)
        self._add(raised)
        return raised.usual

    def logging_to_loguru(self) -> None:
        """Lets overrides add records of the standard library's loggers, and writes them to loguru.

        This is for a service that logs with loguru, whose libraries use `logging`. What such
        libraries usually write stays where it goes now.
        """
        from hitari._loguru import LoguruHandler

        self.logging(LoguruHandler())

    def structlog(self) -> None:
        """Lets overrides change the level of structlog. Call it after `structlog.configure`.

        If structlog passes its events on to `logging`, call `logging` as well.
        """
        from hitari._structlog import RaisedStructlog

        self._add(RaisedStructlog(self._state))

    def spans(self) -> SpanProcessor:
        """Keeps track of which span is in which, so that an override can ask for an attribute
        of any span around a record. Without it, only the innermost one is looked at. It
        exports nothing."""
        return _attributes.span_processor()

    def tracing(self, provider: TracerProvider | None = None) -> None:
        """Lets overrides hold back the spans of all tracers of `provider`, or else of the
        global one. Call it after `trace.set_tracer_provider`.

        These spans count as `INFO`, so `traces` below that hold them back, by the tracer's name.
        A condition looks at the spans around, as the SDK doesn't say what the span itself has.

        It needs version 1.40 of `opentelemetry-sdk`. With another one that can't do it, this
        logs a warning, and the spans are made as usual.
        """
        from opentelemetry import trace

        from hitari._tracing import USUAL, hold_back

        if hold_back(self._state, provider or trace.get_tracer_provider()):
            self._set_usual_spans(USUAL)
        else:
            _log.warning(
                "Overrides can't hold back spans: this needs a TracerProvider of "
                "opentelemetry-sdk, version 1.40 or later"
            )

    def tracer_provider(
        self, provider: TracerProvider | None = None, *, level: int | str = "DEBUG"
    ) -> TracerProvider:
        """A provider for spans that are too detailed to make at all times.

        Its tracers make a span only while the `traces` of an override are at `level` or more
        for the tracer's name. It wraps `provider`, or else the global one. Spans of other
        tracers are made as usual, and `tracing` lets overrides hold those back.
        """
        from opentelemetry import trace

        from hitari._tracing import RaisedTracerProvider

        provider = provider or trace.get_tracer_provider()
        number = _number(level)
        # One level less detailed than its spans.
        self._set_usual_spans(number + 10)
        return RaisedTracerProvider(self._state, provider, number)

    def follow(self, url: str) -> None:
        """Asks the control service at `url` for levels, from a thread of its own. Only
        `http` is supported.

        It goes on in processes that are forked from this one.
        """
        if self._url is not None:
            raise RuntimeError("this dial follows a control service already")
        self._url = url
        self._start()
        dial = weakref.ref(self)
        os.register_at_fork(after_in_child=lambda: (d := dial()) and d._forked())

    def wait(self, at_most: float) -> bool:
        """Blocks until the control service has answered once, or for `at_most` seconds.

        A service that calls this before it starts its work shows the detail of its start too.
        Returns whether there was an answer.
        """
        return self._answered.wait(at_most)

    def stop(self) -> None:
        """Stops asking, and goes back to the usual level when what is in force ends."""
        self._stopped.set()

    def _set_usual_spans(self, number: int) -> None:
        if self._usual_spans is None or number < self._usual_spans:
            self._usual_spans = number
            self._state.set_usual("traces", [("", number)])

    def _add(self, raised: _Raised) -> None:
        with self._lock:
            self._raised.append(raised)
            raised.update()
            self._tell_usual_logs()

    def _update(self) -> None:
        with self._lock:
            for raised in self._raised:
                try:
                    raised.update()
                except Exception:
                    _log.warning("Can't change a level", exc_info=True)
            self._tell_usual_logs()

    def _tell_usual_logs(self) -> None:
        # The first is what the service itself writes with. Some only pass on to another.
        for raised in self._raised:
            levels = raised.usual_levels()
            if levels:
                self._state.set_usual("logs", levels)
                return

    def _forked(self) -> None:
        # Threads don't survive a fork, and the lock may have been held.
        self._lock = threading.Lock()
        if not self._stopped.is_set():
            self._stopped = threading.Event()
            self._answered = threading.Event()
            self._start()

    def _start(self) -> None:
        # Several processes can share a host name, which is the name of the pod.
        instance = f"{socket.gethostname()}:{os.getpid()}"
        self._follower = follower = Follower(self._state, self._url, instance)
        thread = threading.Thread(
            target=self._follow, args=(follower,), name="hitari-dial", daemon=True
        )
        thread.start()

    def _follow(self, follower: Follower) -> None:
        self._reached = True
        # What gevent runs goes on in a forked process, where another follower takes over.
        while self._follower is follower and (not self._stopped.is_set() or self._state.names()):
            try:
                self._round(follower)
            except Exception:
                # What this logs goes through the service's own filters. If one of them fails,
                # overrides still have to start and end. Logging it could fail again.
                traceback.print_exc()
            if self._stopped.is_set():
                time.sleep(max(follower.pause(), 0.05))
            else:
                self._stopped.wait(follower.pause())

    def _ask(self, follower: Follower) -> bool:
        start = _start_real_thread()
        if start is None:
            return follower.ask()
        answers: list[bool | Exception] = []

        def ask() -> None:
            try:
                answers.append(follower.ask())
            except Exception as error:
                answers.append(error)

        start(ask, ())
        # A fork may leave the thread behind.
        while not answers and self._follower is follower:
            time.sleep(0.02)
        answer = answers[0] if answers else False
        if isinstance(answer, Exception):
            raise answer
        return answer

    def _round(self, follower: Follower) -> None:
        # An end doesn't wait for an answer.
        if follower.expire():
            self._update()
            self._tell()
        if self._stopped.is_set():
            return
        try:
            is_changed = self._ask(follower)
        except ConnectionError as error:
            was_reached, self._reached = self._reached, False
            if was_reached:
                _log.warning("Can't ask about overrides, trying again: %s", error)
            return
        if self._follower is not follower:
            return
        self._reached = True
        # Without a change there can still be new loggers.
        self._update()
        self._answered.set()
        if is_changed:
            self._tell()

    def _tell(self) -> None:
        names = self._state.names()
        _log.info("Changed the level of this service's telemetry: %s", names)


def _number(level: int | str) -> int:
    names = {"TRACE": 5, "DEBUG": 10, "INFO": 20, "WARNING": 30, "ERROR": 40}
    return level if isinstance(level, int) else names[level.upper()]
