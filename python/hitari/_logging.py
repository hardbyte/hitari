"""Changes the level of the standard library's `logging`.

A logger's level decides before there is a record. So while an override asks for more, its loggers
let more through, and each handler gets a gate that decides about each record. An override that
asks for less only needs the gates.
"""

from __future__ import annotations

import logging
from collections.abc import Iterator, Mapping
from weakref import WeakKeyDictionary

from hitari._attributes import event_of, finder
from hitari._core import Output, State

_log = logging.getLogger("hitari")

MOST_NAMED = 50
"""Of the loggers that have a level of their own, how many are told to the control service."""


def _loggers() -> list[logging.Logger]:
    known = list(logging.root.manager.loggerDict.values())
    return [logging.root, *(log for log in known if isinstance(log, logging.Logger))]


def _used() -> dict[logging.Handler, None]:
    """All handlers that a logger has, each once and in order."""
    handlers = (handler for log in _loggers() for handler in log.handlers)
    return {handler: None for handler in handlers if not isinstance(handler, _Extra)}


def _above(logger: logging.Logger | None) -> Iterator[logging.Logger]:
    while logger is not None:
        yield logger
        logger = logger.parent


class _Gate(logging.Filter):
    """The last filter of a handler, while an override is in force."""

    def __init__(
        self, raised: RaisedLogging, handler: logging.Handler, output: Output | None
    ) -> None:
        super().__init__()
        self.raised = raised
        self.handler = handler
        self.output = output
        self.number = handler.level
        self.lowered: int | None = None
        self.added = raised.added.get(handler)

    def filter(self, record: logging.LogRecord) -> bool:
        logger = logging.root.manager.loggerDict.get(record.name)
        if not isinstance(logger, logging.Logger):
            logger = logging.root
        is_usual = record.levelno >= max(self.raised.usual_level(logger), self.number)
        if self.output is None:
            return is_usual
        is_written = self._lets(record, self.output, is_usual)
        if is_written and not is_usual and self.added is not None:
            # It has a queue of its own, so that it takes no room of the usual records.
            self.added.handle(record)
            return False
        return is_written

    def _lets(self, record: logging.LogRecord, output: Output, is_usual: bool) -> bool:
        find = finder(record.__dict__, message=record.getMessage)
        event = event_of.get()
        if event is not None and event[0] == record.name:
            in_event, in_record = event[1], find
            find = lambda name: in_event(name) or in_record(name)  # noqa: E731
        return output.lets(record.name, record.levelno, is_usual, False, find)


class _Extra(logging.Handler):
    """Gives what an override adds to a handler that no logger has.

    Such a handler can still get the usual records, from the listener of a queue. So it is not
    itself that the root logger gets while an override is in force.
    """

    def __init__(self, raised: RaisedLogging, handler: logging.Handler, output: Output) -> None:
        super().__init__()
        self.gate = _Gate(raised, handler, output)

    def emit(self, record: logging.LogRecord) -> None:
        gate = self.gate
        logger = logging.getLogger(record.name)
        if record.levelno >= gate.raised.usual_level(logger):
            self._last_resort(logger, record)
        elif gate.output is not None and gate._lets(record, gate.output, False):
            (gate.added or gate.handler).handle(record)

    def _last_resort(self, logger: logging.Logger, record: logging.LogRecord) -> None:
        """Does what `logging` does when there are no handlers, as now there is this one."""
        last = logging.lastResort
        for log in _above(logger):
            if any(not isinstance(handler, _Extra) for handler in log.handlers):
                return
            if not log.propagate:
                break
        if last is not None and record.levelno >= last.level:
            last.handle(record)


