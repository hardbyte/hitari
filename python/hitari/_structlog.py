"""Changes the level of structlog.

structlog decides by the class of its loggers, which has methods that do nothing for the levels it
skips. Loggers are kept for good, so their class can't be exchanged. While an override is in force,
it gets the methods of a more detailed class instead, and a gate in the one that they all call.
"""

from __future__ import annotations

import sys
from collections import ChainMap
from typing import Any

import structlog
from structlog import contextvars

from hitari._attributes import event_of, finder
from hitari._core import State

_NUMBERS = {"notset": 0, "debug": 10, "info": 20, "warning": 30, "error": 40, "critical": 50}

_GATE = "_proxy_to_logger"

# Where an async method was called, as it goes on in another thread. This isn't public. Without it,
# those have no module.
_called_from = getattr(contextvars, "_ASYNC_CALLING_STACK", None)


def _module() -> str:
    """The module that logs."""
    frame = _called_from.get(None) if _called_from else None
    frame = frame or sys._getframe(1)
    while frame is not None:
        name = frame.f_globals.get("__name__") or ""
        if not name.startswith(("structlog.", "hitari.")):
            return name
        frame = frame.f_back
    return ""


def _text(event: Any, args: tuple[Any, ...]) -> str:
    return str(event % args if args else event)


class RaisedStructlog:
    def __init__(self, state: State) -> None:
        wanted = structlog.get_config()["wrapper_class"]
        above = wanted.__mro__ if isinstance(wanted, type) else ()
        # A class of the service's own can be on top of it.
        numbers = {structlog.make_filtering_bound_logger(n): n for n in _NUMBERS.values()}
        found = next((c for c in above if c in (structlog.stdlib.BoundLogger, *numbers)), None)
        if found is None:
            raise TypeError(
                f"can't change the level of {wanted!r}: give structlog.configure a wrapper_class "
                "from structlog.make_filtering_bound_logger(), or structlog.stdlib.BoundLogger"
            )
        self._class = found
        self._state = state
        # Then the loggers of `logging` decide.
        self._is_standard = found is structlog.stdlib.BoundLogger
        self._number = numbers.get(found, 0)
        self._output = None if self._is_standard else state.output("logs")
        self._lowest: int | None = None
        self._before: dict[str, Any] = {}
        """What the class itself had, or None for what it inherits."""

    def usual_levels(self) -> list[tuple[str, int]]:
        return [] if self._is_standard else [("", self._number)]

    def update(self) -> None:
        lowest = self._state.lowest("logs")
        if lowest == self._lowest:
            return
        self._lowest = lowest
        if lowest is None:
            self._put_back()
            return
        # The gate comes first and goes last, so that nothing gets past it.
        if not self._before:
            self._replace(_GATE, self._gate())
        self._put_back(all_but=1)
        if self._is_standard or lowest >= self._number:
            return
        level = max(n for n in _NUMBERS.values() if n <= lowest)
        for name, method in vars(structlog.make_filtering_bound_logger(level)).items():
            if not name.startswith("_"):
                self._replace(name, method)

    def _replace(self, name: str, value: Any) -> None:
        self._before[name] = vars(self._class).get(name)
        setattr(self._class, name, value)

    def _put_back(self, all_but: int = 0) -> None:
        while len(self._before) > all_but:
            name, before = self._before.popitem()
            if before is None:
                delattr(self._class, name)
            else:
                setattr(self._class, name, before)

    def _gate(self) -> Any:
        usual = getattr(self._class, _GATE)

        def gate(
            logger: Any, /, method_name: str, event: Any = None, *args: Any, **own: Any
        ) -> Any:
            named = getattr(logger._logger, "name", None)
            target = named if isinstance(named, str) else _module()
            around = ChainMap(own, structlog.get_context(logger), contextvars.get_contextvars())
            find = finder(around, message=lambda: _text(event, args))
            if self._output is not None:
                number = _NUMBERS.get(method_name, self._number)
                is_usual = number >= self._number
                if not self._output.lets(target, number, is_usual, False, find):
                    return None
            token = event_of.set((target, find))
            try:
                return usual(logger, method_name, event, *args, **own)
            finally:
                event_of.reset(token)

        return gate
