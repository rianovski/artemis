#!/usr/bin/env python3
"""Verify metrics spool admission, replay and failure handling through HTTP."""

from contextlib import contextmanager
import errno
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time

from metrics_smoke import field, port, request


class Collector(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.mode = "unavailable"
        self.received = []
        self.respond = threading.Event()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        assert self.path == "/v1/metrics"
        data = self.rfile.read(int(self.headers["Content-Length"]))
        mode = self.server.mode
        self.server.received.append(data)
        if mode == "blocked":
            self.server.respond.wait(timeout=5)
        status = {"unavailable": 503, "bad_request": 400, "throttled": 429}.get(mode, 200)
        body = b"\x0a\x02\x08\x01" if mode == "partial" else b""
        self.send_response(status)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", str(len(body)))
        if mode == "throttled":
            self.send_header("Retry-After", "1")
        self.end_headers()
        try:
            self.wfile.write(body)
        except OSError:
            pass


def eventually(predicate, message, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError(message)


def payload(name, count=1):
    stamp = time.time_ns()
    data = b"".join(field(1, b"\x19" + struct.pack("<Q", stamp + i) + b"\x21" + struct.pack("<d", 42))
                    for i in range(count))
    return field(1, field(2, field(2, field(1, name.encode()) + field(5, data))))


def admit(number, body):
    connection = HTTPConnection("127.0.0.1", number, timeout=5)
    try:
        connection.request("POST", "/v1/metrics", body, {"Content-Type": "application/x-protobuf"})
        response = connection.getresponse()
        response.read()
        return response.status
    finally:
        connection.close()


def metric(number, name):
    status, body = request(number, "/metrics")
    assert status == 200, status
    values = {line.split()[0]: int(line.split()[1])
              for line in body.decode().splitlines() if line and not line.startswith("#")}
    return values[f"artemis_{name}"]


def config(root, spool, number, upstream, path="/v1/metrics", queue_items=2):
    filename = root / f"agent-{number}.toml"
    filename.write_text(
        f'[server]\nbind = "127.0.0.1:{number}"\nshutdown_timeout_secs = 2\n'
        f'[metrics]\nexporter_url = "http://127.0.0.1:{upstream}{path}"\n'
        + (f'spool_dir = {json.dumps(str(spool))}\n' if spool is not None else "")
        + f'[metrics.limits]\nqueue_items = {queue_items}\nqueue_bytes = 131072\n'
        'max_request_bytes = 65536\nbatch_bytes = 65536\nexport_attempts = 1\n'
        'retry_backoff_ms = 30\nretry_max_delay_ms = 150\n',
    )
    return filename


@contextmanager
def agent(binary, root, spool, collector, queue_items=2):
    number = port()
    filename = config(root, spool, number, collector.server_port, queue_items=queue_items)
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen([binary, "--config", filename], stdout=log, stderr=log)
        try:
            def running():
                if process.poll() is not None:
                    log.seek(0)
                    raise AssertionError(log.read().decode())
                try:
                    return request(number, "/healthz")[0] == 200
                except OSError:
                    return False
            eventually(running, "agent startup")
            yield process, number
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)


def reject_start(binary, root, spool, collector, expected, path="/v1/metrics"):
    filename = config(root, spool, port(), collector.server_port, path)
    rejected = subprocess.run([binary, "--config", filename], text=True, capture_output=True, timeout=5)
    assert rejected.returncode != 0 and expected in rejected.stderr, rejected.stderr


def run(binary, root, collector):
    spool = root / "spool"
    with agent(binary, root, spool, collector) as (process, number):
        assert admit(number, payload("durable_first")) == 200
        eventually(lambda: bool(collector.received), "first batch must be in flight")
        first = collector.received[0]
        assert admit(number, payload("durable_second")) == 200
        assert admit(number, payload("durable_overflow")) == 503
        assert metric(number, "buffered_samples") == 2
        reject_start(binary, root, spool, collector, "locked by another writer")
        process.kill()
        assert process.wait(timeout=5) == -signal.SIGKILL
    with (spool / "wal.log").open("ab") as wal:
        wal.write(b"\x01\x00\x00")
        wal.flush()
        os.fsync(wal.fileno())
    reject_start(binary, root, spool, collector, "storage kind does not match", path="/other")
    cutoff = len(collector.received)
    collector.mode = "blocked"
    with agent(binary, root, spool, collector) as (process, number):
        eventually(lambda: len(collector.received) > cutoff, "recovered batch was not delivered")
        assert metric(number, "recovered_samples_total") == 2
        assert collector.received[cutoff] == first
        collector.mode = "success"
        collector.respond.set()
        eventually(lambda: metric(number, "buffered_samples") == 0, "recovered batches were not acknowledged")
        delivered = collector.received[cutoff:]
        assert len(delivered) == 2 and b"durable_second" in delivered[1], delivered
        assert metric(number, "exported_samples_total") == 2
        assert not any(b"durable_overflow" in body for body in collector.received)

        collector.mode = "partial"
        cutoff = len(collector.received)
        assert admit(number, payload("durable_partial")) == 200
        eventually(lambda: metric(number, "buffered_samples") == 0, "partial success was not committed")
        assert metric(number, "dropped_samples_total") == 1
        assert len(collector.received) == cutoff + 1

        collector.mode = "bad_request"
        cutoff = len(collector.received)
        assert admit(number, payload("durable_invalid_downstream")) == 200
        eventually(lambda: metric(number, "buffered_samples") == 0, "terminal rejection was not committed")
        assert metric(number, "dropped_samples_total") == 2
        assert len(collector.received) == cutoff + 1

        collector.mode = "throttled"
        cutoff = len(collector.received)
        assert admit(number, payload("durable_retry_after")) == 200
        eventually(lambda: metric(number, "export_failures_total") == 3, "retryable response was not observed")
        collector.mode = "success"
        time.sleep(0.3)
        assert len(collector.received) == cutoff + 1
        eventually(lambda: metric(number, "buffered_samples") == 0, "delayed retry was not delivered")
        assert collector.received[cutoff:] == [collector.received[cutoff]] * 2

        collector.mode = "unavailable"
        assert admit(number, payload("durable_term")) == 200
        assert metric(number, "dropped_samples_total") == 2
        process.terminate()
        assert process.wait(timeout=4) == 0
    cutoff = len(collector.received)
    collector.mode = "success"
    with agent(binary, root, spool, collector) as (_, number):
        eventually(lambda: metric(number, "exported_samples_total") == 1, "SIGTERM backlog was not delivered")
        assert metric(number, "recovered_samples_total") == 1
        assert len(collector.received) == cutoff + 1 and b"durable_term" in collector.received[-1]
        eventually(lambda: metric(number, "buffered_samples") == 0, "replayed SIGTERM batch remained")
    cutoff = len(collector.received)
    with agent(binary, root, spool, collector) as (_, number):
        assert metric(number, "recovered_samples_total") == 0
        time.sleep(0.2)
        assert len(collector.received) == cutoff


def disk_full(binary, root, fault, collector):
    with tempfile.TemporaryDirectory(prefix="agent-spool-", dir=fault) as fault_dir:
        pressure = Path(fault_dir) / "pressure"
        spool = Path(fault_dir) / "spool"
        cutoff = len(collector.received)
        with agent(binary, root, spool, collector) as (_, number):
            with pressure.open("wb", buffering=0) as handle:
                for _ in range(8192):
                    try:
                        handle.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                        break
                else:
                    raise AssertionError("test volume never filled")
            assert admit(number, payload("durable_no_space", 512)) == 503
            assert metric(number, "spool_failures_total") == 1
            assert metric(number, "accepted_samples_total") == 0
        pressure.unlink()
        with agent(binary, root, spool, collector) as (_, number):
            assert metric(number, "recovered_samples_total") == 0
        assert len(collector.received) == cutoff


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(prefix="artemis-metrics-spool-") as tmp, Collector() as collector:
        thread = threading.Thread(target=collector.serve_forever, daemon=True)
        thread.start()
        try:
            run(binary, Path(tmp), collector)
            fault = os.environ.get("ARTEMIS_ENOSPC_ROOT")
            if fault:
                disk_full(binary, Path(tmp), Path(fault), collector)
        finally:
            collector.shutdown()
            thread.join(timeout=5)
    print(json.dumps({"sigkill_replay": True, "torn_tail": True, "sigterm_replay": True,
                      "fifo_and_inflight_budget": True, "single_writer_and_route_identity": True,
                      "partial_and_terminal_not_retried": True, "retry_after_verified": True,
                      "enospc_verified": bool(fault)}))