class RaisedLogging:
    def __init__(
        self,
        state: State,
        handlers: tuple[logging.Handler, ...],
        added: Mapping[logging.Handler, logging.Handler] | None = None,
    ) -> None:
        self._state = state
        self.added = dict(added or {})
        self._given = handlers
        self._outputs: WeakKeyDictionary[logging.Handler, Output] = WeakKeyDictionary()
        self._gates: dict[logging.Handler, _Gate] = {}
        self._extras: dict[logging.Handler, _Extra] = {}
        self._levels: dict[logging.Logger, tuple[int, int]] = {}
        """The level that a logger had, and the one it has instead."""
        self._is_told = False

    def _handlers(self) -> list[logging.Handler]:
        """Those that this is for. Services and web servers can configure theirs at any time."""
        if self._given:
            return list(self._given)
        gates, found = self._gates, _used()
        usual = {h: gates[h].number if h in gates else h.level for h in found}
        return [
            handler
            for handler, level in usual.items()
            if level < logging.ERROR and not isinstance(handler, logging.NullHandler)
        ]

    def _output(self, handler: logging.Handler) -> Output:
        if handler not in self._outputs:
            self._outputs[handler] = self._state.output("logs")
        return self._outputs[handler]

    def usual_level(self, logger: logging.Logger) -> int:
        """The effective level that the logger has at other times."""
        for log in _above(logger):
            usual, lowered = self._levels.get(log, (log.level, log.level))
            level = usual if log.level == lowered else log.level
            if level:
                return level
        return logging.NOTSET

    def usual_levels(self) -> list[tuple[str, int]]:
        """The lowest usual level: for all loggers, and for those with one of their own."""
        gates, handlers = self._gates, self._handlers()
        if not handlers:
            return []
        lowest = min(gates[h].number if h in gates else h.level for h in handlers)
        own = [log for log in _loggers()[1:] if self._levels.get(log, (log.level,))[0]]
        levels = [("", self.usual_level(logging.root))]
        levels += [(log.name, self.usual_level(log)) for log in own[:MOST_NAMED]]
        return [(name, max(level, lowest)) for name, level in levels]

    def update(self) -> None:
        lowest = self._state.lowest("logs")
        if lowest is None:
            self._end()
            return
        # The gates come first, so that no handler gets more than it should.
        self._add_gates(lowest)
        # A logger that is made later takes its level from the one it is under.
        for target in self._state.targets("logs"):
            logging.getLogger(target)
        for logger in _loggers():
            usual = self.usual_level(logger)
            wanted = self._state.lowest_for("logs", logger.name)
            if wanted is not None and wanted < usual:
                self._set(logger, wanted)
            else:
                self._restore(logger)

    def _set(self, logger: logging.Logger, level: int) -> None:
        usual, lowered = self._levels.get(logger, (logger.level, logger.level))
        if logger.level != lowered:
            # The service changed it itself.
            usual = logger.level
        if logger.level != level:
            self._levels[logger] = (usual, level)
            logger.setLevel(level)

    def _restore(self, logger: logging.Logger) -> None:
        if logger in self._levels:
            usual, lowered = self._levels[logger]
            if logger.level == lowered:
                logger.setLevel(usual)
            del self._levels[logger]

    def _add_gates(self, lowest: int) -> None:
        used, wanted = _used(), self._handlers()
        if not wanted and not self._is_told:
            self._is_told = True
            _log.warning("No logger has a handler, so overrides can't change what is logged")
        for handler in wanted:
            if handler not in used and handler not in self._extras:
                self._extras[handler] = _Extra(self, handler, self._output(handler))
                logging.root.addHandler(self._extras[handler])
        for handler in used:
            gate = self._gates.get(handler)
            if gate is None:
                output = self._output(handler) if handler in wanted else None
                gate = _Gate(self, handler, output)
                self._gates[handler] = gate
                handler.addFilter(gate)
            if gate.output is not None and lowest < gate.number:
                gate.lowered = lowest
                handler.setLevel(lowest)

    def _end(self) -> None:
        for logger in list(self._levels):
            self._restore(logger)
        for handler, gate in self._gates.items():
            if gate.lowered is not None and handler.level == gate.lowered:
                handler.setLevel(gate.number)
            handler.removeFilter(gate)
        self._gates.clear()
        for extra in self._extras.values():
            logging.root.removeHandler(extra)
        self._extras.clear()
