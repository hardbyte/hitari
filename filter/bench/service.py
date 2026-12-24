"""The same service as `examples/service.rs`, with `logging` and OpenTelemetry's SDK for Python."""

import logging
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.grpc.log_exporter import OTLPLogExporter
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter
from opentelemetry.instrumentation.logging.handler import LoggingHandler
from opentelemetry.sdk.logs import LoggerProvider
from opentelemetry.sdk.logs.export import BatchLogRecordProcessor
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor

from hitari import Dial

mode = os.environ.get("MODE", "library")
detail = int(os.environ.get("DETAIL", "10"))
endpoint = os.environ.get("OTLP_ENDPOINT", "http://127.0.0.1:4317")
resource = Resource.create({"service.name": "shop"})
traces = TracerProvider(resource=resource)
logs = LoggerProvider(resource=resource)
shop = logging.getLogger("shop")
usual, detailed = trace.NoOpTracer(), trace.NoOpTracer()
if mode == "none":
    shop.addHandler(logging.NullHandler())
    shop.setLevel(logging.CRITICAL)
else:
    traces.add_span_processor(
        BatchSpanProcessor(OTLPSpanExporter(endpoint=endpoint, insecure=True))
    )
    logs.add_log_record_processor(
        BatchLogRecordProcessor(OTLPLogExporter(endpoint=endpoint, insecure=True))
    )
    logging.basicConfig(level=logging.INFO, handlers=[LoggingHandler(logger_provider=logs)])
    usual = detailed = traces.get_tracer("shop")
if mode == "library":
    dial = Dial("shop")
    dial.logging()
    traces.add_span_processor(dial.spans())
    dial.tracing(traces)
    detailed = dial.tracer_provider(traces).get_tracer("shop")
    dial.follow(os.environ.get("HITARI_URL", "http://127.0.0.1:8080"))
    dial.wait(1)
elif mode == "everything":
    shop.setLevel(logging.DEBUG)


def work(customer: str) -> int:
    total = 0
    with usual.start_as_current_span("request", attributes={"customer.id": customer}):
        with detailed.start_as_current_span("prices", attributes={"level": "DEBUG"}):
            for item in range(detail):
                price = 100 + item % 7 * 25
                shop.debug("Worked out a price", extra={"item": item, "price": price})
                total += price
            with usual.start_as_current_span("GET /stock"):
                pass
        shop.info("The order is ready", extra={"total": total})
    return total


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # Otherwise the body waits for the client's acknowledgement of the headers.
    disable_nagle_algorithm = True

    def do_GET(self) -> None:
        reply = str(work(self.headers.get("x-customer-id", "1"))).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, *_: object) -> None:
        pass


ThreadingHTTPServer(("127.0.0.1", 3000), Handler).serve_forever()
