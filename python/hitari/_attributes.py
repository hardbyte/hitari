"""Finds the attributes of a record and of the spans around it."""

from __future__ import annotations

from collections.abc import Callable, Mapping
from typing import Any
from weakref import WeakKeyDictionary

try:
    from opentelemetry import trace
except ImportError:
    trace = None

_parents: WeakKeyDictionary[Any, Any] = WeakKeyDictionary()
"""The span that each span is in."""


def _text(value: object) -> str:
    # As the other libraries write it.
    return str(value).lower() if isinstance(value, bool) else str(value)


def finder(
    own: Mapping[str, Any], context: Any = None, message: Callable[[], str] | None = None
) -> Callable[[str], list[str]]:
    """Gives the values of an attribute, in `own` and on the spans around. `message` is one too,
    as it is in `tracing`."""

    def find(name: str) -> list[str]:
        found = [_text(own[name])] if name in own else []
        if name == "message" and message is not None:
            try:
                found = [message()]
            except Exception:
                # Its arguments don't fit. Whoever writes the record reports that.
                found = []
        span = trace.get_current_span(context) if trace else None
        while span is not None:
            # Spans that aren't recorded have none.
            attributes = getattr(span, "attributes", None) or {}
            if name in attributes:
                found.append(_text(attributes[name]))
            span = _parents.get(span)
        return found

    return find


def put_in(span: Any, around: Any) -> None:
    if around.get_span_context().is_valid:
        _parents[span] = around


def span_processor() -> Any:
    from opentelemetry.sdk.trace import SpanProcessor

    class Spans(SpanProcessor):
        def on_start(self, span: Any, parent_context: Any = None) -> None:
            put_in(span, trace.get_current_span(parent_context))

    return Spans()
