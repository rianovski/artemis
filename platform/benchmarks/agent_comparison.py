#!/usr/bin/env python3
"""Compare verified binary OTLP/HTTP gauge forwarding by Artemis and Alloy."""

import argparse
from collections import Counter
from contextlib import redirect_stdout
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import math
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import (
    ExportMetricsServiceRequest,
    ExportMetricsServiceResponse,
)

import environment
from ingestion import SAMPLES, free_port, payload, stop_and_usage


ALLOY_CONFIG = """logging {
  level = "warn"
}

otelcol.receiver.otlp "benchmark" {
  http {
    endpoint = "127.0.0.1:INGEST"
  }
  output {
    metrics = [otelcol.exporter.otlphttp.benchmark.input]
  }
}

otelcol.exporter.otlphttp "benchmark" {
  client {
    endpoint    = "http://127.0.0.1:SINK"
    compression = "none"
    timeout     = "2s"
  }
  sending_queue {
    enabled       = true
    num_consumers = 1
    queue_size    = 64
    sizer         = "requests"
    batch {
      flush_timeout = "10ms"
      min_size      = 1000
      max_size      = 1000
    }
  }
}
"""


def launch(engine, binary, directory, ingest, sink):
    config = directory / engine
    if engine == "artemis":
        config.write_text(f'''[server]
bind = "127.0.0.1:{ingest}"
[logging]
level = "warn"
[metrics]
exporter_url = "http://127.0.0.1:{sink}/v1/metrics"
[metrics.limits]
queue_items = 64
batch_samples = 1000
flush_interval_ms = 10
''')
        return [binary, "--config", config], ingest, "/readyz"
    config.write_text(ALLOY_CONFIG.replace("INGEST", str(ingest)).replace("SINK", str(sink)))
    admin = free_port()
    while admin == ingest:
        admin = free_port()
    return [binary, "run", "--disable-reporting", f"--server.http.listen-addr=127.0.0.1:{admin}",
            f"--storage.path={directory / 'alloy-data'}", config], admin, "/-/ready"


def await_ready(process, number, path):
    deadline = time.monotonic() + 15
    while process.poll() is None and time.monotonic() < deadline:
        conn = http.client.HTTPConnection("127.0.0.1", number, timeout=1)
        try:
            conn.request("GET", path)
            response = conn.getresponse()
            response.read()
            if response.status == 200:
                return
        except OSError:
            pass
        finally:
            conn.close()
        time.sleep(0.02)
    raise RuntimeError("agent failed readiness")


def observed(data):
    counts = Counter()
    request = ExportMetricsServiceRequest.FromString(data)
    for resource in request.resource_metrics:
        for scope in resource.scope_metrics:
            assert scope.scope.name == "artemis.benchmark"
            for metric in scope.metrics:
                assert (metric.name, metric.unit, metric.WhichOneof("data")) == ("baseline_gauge", "1", "gauge")
                for point in metric.gauge.data_points:
                    assert len(point.attributes) == 1
                    label = point.attributes[0]
                    index = int(label.value.string_value)
                    assert label.key == "series" and 0 <= index < SAMPLES
                    assert point.WhichOneof("value") == "as_int" and point.as_int == index
                    assert point.time_unix_nano == 1_700_000_000_000_000_000
                    counts[index] += 1
    assert counts
    return counts


