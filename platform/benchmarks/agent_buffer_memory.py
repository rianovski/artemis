#!/usr/bin/env python3
"""Measure agent RSS per retained metric point while export is deliberately stalled."""

import argparse
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import statistics
import struct
import subprocess
import sys
import threading
import time

from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests/integration"))
from agent_metrics_spool import admit, eventually, metric
from metrics_smoke import field, port, request

BASE = 1_790_000_000_000_000_000
POINTS = 512
WARMUP = 4


def payload(offset):
    points = b"".join(field(1, b"\x19" + struct.pack("<Q", BASE + index)
                            + b"\x21" + struct.pack("<d", index))
                      for index in range(offset, offset + POINTS))
    return field(1, field(2, field(2, field(1, b"buffer_memory") + field(5, points))))


class Sink(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.release = threading.Event()
        self.release.set()
        self.entered = threading.Event()
        self.seen = set()
        self.errors = []
        self.lock = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.entered.set()
        if not self.server.release.wait(25):
            self.server.errors.append("stalled measurement exceeded deadline")
        try:
            decoded = ExportMetricsServiceRequest.FromString(body)
            assert self.path == "/v1/metrics"
            with self.server.lock:
                for resource in decoded.resource_metrics:
                    for scope in resource.scope_metrics:
                        for series in scope.metrics:
                            assert series.name == "buffer_memory" and series.WhichOneof("data") == "gauge"
                            for point in series.gauge.data_points:
                                index = point.time_unix_nano - BASE
                                assert not point.attributes and point.WhichOneof("value") == "as_double"
                                assert point.as_double == index and index not in self.server.seen
                                self.server.seen.add(index)
        except Exception as error:
            self.server.errors.append(repr(error))
        self.send_response(200)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", "0")
        self.end_headers()


def memory(pid):
    status = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        key, value = line.split(":", 1)
        if key in ("VmRSS", "VmHWM", "RssAnon", "RssFile"):
            status[key + "_bytes"] = int(value.split()[0]) * 1024
    rollup = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()[1:]:
        key, value = line.split(":", 1)
        if key in ("Rss", "Pss", "Private_Dirty"):
            rollup[key + "_bytes"] = int(value.split()[0]) * 1024
    return {"status": status, "smaps_rollup": rollup}


def measure(binary, root, depth):
    with Sink() as sink:
        server = threading.Thread(target=sink.serve_forever, daemon=True)
        server.start()
        number = port()
        config = root / "agent.toml"
        config.write_text(f'''[server]
bind = "127.0.0.1:{number}"
shutdown_timeout_secs = 5
[metrics]
exporter_url = "http://127.0.0.1:{sink.server_port}/v1/metrics"
[metrics.limits]
queue_items = {depth}
queue_bytes = 67108864
max_request_bytes = 65536
batch_bytes = 65536
batch_samples = {POINTS}
flush_interval_ms = 10
export_timeout_ms = 30000
export_attempts = 1
''')
        with (root / "agent.log").open("wb") as log:
            process = subprocess.Popen([binary, "--config", config], stdout=log, stderr=log)
            try:
                def ready():
                    assert process.poll() is None, (root / "agent.log").read_text()
                    try:
                        return request(number, "/readyz")[0] == 200
                    except OSError:
                        return False
                eventually(ready, "startup")
                for index in range(WARMUP):
                    assert admit(number, payload(index * POINTS)) == 200
                eventually(lambda: metric(number, "buffered_samples") == 0
                           and metric(number, "exported_samples_total") == WARMUP * POINTS, "warmup drain")
                assert not sink.errors, sink.errors
                baseline = [memory(process.pid) for _ in range(5)]
                sink.release.clear()
                sink.entered.clear()
                started = time.monotonic()
                assert admit(number, payload(WARMUP * POINTS)) == 200
                assert sink.entered.wait(1), "export did not start"
                for index in range(WARMUP + 1, WARMUP + depth + 1):
                    assert admit(number, payload(index * POINTS)) == 200
                retained = (depth + 1) * POINTS
                assert metric(number, "buffered_samples") == retained
                overload = admit(number, payload((WARMUP + depth + 1) * POINTS))
                assert overload == 503, overload
                samples = []
                for _ in range(5):
                    samples.append(memory(process.pid))
                    time.sleep(0.02)
                accounted_bytes = metric(number, "buffered_bytes")
                assert metric(number, "buffered_samples") == retained
                stalled_seconds = time.monotonic() - started
                assert stalled_seconds < 20, "measurement must finish before export timeout"
                sink.release.set()
                expected = (WARMUP + depth + 1) * POINTS
                eventually(lambda: metric(number, "exported_samples_total") == expected
                           and metric(number, "buffered_samples") == 0, "drain", timeout=20)
                assert not sink.errors, sink.errors
                assert sink.seen == set(range(expected)), "missing or unexpected delivered point"
                after = memory(process.pid)
                process.terminate()
                assert process.wait(timeout=7) == 0
                before_rss = statistics.median(x["smaps_rollup"]["Rss_bytes"] for x in baseline)
                retained_rss = statistics.median(x["smaps_rollup"]["Rss_bytes"] for x in samples)
                return {"queue_items": depth, "points_per_request": POINTS,
                        "retained_points_including_inflight": retained,
                        "baseline": baseline, "stalled": samples, "after_drain": after,
                        "baseline_rss_bytes": before_rss, "stalled_rss_bytes": retained_rss,
                        "rss_delta_bytes_per_retained_point": (retained_rss - before_rss) / retained,
                        "accounted_buffer_bytes": accounted_bytes,
                        "accounted_bytes_per_retained_point": accounted_bytes / retained,
                        "stalled_seconds": stalled_seconds,
                        "overload_status": 503, "verified_delivered_points": expected,
                        "delivered_index_sha256": hashlib.sha256(
                            b"".join(struct.pack("<Q", x) for x in sorted(sink.seen))).hexdigest()}
            finally:
                sink.release.set()
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=7)
                sink.shutdown()
                server.join(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("agent", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if not 1 <= args.runs <= 20:
        parser.error("runs must be 1..20")
    assert platform.system() == "Linux", "requires procfs memory observations"
    args.output.mkdir(parents=True, exist_ok=False)
    binary = args.agent.resolve()
    cases = []
    for run in range(args.runs):
        for depth in ((16, 64, 256) if run % 2 == 0 else (256, 64, 16)):
            directory = args.output / f"process-{depth}-{run}"
            directory.mkdir()
            result = measure(binary, directory, depth)
            result["run"] = run
            cases.append(result)
            (args.output / f"case-{depth}-{run}.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps({"run": run, "depth": depth,
                              "bytes_per_point": result["rss_delta_bytes_per_retained_point"]}), flush=True)
    summary = {str(depth): {"rss_delta_bytes_per_retained_point": {
        "min": min(values), "median": statistics.median(values), "max": max(values)}}
        for depth in (16, 64, 256)
        for values in [[x["rss_delta_bytes_per_retained_point"] for x in cases if x["queue_items"] == depth]]}
    (args.output / "summary.json").write_text(json.dumps({
        "architecture": platform.machine(), "kernel": platform.release(),
        "python": platform.python_version(), "page_size": os.sysconf("SC_PAGE_SIZE"),
        "agent_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "runs": args.runs, "summary": summary,
        "verified_delivered_points": sum(x["verified_delivered_points"] for x in cases),
        "scope": "smaps_rollup RSS delta after warmup, one metric series, volatile queue plus inflight; includes allocator/HTTP costs, excludes driver process; not isolated heap allocation or an upstream comparison"
    }, indent=2) + "\n")


if __name__ == "__main__":
    main()
