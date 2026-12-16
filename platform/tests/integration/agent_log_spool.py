#!/usr/bin/env python3
"""Exercise durable log delivery and reader checkpoints through process restart."""

from contextlib import contextmanager
import errno
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import time

from logs_smoke import call
from metrics_smoke import port, ready


class Sink(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.available = False
        self.attempts = []
        self.delivered = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        assert self.path == "/v1/logs"
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.attempts.append(body)
        available = self.server.available
        if available:
            self.server.delivered.append(body)
        self.send_response(200 if available else 503)
        self.send_header("Content-Type", "application/x-protobuf")
        self.send_header("Content-Length", "0")
        if not available:
            self.send_header("Retry-After", "0")
        self.end_headers()


def wait(predicate, label):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.02)
    raise AssertionError(label)


def metrics(number):
    status, body = call(number, "/logs/metrics")
    assert status == 200
    return {key.removeprefix("artemis_log_"): int(value)
            for key, value in (row.split() for row in body.decode().splitlines())}


def append(path, data):
    with path.open("a") as file:
        file.write(data)


@contextmanager
def agent(binary, root, sink, source, spool, *, format="text", from_beginning=True):
    number = port()
    config = root / f"agent-{number}.toml"
    config.write_text(f'''[server]
bind = "127.0.0.1:{number}"
shutdown_timeout_secs = 3
[logs]
exporter_url = "http://127.0.0.1:{sink.server_port}/v1/logs"
spool_dir = {json.dumps(str(spool))}
[logs.limits]
max_line_bytes = 32768
batch_records = 1
poll_interval_ms = 100
[[logs.file]]
name = "spooled-logs"
path = {json.dumps(str(source))}
format = "{format}"
from_beginning = {str(from_beginning).lower()}
''')
    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen([binary, "--config", config], stdout=output, stderr=output)
        try:
            def healthy():
                assert process.poll() is None
                try:
                    return call(number, "/healthz")[0] == 200
                except OSError:
                    return False
            wait(healthy, "agent startup")
            yield process, number, config
        except Exception:
            output.seek(0)
            print(output.read().decode(), file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


def kill(process):
    process.kill()
    assert process.wait(timeout=5) == -signal.SIGKILL


def rotation(binary, root, sink):
    spool = root / "rotation-spool"
    source = root / "service.log"
    source.write_text("first-before-crash\nsecond-old-inode\n")
    with agent(binary, root, sink, source, spool) as (process, number, config):
        wait(lambda: len(sink.attempts) >= 3, "transient retries")
        assert len(set(sink.attempts)) == 1
        original = sink.attempts[0]
        assert b"first-before-crash" in original
        assert metrics(number)["spool_pending_records"] == 1
        assert metrics(number)["export_dropped_records_total"] == 0
        other = config.with_name("second.toml")
        other.write_text(config.read_text().replace(f"127.0.0.1:{number}", f"127.0.0.1:{port()}"))
        rejected = subprocess.run([binary, "--config", other], capture_output=True, timeout=5)
        assert rejected.returncode != 0 and b"locked by another writer" in rejected.stderr
        kill(process)

    with (spool / "wal.log").open("ab") as wal:
        wal.write(b"\x01\x00\x00")
        wal.flush()
        os.fsync(wal.fileno())
    rotated = source.with_suffix(".log.1")
    source.rename(rotated)
    append(rotated, "third-old-inode\n")
    source.write_text("fourth-new-file\n")
    sink.available = True
    with agent(binary, root, sink, source, spool) as (_, number, _):
        wait(lambda: metrics(number)["exported_records_total"] == 4, "replay and rotation recovery")
        assert sink.delivered[0] == original
        for row, expected in zip(sink.delivered, (
            b"first-before-crash", b"second-old-inode", b"third-old-inode", b"fourth-new-file",
        ), strict=True):
            assert expected in row, row
        assert metrics(number)["spool_recovered_records_total"] == 1
        assert metrics(number)["recovery_gaps_total"] == 0

    with agent(binary, root, sink, source, spool) as (process, number, _):
        ready(process, number)
        assert metrics(number)["spool_recovered_records_total"] == 0
        append(source, "fifth-after-clean-restart\n")
        wait(lambda: metrics(number)["exported_records_total"] == 1, "cursor resume")
        assert len(sink.delivered) == 5 and b"fifth-after-clean-restart" in sink.delivered[-1]


def fragments(binary, root, sink):
    spool = root / "cri-spool"
    source = root / "cri.log"
    timestamp = "2026-11-10T03:18:01.017421762Z"
    source.write_text(f"{timestamp} stdout P first \n{timestamp} stderr F checkpoint\n")
    cutoff = len(sink.delivered)
    with agent(binary, root, sink, source, spool, format="cri") as (process, number, _):
        wait(lambda: metrics(number)["exported_records_total"] == 1, "checkpoint stderr")
        wal = spool / "wal.log"
        offset = wal.stat().st_size
        append(source, f"{timestamp} stdout F sec")
        wait(lambda: wal.stat().st_size > offset, "physical fragment checkpoint")
        kill(process)

    append(source, "ond\n")
    with agent(binary, root, sink, source, spool, format="cri") as (_, number, _):
        wait(lambda: metrics(number)["exported_records_total"] == 1, "CRI assembly recovery")
        stderr, stdout = sink.delivered[cutoff:]
        assert b"checkpoint" in stderr and b"stderr" in stderr
        assert b"first second" in stdout and b"stdout" in stdout


def truncation(binary, root, sink):
    source = root / "truncate.log"
    source.write_text("old-initial-history" * 8 + "\n")
    spool = root / "truncate-spool"
    cutoff = len(sink.delivered)
    with agent(binary, root, sink, source, spool, from_beginning=False) as (process, number, _):
        ready(process, number)
        kill(process)
    inode = source.stat().st_ino
    source.write_text("regrown-after-truncate" * 12 + "\n")
    assert source.stat().st_ino == inode
    with agent(binary, root, sink, source, spool, from_beginning=False) as (_, number, _):
        wait(lambda: metrics(number)["exported_records_total"] == 1, "regrown file recovery")
        assert metrics(number)["recovery_gaps_total"] == 1
        assert len(sink.delivered) == cutoff + 1
        assert b"regrown-after-truncate" in sink.delivered[-1]


def full_disk(binary, root, sink, fault_root):
    with tempfile.TemporaryDirectory(prefix="agent-log-fault-", dir=fault_root) as directory:
        fault = Path(directory)
        spool = fault / "spool"
        source = root / "disk.log"
        source.touch()
        cutoff = len(sink.delivered)
        with agent(binary, root, sink, source, spool) as (process, number, _):
            ready(process, number)
            filler = fault / "filler"
            with filler.open("wb", buffering=0) as file:
                while True:
                    try:
                        file.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC
                        break
            append(source, "disk-recovered-" + "x" * 8192 + "\n")
            wait(lambda: metrics(number)["spool_failures_total"] == 1, "spool ENOSPC")
            assert call(number, "/healthz")[0] == 200 and call(number, "/readyz")[0] == 503
            assert len(sink.delivered) == cutoff
            filler.unlink()
        with agent(binary, root, sink, source, spool) as (_, number, _):
            wait(lambda: metrics(number)["exported_records_total"] == 1, "resume after ENOSPC")
            assert len(sink.delivered) == cutoff + 1 and b"disk-recovered-" in sink.delivered[-1]


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="artemis-agent-log-spool-") as directory, Sink() as sink:
        root = Path(directory)
        worker = threading.Thread(target=sink.serve_forever, daemon=True)
        worker.start()
        try:
            rotation(binary, root, sink)
            fragments(binary, root, sink)
            truncation(binary, root, sink)
            fault = os.environ.get("ARTEMIS_ENOSPC_ROOT")
            if fault:
                full_disk(binary, root, sink, fault)
            print(json.dumps({"sigkill_replay": True, "exact_payload": True, "torn_tail": True,
                              "retained_rotation": True, "cri_and_physical_fragments": True,
                              "copytruncate_regrow": True, "enospc_recovery": bool(fault)}))
        finally:
            sink.shutdown()
            worker.join(timeout=5)


if __name__ == "__main__":
    main()
