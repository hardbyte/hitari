"""What overrides add has a queue of its own, and takes no room of the usual."""

import logging
import threading

import pytest
from loguru import logger
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor, SpanExportResult
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from hitari import Dial


class Kept(logging.Handler):
    def __init__(self):
        super().__init__()
        self.said = []

    def emit(self, record):
        self.said.append(record.getMessage())


class Stuck(InMemorySpanExporter):
    """A collector that takes nothing until it is let go."""

    def __init__(self):
        super().__init__()
        self.gate = threading.Event()

    def export(self, spans) -> SpanExportResult:
        self.gate.wait()
        return super().export(spans)


@pytest.mark.parametrize("is_apart", [False, True])
def test_added_spans(control, follow, is_apart):
    usual, added = Stuck(), Stuck()
    dial, provider = Dial("shop", extra_per_second=1_000_000), TracerProvider()
    if is_apart:
        queues = (BatchSpanProcessor(usual), BatchSpanProcessor(added))
        provider.add_span_processor(dial.span_queues(*queues))
    else:
        provider.add_span_processor(BatchSpanProcessor(usual))
    shop = provider.get_tracer("shop")
    sql = dial.tracer_provider(provider).get_tracer("sql")
    control.ask(traces="sql=debug")
    follow(dial)
    for _ in range(700):
        with shop.start_as_current_span("request"):
            for _ in range(5):
                sql.start_span("row").end()
            with sql.start_as_current_span("query"), shop.start_as_current_span("send"):
                pass
    usual.gate.set()
    added.gate.set()
    provider.force_flush()
    kept = [span.name for span in usual.get_finished_spans()]
    if not is_apart:
        # The queue has room for 2,048, and drops the oldest.
        assert kept.count("request") < 700
        return
    assert (kept.count("request"), kept.count("send"), len(kept)) == (700, 700, 1400)
    names = {span.name for span in added.get_finished_spans()}
    assert names == {"query", "row"}
    # They are in the same traces.
    around = {span.context.span_id: span for span in added.get_finished_spans()}
    sends = [span for span in usual.get_finished_spans() if span.name == "send"]
    inside = [s for s in sends if s.parent.span_id in around]
    assert inside
    assert all(around[s.parent.span_id].context.trace_id == s.context.trace_id for s in inside)
    provider.shutdown()


def test_added_records(fresh_logging, kept, control, follow):
    usual, added = Kept(), Kept()
    fresh_logging.addHandler(usual)
    # Another handler, such as the console, still has both.
    fresh_logging.addHandler(kept)
    dial = Dial("shop")
    dial.attach_logging(added={usual: added})
    control.ask(logs="q1=debug,q2=off")
    follow(dial)
    for one in (usual, added):
        one.said.clear()
    kept.kept.clear()
    logging.getLogger("q1").debug("more")
    logging.getLogger("q1").warning("usual")
    logging.getLogger("q2").warning("held back")
    assert (usual.said, added.said, kept.kept) == (["usual"], ["more"], ["more", "usual"])
    dial.close()
    logging.getLogger("q1").debug("more")
    logging.getLogger("q2").warning("again")
    assert (usual.said, added.said) == (["usual", "again"], ["more"])


def test_added_records_of_a_handler_that_no_logger_has(fresh_logging, control, follow):
    """As with that of a queue's listener."""
    usual, added = Kept(), Kept()
    dial = Dial("shop")
    dial.attach_logging(usual, added={usual: added})
    control.ask(logs="q3=debug")
    follow(dial)
    usual.said.clear()
    added.said.clear()
    logging.getLogger("q3").debug("more")
    assert (usual.said, added.said) == ([], ["more"])


def test_a_handler_that_it_is_not_for():
    with pytest.raises(ValueError):
        Dial("shop").attach_logging(Kept(), added={Kept(): Kept()})


def test_added_records_of_loguru(control, follow):
    logger.remove()
    usual, added = [], []
    dial = Dial("shop")
    dial.add_loguru(usual.append, added=added.append, format="{message}", level="INFO")
    control.ask(logs="debug")
    follow(dial)
    usual.clear()
    added.clear()
    logger.debug("more")
    logger.info("usual")
    assert (usual, added) == (["usual\n"], ["more\n"])
    logger.remove()
