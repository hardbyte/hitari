"""Compares a service that sends everything, with the filter behind it, with one that has a library.

    cargo build --release -p hitari-filter --bins --examples
    python3 filter/bench/run.py cost | detail | slow | override | idle

Add `--python <python with hitari>` for a service in Python.

It pins the service to two processors, the load to a third, and the collector and
filter to a fourth.
"""

import argparse
import contextlib
import http.server
import json
import os
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

root = Path(__file__).parents[2]
built = root / "target/release"
TICKS = os.sysconf("SC_CLK_TCK")
overrides: list[dict] = []
reports: list[dict] = []


class Control(http.server.BaseHTTPRequestHandler):
    """Answers as the control service does."""

    def do_POST(self) -> None:
        asked = json.loads(self.rfile.read(int(self.headers["content-length"])))
        reports[:] = asked["overrides"]
        reply = json.dumps({"askEvery": 1, "overrides": overrides}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    def log_message(self, *_: object) -> None:
        pass


def get(url: str, data: bytes | None = None) -> bytes:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    return opener.open(urllib.request.Request(url, data=data), timeout=10).read()


@contextlib.contextmanager
def running(cores: str, command: list, **environment: str):
    quiet = {**os.environ, "NO_PROXY": "*", **environment}
    process = subprocess.Popen(["taskset", "-c", cores, *map(str, command)], env=quiet)
    try:
        yield process.pid
    finally:
        process.terminate()
        process.wait()


def wait_for(url: str) -> None:
    for _ in range(100):
        with contextlib.suppress(OSError):
            get(url)
            return
        time.sleep(0.1)
    sys.exit(f"no answer from {url}")


def used(pid: int) -> float:
    """Processor time in seconds."""
    fields = Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()
    return (int(fields[11]) + int(fields[12])) / TICKS


def peak(pid: int) -> float:
    """The most memory it had, in MB."""
    status = Path(f"/proc/{pid}/status").read_text()
    return int(status.split("VmHWM:")[1].split()[0]) / 1000


def sent(pid: int) -> int:
    """Bytes that the service wrote, to sockets too. Its answers are in it, which are small."""
    return int(Path(f"/proc/{pid}/io").read_text().split("wchar: ")[1].split()[0])


def measure(mode, *, python=None, rate=500, seconds=8, detail=10, delay=0, load=True, **more):
    command = [python, root / "filter/bench/service.py"] if python else [built / "examples/service"]
    has_filter = mode in ("everything", "with-attributes", "two-queues")
    port = 4327 if has_filter else 4317
    settings = {
        "MODE": mode,
        "DETAIL": str(detail),
        "OTLP_ENDPOINT": f"http://127.0.0.1:{port}",
        **more,
    }
    sieve = {"LISTEN": "127.0.0.1:4327", "OTLP_ENDPOINT": "http://127.0.0.1:4317"}
    sieve["HITARI_URL"] = "http://127.0.0.1:8080"
    with (
        running("3", [built / "examples/sink"]),
        running("3", [built / "hitari-filter"], **sieve) as filter_,
        running("0,1", command, **settings) as service,
    ):
        wait_for("http://127.0.0.1:4318/")
        wait_for("http://127.0.0.1:3000/")
        # Warm up, and let the filter hear of the overrides.
        warm = [built / "examples/load", "http://127.0.0.1:3000/", str(min(rate, 200)), "2"]
        subprocess.run(["taskset", "-c", "2", *warm], stdout=subprocess.DEVNULL, check=True)
        time.sleep(6)
        get(f"http://127.0.0.1:4318/delay/{delay}", b"")
        before = json.loads(get("http://127.0.0.1:4318/"))
        start = used(service), used(filter_), sent(service)
        result = {"requests": 0}
        if load:
            command = [built / "examples/load", "http://127.0.0.1:3000/", str(rate), str(seconds)]
            out = subprocess.run(["taskset", "-c", "2", *command], capture_output=True, check=True)
            result = json.loads(out.stdout)
        else:
            time.sleep(seconds)
        get("http://127.0.0.1:4318/delay/0", b"")
        time.sleep(6)
        end = used(service), used(filter_), sent(service)
        after = json.loads(get("http://127.0.0.1:4318/"))
        memory = peak(service)
    requests = max(result["requests"], 1)
    logs = {k: n - before["logs"].get(k, 0) for k, n in after["logs"].items()}
    info = logs.get("9", 0)
    row = {
        "mode": mode,
        "language": "python" if python else "rust",
        "rate": rate,
        "detail": detail,
        "delay": delay,
        "overrides": len(overrides),
        **result,
        "service_us_per_request": round((end[0] - start[0]) / requests * 1e6, 1),
        "service_cpu_s": round(end[0] - start[0], 2),
        "filter_us_per_request": round((end[1] - start[1]) / requests * 1e6, 1),
        "sent_bytes_per_request": round((end[2] - start[2]) / requests),
        "memory_mb": round(memory, 1),
        "usual_logs_lost_%": round(100 * (1 - info / requests), 1) if load else None,
        "logs": logs,
        "spans": after["spans"] - before["spans"],
        "orphans": after["orphans"] - before["orphans"],
    }
    print(json.dumps(row), flush=True)
    return row


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("what", choices=["cost", "detail", "slow", "override", "idle"])
    parser.add_argument("--python")
    options = parser.parse_args()
    python = options.python
    control = http.server.ThreadingHTTPServer(("127.0.0.1", 8080), Control)
    threading.Thread(target=control.serve_forever, daemon=True).start()
    busy = 200 if python else 2000
    debug = [{"target": "", "level": "debug"}]
    everyone = {"name": "all", "uid": "1", "endsIn": 600, "logs": debug, "except": []}
    match options.what:
        case "cost":
            for rate in (10, busy):
                for mode in ("none", "library", "everything"):
                    measure(mode, python=python, rate=rate)
        case "detail":
            for detail in (0, 10, 50):
                for mode in ("library", "everything"):
                    measure(mode, python=python, rate=busy // 2, detail=detail)
        case "slow":
            for delay in (0, 200, 1000):
                for mode in ("library", "everything", *([] if python else ["two-queues"])):
                    measure(mode, python=python, rate=busy // 4, delay=delay)
                overrides[:] = [everyone]
                measure("library", python=python, rate=busy // 4, delay=delay)
                overrides.clear()
        case "override":
            customer = {"attribute": {"name": "customer.id", "is": "equal", "value": "42"}}
            overrides[:] = [{**everyone, "when": customer}]
            for mode in ("library", "everything", *([] if python else ["with-attributes"])):
                measure(mode, python=python, rate=50)
                print("reports", reports)
        case "idle":
            for level in ("info", "debug", "trace"):
                for more in ("", ",h2=off,hyper=off,tonic=off,tower=off,opentelemetry=off"):
                    measure("everything", load=False, ALL=level + more)


main()