def run(engine, binary, body, warmup, requests, log_path):
    received = Counter()
    failures = []
    condition = threading.Condition()
    batches = []

    class Receiver(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass

        def do_POST(self):
            try:
                assert self.path == "/v1/metrics"
                size = int(self.headers["Content-Length"])
                assert 0 < size <= 262_144
                counts = observed(self.rfile.read(size))
                self.send_response(200)
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", "0")
                self.end_headers()
                with condition:
                    received.update(counts)
                    batches.append(sum(counts.values()))
                    condition.notify_all()
            except Exception as error:
                with condition:
                    failures.append(repr(error))
                    condition.notify_all()
                self.close_connection = True

    def drain(expected):
        with condition:
            complete = condition.wait_for(lambda: failures or sum(received.values()) >= expected * SAMPLES, timeout=20)
            assert complete and not failures, (received.total(), expected * SAMPLES, failures)
            assert received == Counter({index: expected for index in range(SAMPLES)})

    def send(conn, count):
        latencies = []
        attempts = Counter()
        started = time.perf_counter()
        for _ in range(count):
            before = time.perf_counter()
            for _ in range(100):
                conn.request("POST", "/v1/metrics", body, {"Content-Type": "application/x-protobuf"})
                response = conn.getresponse()
                result = response.read()
                attempts[response.status] += 1
                if response.status == 200:
                    parsed = ExportMetricsServiceResponse.FromString(result)
                    assert parsed.partial_success.rejected_data_points == 0
                    break
                assert response.status in (429, 503), (engine, response.status, result[:200])
                time.sleep(0.002)
            else:
                raise AssertionError("admission retry limit reached")
            latencies.append((time.perf_counter() - before) * 1000)
        return time.perf_counter() - started, latencies, attempts

    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as sink:
        thread = threading.Thread(target=sink.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="agent-comparison-") as temporary, log_path.open("wb") as log:
                ingest = free_port()
                command, admin, path = launch(engine, binary, Path(temporary), ingest, sink.server_port)
                process = subprocess.Popen(command, stdout=log, stderr=log, env=os.environ | {"GOMAXPROCS": "2"})
                try:
                    await_ready(process, admin, path)
                    conn = http.client.HTTPConnection("127.0.0.1", ingest, timeout=4)
                    try:
                        _, _, warm_attempts = send(conn, warmup)
                        drain(warmup)
                        elapsed, raw, attempts = send(conn, requests)
                    finally:
                        conn.close()
                    before_drain = time.perf_counter()
                    drain(warmup + requests)
                    drain_seconds = time.perf_counter() - before_drain
                    usage = stop_and_usage(process)
                    drain(warmup + requests)
                finally:
                    if process.returncode is None:
                        process.kill()
                        process.wait(timeout=5)
        finally:
            sink.shutdown()
            thread.join(timeout=5)

    ordered = sorted(raw)
    return {
        "engine": engine, "warmup_requests": warmup, "measured_requests": requests,
        "measured_ack_seconds": elapsed, "drain_after_ack_seconds": drain_seconds,
        "verified_points_per_second": requests * SAMPLES / (elapsed + drain_seconds),
        "ack_latency_ms": {f"p{p}": ordered[math.ceil(p / 100 * requests) - 1] for p in (50, 95, 99)},
        "ack_latencies_ms_raw": raw,
        "warmup_statuses": warm_attempts, "measured_statuses": attempts,
        "process_lifetime_cpu_seconds": usage.ru_utime + usage.ru_stime,
        "process_lifetime_peak_rss_bytes": usage.ru_maxrss * 1024,
        "received_points_including_warmup": received.total(),
        "export_batch_sizes": batches,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artemis", type=Path, required=True)
    parser.add_argument("--alloy", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--sizes", nargs="+", type=int, default=[1000, 5000, 10000])
    args = parser.parse_args()
    if args.runs < 1 or min(args.sizes) < 1 or len(set(args.sizes)) != len(args.sizes):
        parser.error("use positive runs and distinct positive workload sizes")
    args.output.mkdir(parents=True)
    binaries = {name: getattr(args, name).resolve() for name in ("artemis", "alloy")}
    body = payload()
    metadata = io.StringIO()
    with redirect_stdout(metadata):
        environment.main()
    versions = {}
    for engine, binary in binaries.items():
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        versions[engine] = {"sha256": digest,
                            "version": subprocess.check_output([binary, "--version"], text=True).strip()}
    details = {
        "environment": json.loads(metadata.getvalue()),
        "binaries": versions,
        "payload_sha256": hashlib.sha256(body).hexdigest(), "samples_per_request": SAMPLES,
        "warmup_requests": 100, "runs_per_size": args.runs, "measured_requests": args.sizes,
    }
    (args.output / "environment.json").write_text(json.dumps(details, indent=2) + "\n")
    summary = []
    for size in args.sizes:
        results = {engine: [] for engine in binaries}
        for repeat in range(1, args.runs + 1):
            order = tuple(binaries) if repeat % 2 else tuple(reversed(binaries))
            for engine in order:
                case = args.output / f"{size}-{repeat}-{engine}"
                row = run(engine, binaries[engine], body, 100, size, case.with_suffix(".log"))
                case.with_suffix(".json").write_text(json.dumps(row) + "\n")
                results[engine].append(row)
                print(f"{case.name} verified {row['received_points_including_warmup']} points", flush=True)
        for engine, rows in results.items():
            summary.append({
                "engine": engine, "measured_requests": size, "runs": len(rows),
                "received_points_including_warmup": sum(row["received_points_including_warmup"] for row in rows),
                "median_verified_points_per_second": median(row["verified_points_per_second"] for row in rows),
                "median_p95_ack_latency_ms": median(row["ack_latency_ms"]["p95"] for row in rows),
                "median_process_lifetime_cpu_seconds": median(row["process_lifetime_cpu_seconds"] for row in rows),
                "median_process_lifetime_peak_rss_bytes": median(row["process_lifetime_peak_rss_bytes"] for row in rows),
            })
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
