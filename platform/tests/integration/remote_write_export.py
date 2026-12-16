#!/usr/bin/env python3
"""Verify a scraped counter reaches Prometheus through remote write."""

import hashlib
import http.client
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


def request(number, path, method="GET", body=None, headers=None):
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=2)
    try:
        connection.request(method, path, body, headers or {})
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def wait(process, probe):
    deadline = time.monotonic() + 15
    while process.poll() is None and time.monotonic() < deadline:
        try:
            if probe():
                return
        except OSError:
            pass
        time.sleep(0.05)
    raise AssertionError("process failed the readiness or sample probe")


def run(agent, prometheus, root, durable=False, processed=False, relabeled=False):
    stamp = time.time_ns() // 1_000_000
    body = '# TYPE export_jobs_total counter\n'
    if processed:
        body += f'export_jobs_total{{rack="a",zone="west"}} 7 {stamp}\n'
        body += f'export_jobs_total{{rack="b",zone="west"}} 5 {stamp}\n'
    elif relabeled:
        body += f'export_jobs_total{{rack="a",text="İΣßᾀﬃ",empty=""}} 7 {stamp}\n'
    else:
        body += f'export_jobs_total{{rack="a",empty=""}} 7 {stamp}\n'
    body = body.encode()
    output_name = "export_jobs_group_total" if processed else "export_jobs_total"
    output_value = 24 if processed else 7
    relabel_key = "zone" if processed else "rack"
    relabel_value = "west" if processed else "a"
    refused = None
    retried = threading.Event()
    scrape = threading.Event()
    forward = threading.Event()
    scrape.set()
    if not durable:
        forward.set()

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            assert self.path == "/metrics"
            if not scrape.is_set():
                self.send_response(503)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; version=0.0.4")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            nonlocal refused
            assert self.path == "/api/v1/write"
            length = int(self.headers["Content-Length"])
            assert 0 < length <= 262_144
            compressed = self.rfile.read(length)
            headers = {
                name: self.headers[name]
                for name in ("Content-Type", "Content-Encoding", "X-Prometheus-Remote-Write-Version", "User-Agent")
            }
            assert headers["Content-Type"] == "application/x-protobuf"
            assert headers["Content-Encoding"] == "snappy"
            assert headers["X-Prometheus-Remote-Write-Version"] == "0.1.0"
            assert headers["User-Agent"].startswith("artemis-agent/")
            first = refused is None
            if first:
                refused = compressed
            if not forward.is_set() or (not durable and first):
                status = 503
            else:
                if not retried.is_set():
                    assert refused == compressed, "retry changed the batch"
                    retried.set()
                status, _ = request(prometheus_port, self.path, "POST", compressed, headers)
            self.send_response(status)
            self.send_header("Content-Length", "0")
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as fixture:
        thread = threading.Thread(target=fixture.serve_forever, daemon=True)
        thread.start()
        prometheus_port, agent_port = port(), port()
        while agent_port == prometheus_port:
            agent_port = port()
        relabel_rules = [
            {"action": "replace", "source_labels": [relabel_key],
             "target_label": f"scrape_{relabel_key}", "replacement": f"{relabel_key}-$1"},
            {"action": "keepequal", "source_labels": [relabel_key], "target_label": relabel_key},
            {"action": "dropequal", "source_labels": [relabel_key], "target_label": "absent"},
            {"action": "hashmod", "source_labels": [relabel_key], "target_label": "shard", "modulus": 17},
            {"action": "labelmap", "regex": "scrape_(.*)", "replacement": "copy_$1"},
            {"action": "lowercase", "source_labels": ["text"], "target_label": "lower"},
            {"action": "uppercase", "source_labels": ["text"], "target_label": "upper"},
            {"action": "replace", "source_labels": [relabel_key], "target_label": "dynamic_${1}",
             "replacement": "captured-$1"},
            {"action": "replace", "source_labels": ["text"], "target_label": "$1",
             "replacement": "invalid-label-name-is-skipped"},
        ]
        reference = {"scrape_configs": [{
            "job_name": "prometheus-reference", "scrape_interval": "250ms",
            "metric_name_validation_scheme": "legacy",
            "static_configs": [{"targets": [f"127.0.0.1:{fixture.server_port}"]}],
            "metric_relabel_configs": relabel_rules,
        }]} if relabeled else {"scrape_configs": []}
        (root / "prometheus.yml").write_text(json.dumps(reference))
        extra_rules = ""
        if relabeled:
            for rule in relabel_rules[1:]:
                extra_rules += "\n[[metrics.scrape.metric_relabel_configs]]\n"
                extra_rules += "".join(f"{key} = {json.dumps(value)}\n" for key, value in rule.items())
        spool = f'spool_dir = {json.dumps(str(root / "spool"))}\n' if durable else ""
        budget = "queue_items = 1\n" if durable else ""
        processing = f'''
[[metrics.process]]
name = "export_jobs_total"
rename_to = "{output_name}"
scale = 2.0
aggregate = "sum"
group_by = ["job", "instance", "zone", "scrape_zone"]
''' if processed else ""
        (root / "agent.toml").write_text(f'''[server]
bind = "127.0.0.1:{agent_port}"

[metrics]
exporter_url = "http://127.0.0.1:{fixture.server_port}/api/v1/write"
exporter_protocol = "prometheus_remote_write"
{spool}
[metrics.limits]
flush_interval_ms = 100
{budget}
[[metrics.scrape]]
url = "http://127.0.0.1:{fixture.server_port}/metrics"
job = "remote-write-validation"
interval_ms = 250

[[metrics.scrape.metric_relabel_configs]]
source_labels = ["{relabel_key}"]
target_label = "scrape_{relabel_key}"
replacement = "{relabel_key}-$1"
{extra_rules}
{processing}
''')
        commands = [
            [prometheus, f"--config.file={root / 'prometheus.yml'}",
             f"--storage.tsdb.path={root / 'prometheus-data'}",
             f"--web.listen-address=127.0.0.1:{prometheus_port}", "--web.enable-remote-write-receiver"],
            [agent, "--config", root / "agent.toml"],
        ]
        running = []
        try:
            for name, command in zip(("prometheus", "agent"), commands, strict=True):
                log = root / f"{name}.log"
                with log.open("wb") as output:
                    process = subprocess.Popen(command, stdout=output, stderr=output)
                running.append((process, log))
                admin, path = (prometheus_port, "/-/ready") if name == "prometheus" else (agent_port, "/healthz" if durable else "/readyz")
                wait(process, lambda: request(admin, path)[0] == 200)

            if relabeled:
                reference_query = "/api/v1/query?" + urlencode({
                    "query": output_name + '{job="prometheus-reference"}',
                })
                wait(running[0][0], lambda: bool(json.loads(
                    request(prometheus_port, reference_query)[1]
                )["data"]["result"]))
            if durable:
                process, _ = running[-1]
                wait(process, lambda: refused is not None)
                process.kill()
                assert process.wait(timeout=5) == -signal.SIGKILL
                scrape.clear()
                forward.set()
                log = root / "agent-recovered.log"
                with log.open("wb") as output:
                    process = subprocess.Popen(commands[-1], stdout=output, stderr=output)
                running.append((process, log))

            query = "/api/v1/query?" + urlencode({"query": output_name + '{job="remote-write-validation"}', "time": f"{stamp / 1000:.3f}"})

            def verify():
                status, response = request(prometheus_port, query)
                assert status == 200, response
                rows = json.loads(response)["data"]["result"]
                if not rows:
                    return False
                assert len(rows) == 1
                extra_labels = {
                    "shard": str(int.from_bytes(hashlib.md5(relabel_value.encode()).digest()[8:], "big") % 17),
                    f"copy_{relabel_key}": f"{relabel_key}-{relabel_value}",
                    "text": "İΣßᾀﬃ", "lower": "iσßᾀﬃ", "upper": "İΣßᾈﬃ",
                    f"dynamic_{relabel_value}": f"captured-{relabel_value}",
                } if relabeled else {}
                assert rows[0]["metric"] == {
                    **extra_labels,
                    "__name__": output_name, "instance": f"127.0.0.1:{fixture.server_port}",
                    "job": "remote-write-validation", relabel_key: relabel_value,
                    f"scrape_{relabel_key}": f"{relabel_key}-{relabel_value}",
                }, rows
                assert rows[0]["value"] == [stamp / 1000, str(output_value)], rows
                if relabeled:
                    reference_query = "/api/v1/query?" + urlencode({
                        "query": output_name + '{job="prometheus-reference"}',
                        "time": f"{stamp / 1000:.3f}",
                    })
                    code, body = request(prometheus_port, reference_query)
                    assert code == 200
                    reference_rows = json.loads(body)["data"]["result"]
                    if not reference_rows:
                        return False
                    assert len(reference_rows) == 1
                    reference_rows[0]["metric"]["job"] = "remote-write-validation"
                    assert reference_rows == rows, (reference_rows, rows)
                return True

            wait(running[-1][0], verify)
            assert retried.is_set()
            if durable:
                assert b"artemis_recovered_samples_total 1\n" in request(agent_port, "/metrics")[1]
            assert request(agent_port, "/v1/metrics", "POST", b"")[0] == 404
            running[-1][0].terminate()
            assert running[-1][0].wait(timeout=15) == 0
            print(json.dumps({"prometheus_remote_write": True, "explicit_timestamp_ms": stamp,
                              "value": output_value, "relabel_verified": True, "otlp_ingress_disabled": True,
                              "identical_payload_retried_after_503": True,
                              "persisted_across_sigkill": durable,
                              "transformation_and_aggregation": processed,
                              "prometheus_relabel_reference": relabeled,
                              "agent_clean_stop": True}))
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
    with tempfile.TemporaryDirectory(prefix="artemis-remote-write-") as directory:
        run(*(str(Path(arg).resolve()) for arg in sys.argv[1:3]), Path(directory),
            durable="--spool" in sys.argv[3:], processed="--process" in sys.argv[3:], relabeled="--relabel" in sys.argv[3:])
