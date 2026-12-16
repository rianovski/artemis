#!/usr/bin/env python3
"""Verify durable HTTP acknowledgements across real process kills and optional ENOSPC."""

import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode


def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def varint(value):
    output = bytearray()
    while value > 127:
        output.append((value & 127) | 128)
        value >>= 7
    output.append(value)
    return bytes(output)


def field(tag, payload):
    return varint(tag * 8 + 2) + varint(len(payload)) + payload


def remote_write(samples):
    labels = field(1, field(1, b"__name__") + field(2, b"crash_probe"))
    encoded = labels + b"".join(field(2, b"\x09" + struct.pack("<d", value) + b"\x10" + varint(timestamp)) for timestamp, value in samples)
    protobuf = field(1, encoded)
    length = len(protobuf) - 1
    if length < 60:
        literal = bytes([length << 2])
    else:
        width = (length.bit_length() + 7) // 8
        literal = bytes([(59 + width) << 2]) + length.to_bytes(width, "little")
    return varint(len(protobuf)) + literal + protobuf


def request(number, path, token=None, samples=None):
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=5)
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    body = None
    if samples is not None:
        body = remote_write(samples)
        headers.update({"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy", "X-Prometheus-Remote-Write-Version": "0.1.0"})
    try:
        connection.request("POST" if body is not None else "GET", path, body=body, headers=headers)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def ready(process, number):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        assert process.poll() is None, "metrics exited before readiness"
        try:
            if request(number, "/readyz")[0] == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.02)
    raise AssertionError("metrics readiness deadline exceeded")


def run(binary, root, disk_full=False, checkpoint_failure=False):
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    data_port, admin_port = port(), port()
    while data_port == admin_port:
        admin_port = port()
    path = root / "data"
    config = root / "metrics.toml"
    config.write_text(f'''bind = "127.0.0.1:{data_port}"
admin_bind = "127.0.0.1:{admin_port}"
data_dir = {json.dumps(str(path))}
maintenance_interval_secs = {1 if checkpoint_failure or not disk_full else 3600}
retention_secs = 60
shutdown_timeout_secs = 2
[[credentials]]
tenant = "alpha"
token_sha256 = "{verifier}"
access = "read_write"
''')
    config.chmod(0o600)
    checked = subprocess.run([binary, "--config", str(config), "--check-config"], capture_output=True, check=True)
    assert checked.stdout.strip() == b"configuration valid"
    hashed = subprocess.run([binary, "--hash-token"], input=(token + "\n").encode(), capture_output=True, check=True)
    assert hashed.stdout.decode().strip() == verifier
    log = root / "process.log"
    process = None
    acknowledged = {}
    base = int(time.time() * 1_000) - 5_000

    def start():
        nonlocal process
        with log.open("ab") as output:
            process = subprocess.Popen([binary, "--config", str(config)], stdout=output, stderr=output)
        ready(process, admin_port)

    def query():
        params = urlencode({"query": "crash_probe[30s]", "time": f"{base // 1_000 + 15}.000"})
        status, body = request(data_port, "/api/v1/query?" + params, token)
        assert status == 200, (status, body)
        rows = json.loads(body)["data"]["result"]
        return {round(timestamp * 1_000): float(value) for row in rows for timestamp, value in row["values"]}

    try:
        start()
        locked = subprocess.run([binary, "--config", str(config), "--compact"], capture_output=True)
        assert locked.returncode != 0 and b"locked" in locked.stderr
        assert request(data_port, "/api/v1/query?query=1%2B1")[0] == 401
        for cycle in range(3):
            samples = [(base + cycle * 100 + index, float(cycle * 100 + index)) for index in range(100)]
            status, body = request(data_port, "/api/v1/write", token, samples)
            assert status == 204, (status, body)
            acknowledged.update(samples)
            if cycle == 0 and not disk_full:
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if json.loads((path / "manifest.json").read_text())["through_sequence"] >= 1:
                        break
                    time.sleep(0.02)
                else:
                    raise AssertionError("maintenance did not checkpoint acknowledged samples")
            process.send_signal(signal.SIGKILL)
            assert process.wait(timeout=5) == -signal.SIGKILL
            process = None
            if cycle == 1:
                with (path / "wal.log").open("ab") as wal:
                    wal.write(b"\x01\x02\x03")
                    wal.flush()
                    os.fsync(wal.fileno())
            start()
            recovered = query()
            assert recovered == acknowledged, "acknowledged samples changed across SIGKILL/recovery"
        if disk_full:
            if checkpoint_failure:
                samples = [(base + 300 + index, float(index)) for index in range(32)]
                assert request(data_port, "/api/v1/write", token, samples)[0] == 204
                acknowledged.update(samples)
            before_manifest = (path / "manifest.json").read_bytes()
            filler = root / "filler"
            with filler.open("wb", buffering=0) as output:
                try:
                    while True:
                        output.write(b"x" * 4_096)
                        output.flush()
                        os.fsync(output.fileno())
                except OSError as error:
                    assert error.errno == 28, error
            if checkpoint_failure:
                assert process.wait(timeout=6) != 0, "failed checkpoint was not surfaced by the service"
                process = None
                assert (path / "manifest.json").read_bytes() == before_manifest, "failed checkpoint published a replacement manifest"
            else:
                failed = False
                for index in range(100):
                    samples = [(base + 300 + index * 32 + offset, float(index * 32 + offset)) for offset in range(32)]
                    status, _ = request(data_port, "/api/v1/write", token, samples)
                    if status == 204:
                        acknowledged.update(samples)
                    else:
                        assert status == 503, status
                        failed = True
                        break
                assert failed, "full filesystem never rejected a durable write"
                assert request(admin_port, "/readyz")[0] == 503
            filler.unlink()
            if process is not None:
                process.send_signal(signal.SIGKILL)
                process.wait(timeout=5)
                process = None
            start()
            recovered = query()
            assert all(recovered.get(timestamp) == value for timestamp, value in acknowledged.items()), "ENOSPC recovery lost acknowledged samples"
        process.send_signal(signal.SIGTERM)
        assert process.wait(timeout=5) == 0
        process = None
        compacted = subprocess.run([binary, "--config", str(config), "--compact"], capture_output=True, check=True)
        compacted = json.loads(compacted.stdout)
        assert compacted["status"] == "compacted" and compacted["points"] >= len(acknowledged)
        start()
        recovered = query()
        assert all(recovered.get(timestamp) == value for timestamp, value in acknowledged.items()), "offline compaction lost acknowledged samples"
        process.send_signal(signal.SIGTERM)
        assert process.wait(timeout=5) == 0
        process = None
        assert token not in log.read_text(), "raw credential leaked to logs"
        print(json.dumps({"service": "artemis-metrics", "sigkill_cycles": 3, "acknowledged_samples": len(acknowledged), "torn_tail_recovered": True, "enospc_verified": disk_full, "checkpoint_failure_verified": checkpoint_failure}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="artemis-metrics-") as directory:
        run(binary, Path(directory))
    enospc_root = os.environ.get("ARTEMIS_ENOSPC_ROOT")
    if enospc_root:
        with tempfile.TemporaryDirectory(prefix="artemis-enospc-", dir=enospc_root) as directory:
            run(binary, Path(directory), disk_full=True)
        with tempfile.TemporaryDirectory(prefix="artemis-checkpoint-enospc-", dir=enospc_root) as directory:
            run(binary, Path(directory), disk_full=True, checkpoint_failure=True)


if __name__ == "__main__":
    main()
