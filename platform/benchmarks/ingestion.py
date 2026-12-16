#!/usr/bin/env python3
"""Five-run release-agent baseline; acceptance throughput is not backend throughput."""

import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest

import environment

SAMPLES = 100
WARMUP_SECONDS = 1
MEASURED_SECONDS = 3
RUNS = 5


def free_port():
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        return reservation.getsockname()[1]


def payload():
    request = ExportMetricsServiceRequest()
    scope = request.resource_metrics.add().scope_metrics.add()
    scope.scope.name = "artemis.benchmark"
    metric = scope.metrics.add()
    metric.name = "baseline_gauge"
    metric.unit = "1"
    for index in range(SAMPLES):
        point = metric.gauge.data_points.add()
        point.time_unix_nano = 1_700_000_000_000_000_000
        point.as_int = index
        label = point.attributes.add()
        label.key = "series"
        label.value.string_value = str(index)
    return request.SerializeToString()


def metrics(port):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        connection.request("GET", "/metrics")
        response = connection.getresponse()
        assert response.status == 200
        return {line.split()[0]: int(line.split()[1]) for line in response.read().decode().splitlines() if line and not line.startswith("#")}
    finally:
        connection.close()


def stop_and_usage(process):
    process.send_signal(signal.SIGTERM)
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        pid, status, usage = os.wait4(process.pid, os.WNOHANG)
        if pid:
            process.returncode = os.waitstatus_to_exitcode(status)
            assert process.returncode == 0, process.returncode
            return usage
        time.sleep(0.01)
    process.kill()
    process.wait(timeout=5)
    raise AssertionError("benchmark agent failed to drain")


def run(binary, body):
    received = 0
    lock = threading.Lock()

    class Receiver(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass

        def do_POST(self):
            nonlocal received
            size = int(self.headers["Content-Length"])
            assert size <= 262_144
            request = ExportMetricsServiceRequest.FromString(self.rfile.read(size))
            count = sum(len(metric.gauge.data_points) for resource in request.resource_metrics for scope in resource.scope_metrics for metric in scope.metrics)
            assert all(point.as_int == int(point.attributes[0].value.string_value) for resource in request.resource_metrics for scope in resource.scope_metrics for metric in scope.metrics for point in metric.gauge.data_points)
            with lock:
                received += count
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()

    receiver = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
    thread = threading.Thread(target=receiver.serve_forever, daemon=True)
    thread.start()
    agent_port = free_port()
    try:
        with tempfile.TemporaryDirectory(prefix="artemis-benchmark-") as temporary:
            config = Path(temporary) / "agent.toml"
            config.write_text(f'[server]\nbind="127.0.0.1:{agent_port}"\n[logging]\nlevel="warn"\n[metrics]\nexporter_url="http://127.0.0.1:{receiver.server_port}/v1/metrics"\n[metrics.limits]\nflush_interval_ms=10\n')
            with tempfile.TemporaryFile() as logs:
                process = subprocess.Popen([binary, "--config", str(config)], stdout=logs, stderr=logs)
                try:
                    deadline = time.monotonic() + 10
                    while True:
                        assert process.poll() is None
                        try:
                            metrics(agent_port)
                            break
                        except OSError:
                            assert time.monotonic() < deadline
                            time.sleep(0.01)
                    connection = http.client.HTTPConnection("127.0.0.1", agent_port, timeout=5)
                    latencies = []
                    requests = [0, 0]
                    for phase, seconds in enumerate([WARMUP_SECONDS, MEASURED_SECONDS]):
                        started = time.perf_counter()
                        deadline = started + seconds
                        while time.perf_counter() < deadline:
                            before = time.perf_counter()
                            connection.request("POST", "/v1/metrics", body=body, headers={"Content-Type": "application/x-protobuf"})
                            response = connection.getresponse()
                            assert response.status == 200, (response.status, response.read())
                            response.read()
                            requests[phase] += 1
                            if phase == 1:
                                latencies.append((time.perf_counter() - before) * 1000)
                        elapsed = time.perf_counter() - started
                    connection.close()
                    total = sum(requests) * SAMPLES
                    deadline = time.monotonic() + 10
                    while True:
                        counters = metrics(agent_port)
                        if counters["artemis_exported_samples_total"] == total:
                            break
                        assert time.monotonic() < deadline, counters
                        time.sleep(0.01)
                    assert counters["artemis_accepted_samples_total"] == total
                    assert counters["artemis_dropped_samples_total"] == 0
                    assert counters["artemis_rejected_requests_total"] == 0
                    usage = stop_and_usage(process)
                    assert received == total, (received, total)
                    ordered = sorted(latencies)
                    return {
                        "measurement_seconds": elapsed,
                        "accepted_samples_per_second": requests[1] * SAMPLES / elapsed,
                        "warmup_requests": requests[0],
                        "measured_requests": requests[1],
                        "request_latency_ms": {f"p{percent}": ordered[math.ceil(percent / 100 * len(ordered)) - 1] for percent in [50, 95, 99]},
                        "request_latencies_ms_raw": latencies,
                        "agent_lifetime_cpu_seconds": usage.ru_utime + usage.ru_stime,
                        "agent_lifetime_peak_rss_bytes": usage.ru_maxrss * 1024,
                        "offered_samples_including_warmup": total,
                        "accepted_samples_including_warmup": counters["artemis_accepted_samples_total"],
                        "exported_samples_including_warmup": counters["artemis_exported_samples_total"],
                        "receiver_verified_samples": received,
                        "dropped_samples": counters["artemis_dropped_samples_total"],
                        "export_attempts": counters["artemis_export_attempts_total"],
                        "export_retries": counters["artemis_export_retries_total"],
                    }
                finally:
                    if process.returncode is None:
                        process.kill()
                        process.wait(timeout=5)
    finally:
        receiver.shutdown()
        receiver.server_close()
        thread.join(timeout=5)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    body = payload()
    import contextlib
    import io
    captured = io.StringIO()
    with contextlib.redirect_stdout(captured):
        environment.main()
    result = {
        "kind": "initial_agent_baseline_not_an_upstream_comparison",
        "environment": json.loads(captured.getvalue()),
        "workload": {"seed": "deterministic-sequential-series-0-to-99", "active_series": SAMPLES, "samples_per_request": SAMPLES, "request_bytes": len(body), "warmup_seconds_per_run": WARMUP_SECONDS, "measurement_seconds_per_run": MEASURED_SECONDS, "concurrency": 1, "runs": RUNS, "compression": "none", "note": "The same gauge values/timestamps repeat across requests. This measures agent forwarding, not TSDB duplicate handling."},
        "limitations": ["Single sequential Python producer/receiver share the container with the agent; generator bottlenecks are not isolated.", "Latency/throughput measure in-memory HTTP acceptance; all output is separately counted and validated.", "CPU and peak RSS cover each agent's entire lifetime including warmup and drain, not just the timed interval.", "No Alloy baseline or performance superiority claim; this is an initial short-duration baseline, not a sustained-load or p99.9 study."],
        "runs": [run(binary, body) for _ in range(RUNS)],
    }
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
