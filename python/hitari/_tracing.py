"""Spans that are only made while an override asks for them."""

from __future__ import annotations

from collections.abc import Iterator
from typing import Any

from opentelemetry import context as otel
from opentelemetry import trace
from opentelemetry.util._decorator import _agnosticcontextmanager

from hitari._attributes import finder, put_in
from hitari._core import State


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
            return self._tracer.start_span(name, context, kind, attributes, *args, **kwargs)
        # What is inside belongs to the span around this one.
        around = trace.get_current_span(context)
        span = trace.NonRecordingSpan(around.get_span_context())
        put_in(span, around)
        return span

    @_agnosticcontextmanager
    def start_as_current_span(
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
            with self._tracer.start_as_current_span(
                name,
                context,
                kind,
                attributes,
                links,
                start_time,
                record_exception,
                set_status_on_exception,
                end_on_exit,
            ) as span:
                yield span
        else:
            # What is inside belongs to the span around this one. That one isn't given out, as
            # what is meant for this span would end up on it.
            around = trace.get_current_span(context)
            with trace.use_span(around, record_exception=False, set_status_on_exception=False):
                yield trace.NonRecordingSpan(around.get_span_context())
