#!/usr/bin/env python3
"""Measure verified OTLP trace forwarding on Linux with synced exporter queues."""

import argparse
from collections import Counter
from contextlib import closing
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time

from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import (
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
)

from agent_comparison import await_ready
from ingestion import free_port, stop_and_usage

SPANS = 16
WARMUP = 50
START = 1_790_000_000_000_000_000
VALUE = hashlib.shake_128(b"artemis-trace-benchmark").hexdigest(160)


def payload(index):
    request = ExportTraceServiceRequest()
    group = request.resource_spans.add()
    group.resource.attributes.add(key="service.name").value.string_value = "fixture"
    scope = group.scope_spans.add()
    scope.scope.name = "artemis.benchmark"
    for number in range(1, SPANS + 1):
        span = scope.spans.add(
            trace_id=index.to_bytes(16, "big"), span_id=number.to_bytes(8, "big"),
            name=f"span-{number}", start_time_unix_nano=START + index,
            end_time_unix_nano=START + index + number,
        )
        span.attributes.add(key="payload").value.string_value = VALUE
    return request.SerializeToString()


def launch(engine, binary, directory, ingest, sink):
    config = directory / "agent.conf"
    if engine.startswith("artemis"):
        storage = 'spool_dir = "trace-spool"' if engine != "artemis-volatile" else ""
        config.write_text(f'''[server]
bind = "127.0.0.1:{ingest}"
[logging]
level = "warn"
[traces]
exporter_url = "http://127.0.0.1:{sink}/v1/traces"
{storage}
[traces.limits]
queue_items = 64
''')
        return [binary, "--config", config], ingest, "/readyz"
    config.write_text(f'''logging {{
  level = "warn"
}}
otelcol.receiver.otlp "fixture" {{
  http {{
    endpoint = "127.0.0.1:{ingest}"
  }}
  output {{
    traces = [otelcol.exporter.otlphttp.fixture.input]
  }}
}}
otelcol.storage.file "fixture" {{
  fsync = true
}}
otelcol.exporter.otlphttp "fixture" {{
  client {{
    endpoint = "http://127.0.0.1:{sink}"
    compression = "none"
    timeout = "2s"
  }}
  sending_queue {{
    num_consumers = 1
    queue_size = 64
    sizer = "requests"
    storage = otelcol.storage.file.fixture.handler
  }}
}}
''')
    admin = free_port()
    while admin == ingest:
        admin = free_port()
    return [binary, "run", "--disable-reporting", "--stability.level=public-preview",
            f"--server.http.listen-addr=127.0.0.1:{admin}",
            f"--storage.path={directory / 'alloy-data'}", config], admin, "/-/ready"


def trace_stats(port, expected):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=4)) as connection:
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            connection.request("GET", "/traces/metrics")
            response = connection.getresponse()
            assert response.status == 200
            stats = {key: int(value) for key, value in
                     (line.split() for line in response.read().decode().splitlines())}
            if (stats["artemis_trace_buffered_items"] == 0
                    and stats["artemis_trace_exported_spans_total"] == expected):
                return stats
            time.sleep(0.002)
    raise AssertionError("export queue did not drain")


def await_ingest(process, port):
    deadline = time.monotonic() + 5
    while process.poll() is None and time.monotonic() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.02)
    raise RuntimeError("OTLP trace listener did not start")


