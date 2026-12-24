"""What a collector sends to. It answers late, and says at the end which spans it got."""

import signal
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port, delay = int(sys.argv[1]), float(sys.argv[2])
got = {b"usual-span": 0, b"added-span": 0}


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["content-length"]))
        time.sleep(delay)
        for name in got:
            got[name] += body.count(name)
        self.send_response(200)
        self.send_header("content-type", "application/x-protobuf")
        self.send_header("content-length", "0")
        self.end_headers()

    def log_message(self, *_):
        pass


def end(*_):
    print(f"  {port} got", ", ".join(f"{n} {name.decode()}s" for name, n in got.items()), flush=True)
    sys.exit()


signal.signal(signal.SIGTERM, end)
ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
