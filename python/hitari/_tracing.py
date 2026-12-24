"""Spans that overrides add or hold back."""

from __future__ import annotations

from collections.abc import Iterator
from contextvars import ContextVar
from typing import Any
from weakref import WeakValueDictionary

from opentelemetry import context as otel
from opentelemetry import trace
from opentelemetry.util._decorator import _agnosticcontextmanager

from hitari._attributes import _numbers, finder, put_in
from hitari._core import Output, State

USUAL = 20
"""The level of spans that are made at all times, as `tracing` has it in Rust: `info`."""

_is_decided: ContextVar[bool] = ContextVar("hitari_is_decided", default=False)
"""Whether an override has already let through the span that is being made."""


_added: WeakValueDictionary[tuple[int, int], trace.Span] = WeakValueDictionary()
"""The spans that overrides added and that have not ended, by the numbers of their trace and their
own."""


def span_queues(usual: Any, added: Any) -> Any:
    from opentelemetry.sdk.trace import SpanProcessor

    class Queues(SpanProcessor):
        def on_start(self, span: Any, parent_context: Any = None) -> None:
            usual.on_start(span, parent_context)
            added.on_start(span, parent_context)

        def on_end(self, span: Any) -> None:
            context = span.get_span_context()
            is_added = _added.pop((context.trace_id, context.span_id), None) is not None
            (added if is_added else usual).on_end(span)

        def shutdown(self) -> None:
            # The usual ones first, as a service that stops may not have the time for both.
            usual.shutdown()
            added.shutdown()

        def force_flush(self, timeout_millis: int = 30_000) -> bool:
            is_done = usual.force_flush(timeout_millis)
            return bool(added.force_flush(timeout_millis) and is_done)

    return Queues()


def hold_back(state: State, provider: Any) -> bool:
    """Lets overrides hold back the spans of all tracers of an SDK's provider.

    OpenTelemetry calls this a tracer configurator. Its specification has it in development, so
    the SDK keeps the names private, and they can change. Returns whether they are as expected.
    """
    configure = getattr(provider, "_set_tracer_configurator", None)
    before = getattr(provider, "_tracer_configurator", None)
    if configure is None or before is None:
        return False
    output = state.output("traces")

    def configurator(scope: Any) -> _Config:
        return _Config(state, output, scope.name, before(scope))

    try:
        configure(tracer_configurator=configurator)
    except TypeError:
        return False
    return True


class _Config:
    """What the SDK asks each time that a tracer starts a span. A tracer that is not enabled
    gives out a span that isn't recorded, and what is inside belongs to the span around it."""

    def __init__(self, state: State, output: Output, name: str, usual: Any) -> None:
        self._state = state
        self._output = output
        self._name = name
        self._usual = usual

    @property
    def is_enabled(self) -> bool:
        if not self._usual.is_enabled:
            return False
        if _is_decided.get() or self._state.lowest("traces") is None:
            return True
        # The SDK doesn't say which attributes the span will have.
        return self._output.lets(self._name, USUAL, True, True, finder({}))


class RaisedTracerProvider(trace.TracerProvider):
    def __init__(self, state: State, provider: trace.TracerProvider, number: int) -> None:
        self._state = state
        self._provider = provider
        self._number = number
        self._output = state.output("traces")

    def get_tracer(self, instrumenting_module_name: str, *args: Any, **kwargs: Any) -> trace.Tracer:
        tracer = self._provider.get_tracer(instrumenting_module_name, *args, **kwargs)
        return _Tracer(self, tracer, instrumenting_module_name)

    def is_added(self, name: str, own: Any, context: otel.Context | None) -> bool:
        lowest = self._state.lowest("traces")
        if lowest is None or self._number < lowest:
            return False
        find = finder(own or {}, context)
        return self._output.lets(name, self._number, False, True, find)


class _Tracer(trace.Tracer):
    def __init__(self, provider: RaisedTracerProvider, tracer: trace.Tracer, name: str) -> None:
        self._provider = provider
        self._tracer = tracer
        self._name = name

    def start_span(
        self,
        name: str,
        context: otel.Context | None = None,
        kind: trace.SpanKind = trace.SpanKind.INTERNAL,
        attributes: Any = None,
        *args: Any,
        **kwargs: Any,
    ) -> trace.Span:
        if self._provider.is_added(self._name, attributes, context):
            return self._make(name, context, kind, attributes, *args, **kwargs)
        # What is inside belongs to the span around this one.
        around = trace.get_current_span(context)
        span = trace.NonRecordingSpan(around.get_span_context())
        put_in(span, around)
        return span

    def _make(self, *args: Any, **kwargs: Any) -> trace.Span:
        token = _is_decided.set(True)
        try:
            span = self._tracer.start_span(*args, **kwargs)
        finally:
            _is_decided.reset(token)
        _added[_numbers(span)] = span
        return span

    @_agnosticcontextmanager
    def start_as_current_span(  # type: ignore[override]
        self,
        name: str,
        context: otel.Context | None = None,
        kind: trace.SpanKind = trace.SpanKind.INTERNAL,
        attributes: Any = None,
        links: Any = None,
        start_time: int | None = None,
        record_exception: bool = True,
        set_status_on_exception: bool = True,
        end_on_exit: bool = True,
    ) -> Iterator[trace.Span]:
        if self._provider.is_added(self._name, attributes, context):
            span = self._make(
                name,
                context,
                kind,
                attributes,
                links,
                start_time,
                record_exception,
                set_status_on_exception,
            )
            with trace.use_span(span, end_on_exit, record_exception, set_status_on_exception):
                yield span
        else:
            # What is inside belongs to the span around this one. That one isn't given out, as
            # what is meant for this span would end up on it.
            around = trace.get_current_span(context)
            with trace.use_span(around, record_exception=False, set_status_on_exception=False):
                yield trace.NonRecordingSpan(around.get_span_context())
