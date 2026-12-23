"""Raises loguru.

loguru skips a call early when no handler wants its level. So the usual handler stays as it is,
and a second one for the same sink exists only while something is raised. It gets what the
usual one doesn't.
"""

from __future__ import annotations

import logging
import os
from collections.abc import Callable
from typing import Any

from loguru import logger

from hitari._attributes import finder
from hitari._core import State


def _filter(wanted: Any) -> Callable[[Any], bool]:
    """What loguru makes of its `filter` option."""
    if wanted is None:
        return lambda _: True
    if callable(wanted):
        return wanted
    if isinstance(wanted, str):
        if not wanted:
            return lambda record: record["name"] is not None
        return lambda record: f"{record['name']}.".startswith(f"{wanted}.")

    def number(level: Any) -> Any:
        if isinstance(level, bool):
            return 0 if level else False
        return logger.level(level).no if isinstance(level, str) else level

    levels = {module: number(level) for module, level in wanted.items()}

    def by_level(record: Any) -> bool:
        name = record["name"]
        while True:
            level = levels.get(name)
            if level is False:
                return False
            if level is not None:
                return record["level"].no >= level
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
        came_from = {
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
    def __init__(self, state: State, sink: Any, options: dict[str, Any]) -> None:
        if isinstance(sink, (str, os.PathLike)):
            raise TypeError("open the file yourself, as two handlers write to it")
        options = dict(options)
        level = options.pop("level", "DEBUG")
        self._number = logger.level(level).no if isinstance(level, str) else level
        self._is_wanted = _filter(options.pop("filter", None))
        self._state = state
        self._output = state.output()
        self._sink = sink
        self._options = options
        self._lowest: int | None = None
        self._extra: int | None = None
        self.usual = logger.add(sink, level=level, filter=self._is_wanted, **options)

    def update(self) -> None:
        lowest = self._state.lowest()
        if lowest == self._lowest:
            return
        before = self._extra
        self._extra = None
        if lowest is not None:
            self._extra = logger.add(
                self._sink, level=lowest, filter=self._is_added, **self._options
            )
        self._lowest = lowest
        if before is not None:
            try:
                logger.remove(before)
            except ValueError:
                # The service removed all handlers itself.
                pass

    def _is_added(self, record: Any) -> bool:
        number = record["level"].no
        if number >= self._number and self._is_wanted(record):
            return False
        find = finder(record["extra"])
        return self._output.add(record["name"] or "", number, find)
