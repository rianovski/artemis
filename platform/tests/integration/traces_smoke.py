#!/usr/bin/env python3
"""Exercise acknowledged traces through process death, replay and full storage."""

import base64
import errno
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import signal
import struct
import subprocess
import sys
import tempfile
import time

from metrics_smoke import field, port, ready


def make_trace(number, start):
    trace_id = number.to_bytes(16, "big")
    spans = []
    for index in range(1, 5):
        span_id = index.to_bytes(8, "big")
        name = f"durable-{number}-{index}".encode()
        attribute = field(1, b"payload") + field(2, field(1, hashlib.shake_128(name).hexdigest(350).encode()))
        span = (field(1, trace_id) + field(2, span_id) + field(5, name)
                + b"\x39" + struct.pack("<Q", start + index)
                + b"\x41" + struct.pack("<Q", start + index + 123) + field(9, attribute))
        spans.append(field(2, span))
    return trace_id.hex(), field(1, field(2, b"".join(spans)))


def request(number, path, token=None, payload=None):
    headers = {"Authorization": "Bearer " + token} if token else {}
    if payload is not None:
        headers.update({"Content-Type": "application/x-protobuf", "Content-Encoding": "gzip"})
        payload = gzip.compress(payload)
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=5)
    try:
        connection.request("POST" if payload is not None else "GET", path, body=payload, headers=headers)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def run(binary, root, fault=None):
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    ports = {port()}
    while len(ports) < 3:
        ports.add(port())
    data, grpc, admin = sorted(ports)
    path = root / "data"
    config = root / "traces.toml"
    config.write_text(f'''bind = "127.0.0.1:{data}"
grpc_bind = "127.0.0.1:{grpc}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(path))}
maintenance_interval_secs = {2 if fault != "append" else 3600}
retention_secs = 3600
shutdown_timeout_secs = 3
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier}"
access = "read_write"
''')
    config.chmod(0o600)
    args = [binary, "--config", str(config)]
    assert subprocess.run(args + ["--check-config"], capture_output=True, check=True).stdout.strip() == b"configuration valid"
    assert subprocess.run([binary, "--hash-token"], input=token.encode(), capture_output=True, check=True).stdout.decode().strip() == verifier
    log = root / "process.log"
    process = None
    acknowledged = {}
    start_ns = time.time_ns()

    def start():
        nonlocal process
        with log.open("ab") as output:
            process = subprocess.Popen(args, stdout=output, stderr=output)
        ready(process, admin)

    def stop(kill=False):
        nonlocal process
        process.send_signal(signal.SIGKILL if kill else signal.SIGTERM)
        assert process.wait(timeout=6) == (-signal.SIGKILL if kill else 0), log.read_text()
        process = None

    def write(index):
        trace_id, payload = make_trace(index, start_ns)
        status, body = request(data, "/v1/traces", token, payload)
        if status == 200:
            assert body == b"", body
            acknowledged[trace_id] = index
        return status

    def verify():
        for trace_id, index in acknowledged.items():
            status, payload = request(data, "/api/traces/" + trace_id, token)
            assert status == 200, (status, payload)
            spans = [span for resource in json.loads(payload)["batches"] for scope in resource["scopeSpans"] for span in scope["spans"]]
            assert len(spans) == 4
            for span_index, span in enumerate(spans, 1):
                assert base64.b64decode(span["traceId"]).hex() == trace_id
                assert base64.b64decode(span["spanId"]).hex() == f"{span_index:016x}"
                assert span["name"] == f"durable-{index}-{span_index}"
                assert int(span["startTimeUnixNano"]) == start_ns + span_index
                assert int(span["endTimeUnixNano"]) == start_ns + span_index + 123
                assert span["attributes"][0]["value"]["stringValue"] == hashlib.shake_128(span["name"].encode()).hexdigest(350)

    try:
        start()
        locked = subprocess.run(args + ["--compact"], capture_output=True)
        assert locked.returncode != 0 and b"locked" in locked.stderr
        for cycle in range(3):
            for index in range(1 + cycle * 10, 11 + cycle * 10):
                assert write(index) == 200
            if cycle == 0 and fault != "append":
                deadline = time.monotonic() + 6
                while time.monotonic() < deadline:
                    if json.loads((path / "manifest.json").read_text())["through_sequence"] >= 10:
                        break
                    time.sleep(0.02)
                else:
                    raise AssertionError("retention checkpoint did not publish")
            stop(kill=True)
            if cycle == 1:
                with (path / "wal.log").open("ab") as wal:
                    wal.write(b"\x01\x02\x03")
                    wal.flush()
                    os.fsync(wal.fileno())
            start()
            verify()

        if fault:
            before = (path / "manifest.json").read_bytes()
            filler = root / "filler"
            with filler.open("wb", buffering=0) as output:
                while True:
                    try:
                        output.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                        break
            if fault == "checkpoint":
                assert process.wait(timeout=8) != 0, "checkpoint failure did not surface"
                process = None
                assert (path / "manifest.json").read_bytes() == before
            else:
                for index in range(31, 131):
                    status = write(index)
                    if status == 503:
                        break
                    assert status == 200, status
                else:
                    raise AssertionError("full filesystem did not reject writes")
                assert request(admin, "/readyz")[0] == 503
                stop(kill=True)
            filler.unlink()
            start()
            verify()

        stop()
        compacted = subprocess.run(args + ["--compact"], capture_output=True, check=True)
        assert json.loads(compacted.stdout)["status"] == "compacted"
        start()
        verify()
        stop()
        assert token not in log.read_text()
        print(json.dumps({"sigkill_cycles": 3, "acknowledged_traces": len(acknowledged),
                          "acknowledged_spans": 4 * len(acknowledged), "torn_tail_recovered": True,
                          "offline_compaction_verified": True, "enospc": fault}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="artemis-traces-") as directory:
        run(binary, Path(directory))
    if root := os.environ.get("ARTEMIS_ENOSPC_ROOT"):
        stat = os.statvfs(root)
        assert os.path.ismount(root) and stat.f_blocks * stat.f_frsize <= 16 * 1024 * 1024, "use a dedicated <=16 MiB mount"
        for fault in ("append", "checkpoint"):
            with tempfile.TemporaryDirectory(prefix="artemis-traces-enospc-", dir=root) as directory:
                run(binary, Path(directory), fault=fault)


if __name__ == "__main__":
    main()
