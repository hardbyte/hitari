"""Services whose threads gevent or eventlet has replaced. Each runs in a process of its own, as
that can't be undone."""

import json
import socket
import subprocess
import sys

import pytest

START = {
    "gevent": "from gevent import monkey; monkey.patch_all()",
    "eventlet": "import eventlet; eventlet.monkey_patch()",
}
LIBRARIES = [
    "gevent",
    pytest.param(
        "eventlet",
        marks=pytest.mark.skipif(
            sys.version_info < (3, 11), reason="its safe versions of dnspython need Python 3.11"
        ),
    ),
]

SERVICE = """
import json, logging, os, sys, time
logging.basicConfig(level=logging.INFO)
from hitari import Dial

dial = Dial("shop", namespace="a")
dial.attach_logging()
start = time.monotonic()
dial.follow(sys.argv[1])
longest = time.monotonic() - start
if len(sys.argv) > 2 and os.fork():
    sys.exit(os.waitstatus_to_exitcode(os.wait()[1]))
start = time.monotonic()
while time.monotonic() - start < 4:
    before = time.monotonic()
    time.sleep(0.01)
    longest = max(longest, time.monotonic() - before)
is_raised = logging.getLogger("shop").isEnabledFor(logging.DEBUG)
print(json.dumps({"longest": longest, "is_raised": is_raised}))
"""


def run(library, url, *more):
    program = [sys.executable, "-W", "ignore", "-c", f"{START[library]}\n{SERVICE}", url, *more]
    result = subprocess.run(program, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


@pytest.mark.parametrize("library", LIBRARIES)
def test_a_control_service_that_does_not_answer_holds_up_nothing(library):
    with socket.create_server(("127.0.0.1", 0)) as silent:
        found = run(library, f"http://127.0.0.1:{silent.getsockname()[1]}")
    assert found["longest"] < 0.5
    assert not found["is_raised"]


@pytest.mark.parametrize("library", LIBRARIES)
@pytest.mark.parametrize("fork", [[], ["fork"]], ids=["here", "forked"])
def test_overrides_are_followed(library, fork, control):
    control.ask(logs="debug")
    found = run(library, control.url, *fork)
    assert found["is_raised"]
    # One for each process. A forked one doesn't go on as the one that it came from.
    assert len({question["instance"] for question in control.questions}) == 1 + len(fork)
