# Logging reverse proxy: records each Prometheus API call (path + form) as JSON lines.
import http.server, json, sys, urllib.request
UP, LOG = sys.argv[1], sys.argv[2]
class H(http.server.BaseHTTPRequestHandler):
    def _go(self, body):
        with open(LOG, "a") as f:
            f.write(json.dumps({"path": self.path, "body": body.decode()}) + "\n")
        req = urllib.request.Request(UP + self.path, data=body if self.command == "POST" else None, method=self.command)
        ct = self.headers.get("Content-Type")
        if ct: req.add_header("Content-Type", ct)
        try:
            r = urllib.request.urlopen(req, timeout=60); code, data = r.status, r.read()
        except urllib.error.HTTPError as e:
            code, data = e.code, e.read()
        self.send_response(code); self.send_header("Content-Type", "application/json"); self.send_header("Content-Length", str(len(data))); self.end_headers(); self.wfile.write(data)
    def do_GET(self): self._go(b"")
    def do_POST(self): self._go(self.rfile.read(int(self.headers.get("Content-Length", 0))))
    def log_message(self, *a): pass
class Srv(http.server.ThreadingHTTPServer):
    request_queue_size = 256
Srv(("127.0.0.1", int(sys.argv[3])), H).serve_forever()
