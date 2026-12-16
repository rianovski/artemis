#!/usr/bin/env python3
"""Compare classic distribution scrapes with Prometheus, including durable replay."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode

from metrics_smoke import port
from remote_write_export import request, wait


def run(agent, prometheus, root, durable):
    stamp = time.time_ns() // 1_000_000
    lines = ["# TYPE fixture_temperature histogram"]
    for operation, counts, total in [("read", [1, 1, 2, 2], -1.5), ("write", [0, 1, 2, 3], 2.5)]:
        for boundary, count in zip(["-1.0", "0.0", "1.0", "+Inf"], counts, strict=True):
            lines.append(f'fixture_temperature_bucket{{operation="{operation}",le="{boundary}"}} {count} {stamp}')
        lines.extend([
            f'fixture_temperature_count{{operation="{operation}"}} {counts[-1]} {stamp}',
            f'fixture_temperature_sum{{operation="{operation}"}} {total} {stamp}',
        ])
    lines.extend([
        "# TYPE fixture_duration summary",
        f'fixture_duration{{quantile="0.5"}} -1 {stamp}',
        f'fixture_duration{{quantile="0.9"}} 2 {stamp}',
        f'fixture_duration_count 5 {stamp}',
        f'fixture_duration_sum -2 {stamp}',
    ])
    payload = ("\n".join(lines) + "\n").encode()
    scrape, forward, retried = threading.Event(), threading.Event(), threading.Event()
    scrape.set()
    if not durable:
        forward.set()
    refused = None
    prometheus_port, agent_port = port(), port()
    while prometheus_port == agent_port:
        agent_port = port()

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            assert self.path == "/metrics"
            body = payload if scrape.is_set() else b""
            self.send_response(200 if scrape.is_set() else 503)
            self.send_header("Content-Type", "text/plain; version=0.0.4")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            nonlocal refused
            assert self.path == "/api/v1/write"
            length = int(self.headers["Content-Length"])
            assert 0 < length <= 262_144
            body = self.rfile.read(length)
            first = refused is None
            if first:
                refused = body
            if not forward.is_set() or (first and not durable):
                status = 503
            else:
                if not retried.is_set():
                    assert body == refused, "replay changed distribution samples"
                    retried.set()
                status, _ = request(prometheus_port, self.path, "POST", body, {
                    name: self.headers[name] for name in
                    ("Content-Type", "Content-Encoding", "X-Prometheus-Remote-Write-Version")
                })
            self.send_response(status)
            self.send_header("Content-Length", "0")
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as fixture:
        thread = threading.Thread(target=fixture.serve_forever, daemon=True)
        thread.start()
        target = f"127.0.0.1:{fixture.server_port}"
        (root / "prometheus.yml").write_text(json.dumps({"scrape_configs": [{
            "job_name": "reference", "scrape_interval": "250ms",
            "static_configs": [{"targets": [target]}],
        }]}))
        spool = f'spool_dir = {json.dumps(str(root / "spool"))}' if durable else ""
        (root / "agent.toml").write_text(f'''[server]
bind = "127.0.0.1:{agent_port}"
[metrics]
exporter_url = "http://{target}/api/v1/write"
exporter_protocol = "prometheus_remote_write"
{spool}
[metrics.limits]
flush_interval_ms = 100
queue_items = 1
[[metrics.scrape]]
url = "http://{target}/metrics"
job = "artemis"
interval_ms = 250
''')
        commands = [
            [prometheus, f"--config.file={root / 'prometheus.yml'}",
             f"--storage.tsdb.path={root / 'data'}", f"--web.listen-address=127.0.0.1:{prometheus_port}",
             "--web.enable-remote-write-receiver"],
            [agent, "--config", str(root / "agent.toml")],
        ]
        running = []

        def start(name, command):
            log = root / f"{name}.log"
            with log.open("wb") as output:
                process = subprocess.Popen(command, stdout=output, stderr=output)
            running.append((process, log))
            return process

        def query(expression):
            status, body = request(prometheus_port, "/api/v1/query?" + urlencode({
                "query": expression, "time": f"{stamp / 1000:.3f}",
            }))
            assert status == 200, body
            result = json.loads(body)["data"]["result"]
            for row in result:
                row["metric"].pop("job", None)
            return sorted(result, key=lambda row: json.dumps(row["metric"], sort_keys=True))

        try:
            upstream = start("prometheus", commands[0])
            wait(upstream, lambda: request(prometheus_port, "/-/ready")[0] == 200)
            process = start("agent", commands[1])
            wait(process, lambda: request(agent_port, "/healthz")[0] == 200)
            expression = '{__name__=~"fixture_.*",job="%s"}'
            wait(upstream, lambda: len(query(expression % "reference")) == 16)
            expected = query(expression % "reference")
            if durable:
                wait(process, lambda: refused is not None)
                process.kill()
                assert process.wait(timeout=5) == -signal.SIGKILL
                scrape.clear()
                forward.set()
                process = start("agent-recovered", commands[1])
            wait(process, lambda: len(query(expression % "artemis")) == 16)
            actual = query(expression % "artemis")
            assert actual == expected, (actual, expected)
            expressions = [
                'histogram_quantile(0.5, sum by (le) (fixture_temperature_bucket{job="%s"}))',
                'sum(fixture_temperature_sum{job="%s"}) / sum(fixture_temperature_count{job="%s"})',
                'fixture_duration{quantile="0.9",job="%s"}',
            ]
            for expression in expressions:
                reference = query(expression.replace("%s", "reference"))
                assert reference, expression
                assert query(expression.replace("%s", "artemis")) == reference, expression
            assert retried.is_set()
            if durable:
                assert b"artemis_recovered_samples_total 16\n" in request(agent_port, "/metrics")[1]
            process.terminate()
            assert process.wait(timeout=15) == 0
            print(json.dumps({"classic_distribution_series": 16, "direct_prometheus_match": True,
                              "derived_queries": len(expressions), "negative_sums_preserved": True,
                              "identical_retry": True, "sigkill_replay_without_rescrape": durable}))
        except Exception:
            for _, log in running:
                print(log.read_text(), file=sys.stderr)
            raise
        finally:
            for process, _ in reversed(running):
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)
            fixture.shutdown()
            thread.join(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-distributions-") as directory:
        run(*(str(Path(arg).resolve()) for arg in sys.argv[1:3]), Path(directory), "--spool" in sys.argv[3:])
