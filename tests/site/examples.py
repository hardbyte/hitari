#!/usr/bin/env python3
"""Compiles the Rust of the website, and has the collector check its configuration.

It takes both from site/index.html, so what is checked is what people copy. It needs cargo and docker.
"""

import pathlib
import subprocess
import tempfile
from html.parser import HTMLParser

PAGE = pathlib.Path(__file__).parents[2] / "site/index.html"
COLLECTOR = "otel/opentelemetry-collector-contrib:0.167.0"


class Examples(HTMLParser):
    """The text of each <pre> that has an id."""

    def __init__(self):
        super().__init__()
        self.found, self.current = {}, None

    def handle_starttag(self, tag, attrs):
        if tag == "pre":
            self.current = dict(attrs).get("id")

    def handle_endtag(self, tag):
        if tag == "pre":
            self.current = None

    def handle_data(self, data):
        if self.current:
            self.found[self.current] = self.found.get(self.current, "") + data


page = Examples()
page.feed(PAGE.read_text())
examples = page.found

with tempfile.TemporaryDirectory() as name:
    folder = pathlib.Path(name)
    subprocess.run(["bash", "-euc", examples["crates"]], cwd=folder, check=True)
    quarry = folder / "quarry"
    main = quarry / "src/main.rs"
    main.write_text(examples["mainrs"])
    subprocess.run(["cargo", "check"], cwd=quarry, check=True)

    # The shorter examples leave out their imports, and a statement that belongs in main.
    startup, consumer = examples["link-rs"].split("// a queue", 1)
    main.write_text(
        examples["mainrs"]
        + "\n#[allow(dead_code)] mod customer {\n" + examples["customer-rs"] + "\n}\n"
        + "#[allow(dead_code)] mod queue {\n"
        + "use http::HeaderMap; use opentelemetry::{global, trace::TraceContextExt};\n"
        + "use opentelemetry_http::HeaderExtractor; use tracing::Span;\n"
        + "use opentelemetry_sdk::propagation::TraceContextPropagator;\n"
        + "use tracing_opentelemetry::OpenTelemetrySpanExt;\n"
        + "fn startup() {\n" + startup + "}\n// a queue" + consumer + "\n}\n"
    )
    subprocess.run(["cargo", "add", "http@1", "opentelemetry-http@0.33.1"], cwd=quarry, check=True)
    subprocess.run(["cargo", "check"], cwd=quarry, check=True)

    config = folder / "collector.yaml"
    config.write_text(
        examples["tail-yaml"]
        + """
receivers: { otlp: { protocols: { http: {} } } }
exporters: { debug: {} }
service: { pipelines: { traces: { receivers: [otlp], processors: [tail_sampling], exporters: [debug] } } }
"""
    )
    config.chmod(0o644)
    volume = f"{config}:/collector.yaml:ro"
    subprocess.run(
        ["docker", "run", "--rm", "-v", volume, COLLECTOR, "validate", "--config=/collector.yaml"],
        check=True,
    )
print("The examples are fine.")