def run(engine, binary, inputs, scratch):
    seen = set()
    failures = []
    condition = threading.Condition()

    class Receiver(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass

        def do_POST(self):
            try:
                assert self.path == "/v1/traces"
                size = int(self.headers["Content-Length"])
                assert 0 < size <= 262144
                batch = ExportTraceServiceRequest.FromString(self.rfile.read(size))
                received = []
                for resource in batch.resource_spans:
                    assert [(item.key, item.value.string_value) for item in resource.resource.attributes] == [
                        ("service.name", "fixture"),
                    ]
                    for scope in resource.scope_spans:
                        assert scope.scope.name == "artemis.benchmark"
                        for span in scope.spans:
                            index = int.from_bytes(span.trace_id, "big")
                            number = int.from_bytes(span.span_id, "big")
                            assert 1 <= index <= len(inputs) and 1 <= number <= SPANS
                            assert (span.name, span.start_time_unix_nano, span.end_time_unix_nano) == (
                                f"span-{number}", START + index, START + index + number,
                            )
                            assert [(item.key, item.value.string_value) for item in span.attributes] == [
                                ("payload", VALUE),
                            ]
                            received.append((index, number))
                assert received and len(received) == len(set(received))
                with condition:
                    assert not seen.intersection(received), "duplicate delivery"
                    seen.update(received)
                    condition.notify_all()
                self.send_response(200)
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", "0")
                self.end_headers()
            except Exception as error:
                with condition:
                    failures.append(repr(error))
                    condition.notify_all()
                self.close_connection = True

    def drain(count):
        with condition:
            assert condition.wait_for(lambda: failures or len(seen) >= count * SPANS, timeout=20)
            assert not failures and len(seen) == count * SPANS, failures

    def send(conn, batches):
        latencies = []
        statuses = Counter()
        for body in batches:
            started = time.perf_counter_ns()
            for _ in range(100):
                conn.request("POST", "/v1/traces", body, {"Content-Type": "application/x-protobuf"})
                response = conn.getresponse()
                raw = response.read()
                statuses[response.status] += 1
                if response.status == 200:
                    assert not ExportTraceServiceResponse.FromString(raw).partial_success.rejected_spans
                    break
                assert response.status in (429, 503), (engine, response.status, raw[:200])
                time.sleep(0.002)
            else:
                raise AssertionError("admission retry limit reached")
            latencies.append((time.perf_counter_ns() - started) / 1e6)
        return latencies, statuses

    with ThreadingHTTPServer(("127.0.0.1", 0), Receiver) as sink, \
         tempfile.TemporaryDirectory(prefix="trace-agent-", dir=scratch) as name, \
         tempfile.TemporaryFile() as output:
        thread = threading.Thread(target=sink.serve_forever, daemon=True)
        thread.start()
        try:
            ingest = free_port()
            command, admin, ready_path = launch(engine, binary, Path(name), ingest, sink.server_port)
            process = subprocess.Popen(command, cwd=name, stdout=output, stderr=output,
                                       env=os.environ | {"GOMAXPROCS": "2"})
            try:
                await_ready(process, admin, ready_path)
                await_ingest(process, ingest)
                with closing(http.client.HTTPConnection("127.0.0.1", ingest, timeout=4)) as conn:
                    _, warm_statuses = send(conn, inputs[:WARMUP])
                    drain(WARMUP)
                    before = time.perf_counter()
                    latencies, statuses = send(conn, inputs[WARMUP:])
                    drain(len(inputs))
                    elapsed = time.perf_counter() - before
                stats = trace_stats(ingest, len(inputs) * SPANS) if engine.startswith("artemis") else {}
                usage = stop_and_usage(process)
                drain(len(inputs))
            except Exception:
                output.seek(0)
                print(output.read().decode(), flush=True)
                raise
            finally:
                if process.returncode is None:
                    process.kill()
                    process.wait(timeout=5)
        finally:
            sink.shutdown()
            thread.join(timeout=5)

    ordered = sorted(latencies)
    return {
        "engine": engine,
        "verified_spans_per_second": len(latencies) * SPANS / elapsed,
        "verified_spans_including_warmup": len(seen),
        "ack_latency_ms": {f"p{p}": ordered[math.ceil(p / 100 * len(ordered)) - 1] for p in (50, 95, 99)},
        "ack_latency_ms_raw": latencies,
        "warmup_statuses": warm_statuses,
        "measured_statuses": statuses,
        "lifetime_cpu_seconds": usage.ru_utime + usage.ru_stime,
        "lifetime_peak_rss_bytes": usage.ru_maxrss * 1024,
        "wal_syncs_including_warmup": stats.get("artemis_trace_spool_syncs_total"),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artemis", type=Path, required=True)
    parser.add_argument("--alloy", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--scratch", type=Path, default=Path("/tmp"))
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--requests", type=int, default=1000)
    args = parser.parse_args()
    if min(args.runs, args.requests) < 1:
        parser.error("runs and requests must be positive")
    engines = {"artemis-durable": args.artemis, "alloy-durable": args.alloy,
               "artemis-volatile": args.artemis}
    if args.baseline is not None:
        engines["artemis-baseline"] = args.baseline
    inputs = [payload(index) for index in range(1, args.requests + WARMUP + 1)]
    digests = {}
    for binary in set(engines.values()):
        with binary.open("rb") as source:
            digests[binary] = hashlib.file_digest(source, "sha256").hexdigest()
    print(json.dumps({"warmup": WARMUP, "requests": args.requests, "spans_per_request": SPANS,
                      "kernel": os.uname().release, "arch": os.uname().machine,
                      "inputs_sha256": hashlib.sha256(b"".join(inputs)).hexdigest(),
                      "binaries": {engine: digests[binary] for engine, binary in engines.items()}}), flush=True)
    order = list(engines)
    for repeat in range(args.runs):
        start = repeat % len(order)
        for engine in order[start:] + order[:start]:
            result = run(engine, engines[engine].resolve(), inputs, args.scratch)
            print(json.dumps({"repeat": repeat + 1, **result}), flush=True)


if __name__ == "__main__":
    main()
