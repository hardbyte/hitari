"""Changes the level of loguru.

loguru skips a call early when no handler wants its level. So the usual handler keeps its level,
and a second one exists only while an override asks for more. It gets what the usual one doesn't,
and writes to the same sink unless another is given.
"""

from __future__ import annotations

import logging
import os
from collections.abc import Callable
from typing import Any

from loguru import logger

from hitari._attributes import finder
from hitari._core import State


def _numbers(levels: dict[Any, Any]) -> dict[Any, Any]:
    """The number of each module's level, or False when it is off."""

    def number(level: Any) -> Any:
        if isinstance(level, bool):
            return 0 if level else False
        return logger.level(level).no if isinstance(level, str) else level

    return {module: number(level) for module, level in levels.items()}


def _filter(wanted: Any) -> Callable[[Any], bool]:
    """What loguru makes of its `filter` option."""
    if wanted is None:
        return lambda _: True
    if callable(wanted):
        chosen: Callable[[Any], bool] = wanted
        return chosen
    if isinstance(wanted, str):
        if not wanted:
            return lambda record: record["name"] is not None
        return lambda record: f"{record['name']}.".startswith(f"{wanted}.")

    levels = _numbers(wanted)

    def by_level(record: Any) -> bool:
        name = record["name"]
        while True:
            level = levels.get(name)
            if level is False:
                return False
            if level is not None:
                return bool(record["level"].no >= level)
            if not name:
                return True
            name = name.rpartition(".")[0]

    return by_level


_STANDARD = set(vars(logging.makeLogRecord({}))) | {"message", "asctime"}
"""What each record of `logging` has. The rest was given as `extra`."""


class LoguruHandler(logging.Handler):
    """Passes records of `logging` on to loguru, under the name of their logger."""

    def emit(self, record: logging.LogRecord) -> None:
        extra = {k: v for k, v in vars(record).items() if k not in _STANDARD}
        came_from: Any = {
            "name": record.name,
            "function": record.funcName,
            "line": record.lineno,
            "module": record.module,
        }
        try:
            level: str | int = logger.level(record.levelname).name
        except ValueError:
            level = record.levelno
        try:
            to = logger.bind(**extra).patch(lambda r: r.update(came_from))
            to.opt(exception=record.exc_info).log(level, record.getMessage())
        except Exception:
            self.handleError(record)


class RaisedLoguru:
    def __init__(self, state: State, sink: Any, options: dict[str, Any], added: Any = None) -> None:
        if isinstance(sink, (str, os.PathLike)) or isinstance(added, (str, os.PathLike)):
            raise TypeError("open the file yourself, as two handlers write to it")
        options = dict(options)
        level = options.pop("level", "DEBUG")
        self._number = logger.level(level).no if isinstance(level, str) else level
        wanted = options.pop("filter", None)
        self._is_wanted = _filter(wanted)
        self._named = _numbers(wanted) if isinstance(wanted, dict) else {}
        self._state = state
        self._output = state.output("logs")
        self._added = sink if added is None else added
        self._options = options
        self._lowest: int | None = None
        self._extra: int | None = None
        self.usual = logger.add(sink, level=level, filter=self._is_kept, **options)

    def usual_levels(self) -> list[tuple[str, int]]:
        levels = {"": self._number}
        for name, number in self._named.items():
            # Above all levels when it is off.
            levels[name or ""] = 1000 if number is False else max(number, self._number)
        return list(levels.items())

    def update(self) -> None:
        lowest = self._state.lowest("logs") if self._is_there() else None
        if lowest == self._lowest:
            return
        before = self._extra
        self._extra = None
        if lowest is not None:
            self._extra = logger.add(
                self._added, level=lowest, filter=self._is_added, **self._options
            )
        self._lowest = lowest
        if before is not None:
            try:
                logger.remove(before)
            except ValueError:
                # The service removed all handlers itself.
                pass

    def _is_there(self) -> bool:
        """Whether the usual handler is still there. The service can remove it at any time."""
        # loguru has nothing public that says so.
        return self.usual in getattr(getattr(logger, "_core", None), "handlers", (self.usual,))

    def _is_kept(self, record: Any) -> bool:
        if not self._is_wanted(record):
            return False
        return self._lowest is None or self._lets(record, True)

    def _is_added(self, record: Any) -> bool:
        if record["level"].no >= self._number and self._is_wanted(record):
            return False
        if not self._is_there():
            return False
        return self._lets(record, False)

    def _lets(self, record: Any, is_usual: bool) -> bool:
        find = finder(record["extra"], message=lambda: record["message"])
        return self._output.lets(record["name"] or "", record["level"].no, is_usual, False, find)
