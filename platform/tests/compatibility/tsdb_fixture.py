#!/usr/bin/env python3
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import time


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/healthz":
            body = b"ok\n"
        elif self.path == "/metrics":
            body = (b"# HELP reference_gauge Constant gauge for cross-server conformance.\n"
                    b"# TYPE reference_gauge gauge\n"
                    b'reference_gauge{region="ap"} 7\nreference_gauge{region="eu"} 11\n'
                    b"# TYPE reference_counter_total counter\n")
            body += f"reference_counter_total {int(time.monotonic()) * 4}\n".encode()
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/plain; version=0.0.4")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


ThreadingHTTPServer(("0.0.0.0", 9100), Fixture).serve_forever()
