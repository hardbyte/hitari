import logging

import pytest
from conftest import equal, until
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from hitari import Dial


@pytest.fixture
def exporter():
    return InMemorySpanExporter()


@pytest.fixture
def provider(exporter):
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(exporter))
    return provider


def test_an_attribute_of_any_span_around(fresh_logging, kept, provider, control, follow):
    fresh_logging.addHandler(kept)
    dial = Dial("shop")
    dial.logging()
    provider.add_span_processor(dial.spans())
    control.ask(logs="o1=debug", when=equal("customer.id", "42"))
    follow(dial)
    kept.kept.clear()
    tracer, log = provider.get_tracer("shop"), logging.getLogger("o1")
    with tracer.start_as_current_span("request") as request:
        with tracer.start_as_current_span("inner"):
            log.debug("not known yet")
            request.set_attribute("customer.id", 42)
            log.debug("yes")
    log.debug("outside")
    assert kept.kept == ["yes"]


def test_detailed_spans_are_made_only_while_raised(provider, exporter, control, follow):
    dial = Dial("shop")
    provider.add_span_processor(dial.spans())
    usual = provider.get_tracer("shop")
    sql = dial.tracer_provider(provider).get_tracer("sql")

    def request(customer):
        exporter.clear()
        with usual.start_as_current_span("request", attributes={"customer": customer}):
            with sql.start_as_current_span("transaction") as span:
                span.set_attribute("rows", 3)
                query = sql.start_span("query")
                with usual.start_as_current_span("inner"):
                    pass
                query.end()
        spans = {span.name: span for span in exporter.get_finished_spans()}
        ids = {span.context.span_id: name for name, span in spans.items()}
        assert "rows" not in spans["request"].attributes
        return {name: ids.get(span.parent and span.parent.span_id) for name, span in spans.items()}

    usually = {"request": None, "inner": "request"}
    assert request(42) == usually
    control.ask(traces="sql=debug", when=equal("customer", "42"))
    follow(dial)
    assert request(41) == usually
    raised = {
        "request": None,
        "transaction": "request",
        "query": "transaction",
        "inner": "transaction",
    }
    assert request(42) == raised
    until(lambda: control.report().get("spansAdded", 0) == 2)


def test_errors_pass_through_a_span_that_is_not_made(provider, exporter):
    sql = Dial("shop").tracer_provider(provider).get_tracer("sql")
    with pytest.raises(KeyError):
        with provider.get_tracer("shop").start_as_current_span("request"):
            try:
                with sql.start_as_current_span("query"):
                    raise ValueError
            except ValueError:
                raise KeyError from None
    (span,) = exporter.get_finished_spans()
    assert [e.attributes["exception.type"] for e in span.events] == ["KeyError"]


def test_levels_for_logs_and_for_traces_never_change_the_other(
    fresh_logging, kept, provider, exporter, control, follow
):
    fresh_logging.addHandler(kept)
    fresh_logging.setLevel(logging.INFO)
    dial = Dial("shop")
    dial.logging()
    log = logging.getLogger("o3")
    spans = dial.tracer_provider(provider).get_tracer("o3")

    def come_through():
        kept.kept.clear()
        exporter.clear()
        with spans.start_as_current_span("query"):
            log.debug("detail")
        return kept.kept, [span.name for span in exporter.get_finished_spans()]

    control.ask(logs="o3=debug")
    follow(dial)
    assert come_through() == (["detail"], [])
    control.ask(traces="o3=debug")
    until(lambda: come_through() == ([], ["query"]))
    question = control.questions[-1]
    assert question["usualLogs"].split(",")[0] == question["usualTraces"] == "info"


def test_a_service_without_spans_that_can_be_added_says_so(fresh_logging, kept, control, follow):
    fresh_logging.addHandler(kept)
    dial = Dial("shop")
    dial.logging()
    control.ask(traces="debug")
    follow(dial)
    until(lambda: control.report().get("problem") == {"cause": "noTraces"})
    assert control.report()["isRefused"]
