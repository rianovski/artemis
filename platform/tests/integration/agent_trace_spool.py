#!/usr/bin/env python3
"""Exercise trace admission, tail sampling, and export across real process failures."""

from contextlib import contextmanager
import errno
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import threading
import time

from agent_log_spool import kill, wait
from metrics_smoke import field, port
from traces_smoke import make_trace, request


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        assert self.path == "/v1/traces"
        data = self.rfile.read(int(self.headers["Content-Length"]))
        stall = self.server.stall
        if stall is not None and stall in data:
            self.server.stalls.append(data)
            time.sleep(3)
            return
        status = self.server.status
        self.server.attempts.append((time.monotonic(), data, status))
        if status == 200:
            self.server.delivered.append(data)
        body = self.server.response if status == 200 else b""
        self.send_response(status)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", str(len(body)))
        if status == 503:
            self.send_header("Retry-After", "1")
        self.end_headers()
        self.wfile.write(body)


class Sink(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.status = 200
        self.response = b""
        self.attempts = []
        self.delivered = []
        self.stall = None
        self.stalls = []


def stats(number):
    status, body = request(number, "/traces/metrics")
    assert status == 200
    return {key.removeprefix("artemis_trace_"): int(value)
            for key, value in (row.split() for row in body.decode().splitlines())}


def submit(number, data):
    return request(number, "/v1/traces", payload=data)[0]


def span(trace, identifier, name, *, error=False):
    now = time.time_ns()
    data = (field(1, trace.to_bytes(16, "big")) + field(2, identifier.to_bytes(8, "big"))
            + field(5, name.encode()) + b"\x39" + struct.pack("<Q", now)
            + b"\x41" + struct.pack("<Q", now + 100))
    if error:
        data += field(15, b"\x18\x02")
    return field(1, field(2, field(2, data)))


@contextmanager
def agent(binary, root, sink, spool, *, tail=False):
    number = port()
    config = root / f"trace-agent-{number}.toml"
    config.write_text(f'''[server]
bind = "127.0.0.1:{number}"
shutdown_timeout_secs = 3
[traces]
exporter_url = "http://127.0.0.1:{sink.server_port}/v1/traces"
spool_dir = {json.dumps(str(spool))}
[traces.limits]
max_request_bytes = 16384
queue_items = 4
export_attempts = 1
'''+ ('''[traces.tail]
decision_wait_ms = 2500
decision_ttl_ms = 30000
sample_errors = true
''' if tail else ""))
    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen([binary, "--config", config], stdout=output, stderr=output)
        try:
            def healthy():
                assert process.poll() is None
                try:
                    return request(number, "/healthz")[0] == 200
                except OSError:
                    return False
            wait(healthy, "trace agent startup")
            yield process, number, config
        except Exception:
            output.seek(0)
            print(output.read().decode(), file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


def tail_recovery(binary, root, sink):
    spool = root / "tail"
    sink.status = 503
    start = len(sink.attempts)
    with agent(binary, root, sink, spool, tail=True) as (process, number, config):
        assert submit(number, span(11, 1, "parent-before-crash") + span(12, 1, "discard-healthy")) == 200
        assert stats(number)["pending_traces"] == 2
        other = root / "second-writer.toml"
        other.write_text(config.read_text().replace(f"127.0.0.1:{number}", f"127.0.0.1:{port()}"))
        result = subprocess.run([binary, "--config", other], capture_output=True, timeout=5)
        assert result.returncode != 0 and b"locked by another writer" in result.stderr
        kill(process)
    assert len(sink.attempts) == start

    with agent(binary, root, sink, spool, tail=True) as (process, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 2
        assert stats(number)["pending_traces"] == 2
        assert submit(number, span(11, 2, "error-after-restart", error=True)) == 200
        wait(lambda: len(sink.attempts) >= start + 2, "durable retries after sampling")
        first, second = sink.attempts[start:start + 2]
        assert second[0] - first[0] >= 0.95 and first[1] == second[1]
        assert stats(number)["sampled_out_spans_total"] == 1
        assert stats(number)["export_dropped_spans_total"] == 0
        kill(process)

    with (spool / "wal.log").open("ab") as wal:
        wal.write(b"\x01\x00\x00")
        wal.flush()
        os.fsync(wal.fileno())
    sink.status = 200
    cutoff = len(sink.delivered)
    with agent(binary, root, sink, spool, tail=True) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 2
        wait(lambda: stats(number)["exported_spans_total"] == 2, "export replay")
        assert sink.delivered[cutoff] == first[1]
        assert b"parent-before-crash" in sink.delivered[cutoff]
        assert b"error-after-restart" in sink.delivered[cutoff + 1]
        assert submit(number, span(12, 2, "late-cached-drop", error=True)) == 200
        assert submit(number, span(11, 3, "late-cached-keep")) == 200
        wait(lambda: stats(number)["exported_spans_total"] == 3, "recovered keep decision")
        assert stats(number)["sampled_out_spans_total"] == 1
        assert len(sink.delivered) == cutoff + 3 and b"late-cached-keep" in sink.delivered[-1]

    with agent(binary, root, sink, spool, tail=True) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 0
        assert stats(number)["buffered_items"] == 0


def export_outcomes(binary, root, sink):
    spool = root / "export"
    sink.status = 503
    start = len(sink.attempts)
    with agent(binary, root, sink, spool) as (process, number, _):
        for trace in range(1, 5):
            assert submit(number, span(trace, 1, f"queued-{trace}")) == 200
        assert submit(number, span(5, 1, "over-budget")) == 503
        wait(lambda: len(sink.attempts) > start, "transient failure")
        process.terminate()
        assert process.wait(timeout=5) == 0
    sink.status = 200
    cutoff = len(sink.delivered)
    with agent(binary, root, sink, spool) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 4
        wait(lambda: stats(number)["exported_spans_total"] == 4, "drain after SIGTERM")
        for number_in_queue, data in enumerate(sink.delivered[cutoff:], 1):
            assert f"queued-{number_in_queue}".encode() in data
        assert len(sink.delivered) == cutoff + 4
        sink.response = field(1, b"\x08\x01")
        assert submit(number, span(20, 1, "accepted") + span(20, 2, "partially-rejected")) == 200
        wait(lambda: stats(number)["export_dropped_spans_total"] == 1, "partial acknowledgement")
        assert stats(number)["exported_spans_total"] == 5
        sink.response = b""
        sink.status = 400
        assert submit(number, span(21, 1, "terminal-rejection")) == 200
        wait(lambda: stats(number)["export_dropped_spans_total"] == 2, "terminal acknowledgement")

    sink.status = 200
    with agent(binary, root, sink, spool) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 0
        assert stats(number)["buffered_items"] == 0


def full_disk(binary, root, sink, fault):
    with tempfile.TemporaryDirectory(dir=fault) as directory:
        spool = Path(directory) / "spool"
        sink.status = 503
        with agent(binary, root, sink, spool) as (_, number, _):
            assert submit(number, span(1, 1, "committed-before-full-disk")) == 200
            filler = Path(directory) / "filler"
            with filler.open("wb", buffering=0) as file:
                while True:
                    try:
                        file.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC
                        break
            now = time.time_ns()
            uncommitted = b"".join(make_trace(index, now)[1] for index in (2, 3, 4))
            assert submit(number, uncommitted) == 503
            assert stats(number)["spool_failures_total"] == 1
            assert request(number, "/healthz")[0] == 200
            assert request(number, "/readyz")[0] == 503
            filler.unlink()
            assert submit(number, uncommitted) == 503

        sink.status = 200
        cutoff = len(sink.delivered)
        with agent(binary, root, sink, spool) as (_, number, _):
            assert stats(number)["spool_recovered_spans_total"] == 1
            wait(lambda: stats(number)["exported_spans_total"] == 1, "recover after disk full")
            assert b"committed-before-full-disk" in sink.delivered[cutoff]
            assert submit(number, uncommitted) == 200
            wait(lambda: stats(number)["exported_spans_total"] == 13, "retry unacknowledged trace")


def flush_during_stall(binary, root, sink):
    spool = root / "stall"
    sink.status = 503
    start = len(sink.attempts)
    cutoff = len(sink.delivered)
    with agent(binary, root, sink, spool) as (process, number, _):
        assert submit(number, span(1, 1, "completed-before-stall")) == 200
        assert submit(number, span(2, 1, "blocked-second")) == 200
        wait(lambda: len(sink.attempts) > start, "initial blocked export")
        sink.stall = b"blocked-second"
        sink.status = 200
        wait(lambda: sink.stalls, "second export did not block")
        def completion_flushed():
            row = stats(number)
            return row["buffered_items"] == 1 and row["spool_syncs_total"] == 3
        wait(completion_flushed, "completion flush during stalled export")
        kill(process)

    sink.stall = None
    with agent(binary, root, sink, spool) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 1
        wait(lambda: stats(number)["buffered_items"] == 0, "stalled frame replay")
        assert len(sink.delivered) == cutoff + 2
        assert b"completed-before-stall" in sink.delivered[cutoff]
        assert sink.delivered[cutoff + 1] == sink.stalls[-1]


def upgrade_and_rollback(binary, baseline, root, sink):
    spool = root / "upgrade"
    sink.status = 503
    with agent(baseline, root, sink, spool) as (process, number, _):
        for trace in (1, 2):
            assert submit(number, span(trace, 1, f"before-upgrade-{trace}")) == 200
        kill(process)

    sink.status = 200
    with agent(binary, root, sink, spool) as (process, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 2
        wait(lambda: stats(number)["buffered_items"] == 0, "upgrade WAL drain")
        sink.status = 503
        assert submit(number, span(3, 1, "queued-before-rollback")) == 200
        kill(process)

    sink.status = 200
    cutoff = len(sink.delivered)
    with agent(baseline, root, sink, spool) as (_, number, _):
        assert stats(number)["spool_recovered_spans_total"] == 1
        wait(lambda: stats(number)["buffered_items"] == 0, "rollback WAL replay")
        assert len(sink.delivered) == cutoff + 1
        assert b"queued-before-rollback" in sink.delivered[-1]


def main():
    binary = str(Path(sys.argv[1]).resolve())
    baseline = str(Path(sys.argv[2]).resolve()) if len(sys.argv) > 2 else None
    with tempfile.TemporaryDirectory(prefix="artemis-agent-trace-spool-") as directory, Sink() as sink:
        root = Path(directory)
        worker = threading.Thread(target=sink.serve_forever, daemon=True)
        worker.start()
        try:
            tail_recovery(binary, root, sink)
            export_outcomes(binary, root, sink)
            flush_during_stall(binary, root, sink)
            fault = os.environ.get("ARTEMIS_ENOSPC_ROOT")
            if fault:
                full_disk(binary, root, sink, fault)
            if baseline:
                upgrade_and_rollback(binary, baseline, root, sink)
            print(json.dumps({"pending_tail_recovery": True, "cached_decisions": True,
                              "exact_payload_retry": True, "torn_tail": True,
                              "sigterm_fifo_recovery": True, "bounded_admission": True,
                              "terminal_and_partial_ack": True, "flush_during_stall": True,
                              "upgrade_and_rollback": bool(baseline), "enospc_recovery": bool(fault)}))
        finally:
            sink.shutdown()
            worker.join(timeout=5)


if __name__ == "__main__":
    main()
