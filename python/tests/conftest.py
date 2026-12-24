import json
import logging
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from hitari import Dial


class Control:
    """Stands in for the control service. The real one is tested in `tests/cluster.sh`."""

    def __init__(self):
        self.overrides = []
        self.questions = []
        control = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                assert self.path == "/v1/overrides"
                body = self.rfile.read(int(self.headers["content-length"]))
                overrides = control.overrides
                control.questions.append(json.loads(body))
                told = [dict(o, uid=o["name"], endsIn=o["endsAt"] - time.time()) for o in overrides]
                for one in told:
                    del one["endsAt"]
                answer = json.dumps({"overrides": told}).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(answer)))
                self.end_headers()
                self.wfile.write(answer)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def report(self, name="x"):
        """What the service last said about an override."""
        reports = self.questions[-1]["overrides"] if self.questions else []
        return next((report for report in reports if report["uid"] == name), {})

    def ask(self, logs=None, traces=None, seconds=60, name="x", **more):
        ends = time.time() + seconds
        asked = {"logs": _levels(logs), "traces": _levels(traces)}
        self.overrides = [{"name": name, **asked, "endsAt": ends, **more}]


def _levels(text):
    """Levels as the control service tells them."""
    parts = [part.rpartition("=") for part in text.split(",")] if text else []
    return [{"target": target, "level": level} for target, _, level in parts] or None


@pytest.fixture
def control():
    control = Control()
    yield control
    control.server.shutdown()


@pytest.fixture
def follow(control):
    """Follows the control service, and returns once its first answer is in force."""
    dials = []

    def follow(dial: Dial):
        dials.append(dial)
        dial.follow(control.url)
        assert dial.wait(5)
        return dial

    yield follow
    control.overrides = []
    for dial in dials:
        dial.close()


@pytest.fixture
def fresh_logging():
    """Puts back the root logger as it was."""
    root = logging.root
    before = root.level, root.handlers[:]
    root.handlers = []
    yield root
    root.setLevel(before[0])
    root.handlers = before[1]


def equal(name, value):
    """A condition as the control service tells it."""
    return {"attribute": {"name": name, "is": "equal", "value": value}}


class Kept(logging.Handler):
    def __init__(self, level=0):
        super().__init__(level)
        self.kept = []

    def emit(self, record):
        self.kept.append(record.getMessage())


@pytest.fixture
def kept():
    return Kept()


def until(what, seconds=8):
    end = time.monotonic() + seconds
    while not what():
        assert time.monotonic() < end, "it took too long"
        time.sleep(0.02)
