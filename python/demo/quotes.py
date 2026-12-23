"""`GET /quotes/{id}` gives a quote. It logs with `logging`, and exports spans to standard error
when `SPANS` is set. An override makes both more detailed."""

import logging
import os
import re
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import ConsoleSpanExporter, SimpleSpanProcessor

from hitari import Dial

logging.basicConfig(level=logging.INFO, format="%(levelname)s %(name)s %(message)s")
provider = TracerProvider()
if os.environ.get("SPANS"):
    provider.add_span_processor(SimpleSpanProcessor(ConsoleSpanExporter()))
trace.set_tracer_provider(provider)

dial = Dial("quotes")
dial.logging()
provider.add_span_processor(dial.spans())
dial.tracing(provider)
if url := os.environ.get("HITARI_URL"):
    dial.follow(url)
    # Then an override also shows how the service starts.
    dial.wait(1)

tracer = trace.get_tracer("quotes")
database = dial.tracer_provider(provider).get_tracer("quotes.database")


def look_up(number: int) -> int:
    with database.start_as_current_span("SELECT quotes"):
        logging.getLogger("quotes.database").debug("Looked up quote %d", number)
        return 100 + number % 7 * 25


class Handler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        found = re.fullmatch(r"/quotes/(\d+)", self.path)
        customer = self.headers.get("x-customer-id", "")
        with tracer.start_as_current_span("GET /quotes/{id}") as span:
            span.set_attribute("customer.id", customer)
            reply = f"{look_up(int(found[1]))}\n" if found else ""
            self.send_response(200 if found else 404)
            self.send_header("content-length", str(len(reply)))
            self.end_headers()
            self.wfile.write(reply.encode())
            logging.getLogger("quotes").info("Answered")

    def log_message(self, *_: object) -> None:
        pass


ThreadingHTTPServer(("0.0.0.0", 3000), Handler).serve_forever()
