#!/usr/bin/env python3
"""Check profile ACK, torn WAL replay, checkpoint and disk-full behavior."""

import errno
import gzip
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

from logs_smoke import call
from metrics_smoke import field, port, varint

PATH = "/api/v1/profiles"
TYPE = "process_cpu:cpu:nanoseconds:cpu:nanoseconds"


def cpu_profile(timestamp, value, padding=0):
    kind = b"\x08\x01\x10\x02"
    sample = field(1, b"\x01") + field(2, varint(value))
    line = b"\x08\x01\x10\x17"
    location = b"\x08\x01" + field(4, line)
    function = b"\x08\x01\x10\x03\x20\x04"
    return (
        field(1, kind) + field(2, sample) + field(4, location) + field(5, function)
        + b"".join(field(6, word) for word in (b"", b"cpu", b"nanoseconds", b"worker", b"worker.go"))
        + b"\x48" + varint(timestamp) + field(11, kind) + field(100, b"x" * padding)
    )


def upload(number, token, raw, service="checkout"):
    return call(number, PATH + "?" + urlencode({"service_name": service, "name": "process_cpu"}),
                token, gzip.compress(raw), {"Content-Type": "application/octet-stream"})


def list_profiles(number, token, start, end):
    status, body = call(number, PATH + "?" + urlencode({"start_ns": start, "end_ns": end}), token)
    assert status == 200, (status, body)
    return json.loads(body)["profiles"]


def recovered_profile(number, token, timestamp):
    rows = list_profiles(number, token, timestamp, timestamp + 1)
    assert len(rows) == 1, rows
    assert rows[0]["time_nanos"] == str(timestamp)
    status, body = call(number, PATH + "/" + rows[0]["id"], token)
    assert status == 200, (status, body[:200])
    return rows[0]["id"], gzip.decompress(body)


def run(binary, root, fault=None):
    ports = set()
    while len(ports) < 2:
        ports.add(port())
    data, admin = sorted(ports)
    tokens = {tenant: secrets.token_urlsafe(32) for tenant in ("alpha", "beta")}
    directory = root / "data"
    config = root / "profiles.toml"
    config.write_text(f'''bind = "127.0.0.1:{data}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(directory))}
retention_secs = 60
maintenance_interval_secs = {3 if fault == "checkpoint" else 3600}
''' + "".join(f'''
[[credentials]]
tenant = "{tenant}"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''' for tenant, token in tokens.items()))
    config.chmod(0o600)
    args = [binary, "--config", str(config)]
    process = None
    log = root / "profiles.log"

    def start():
        nonlocal process
        with log.open("ab") as output:
            process = subprocess.Popen(args, stdout=output, stderr=output)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            assert process.poll() is None, log.read_text()
            try:
                if call(admin, "/readyz")[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(0.02)
        raise AssertionError("profiles startup timeout")

    def stop(force=False):
        nonlocal process
        process.send_signal(signal.SIGKILL if force else signal.SIGTERM)
        assert process.wait(timeout=8) == (-signal.SIGKILL if force else 0), log.read_text()
        process = None

    now = time.time_ns()
    profiles = {"alpha": (now, cpu_profile(now, 2_000_000)),
                "beta": (now + 1, cpu_profile(now + 1, 3_000_000))}

    def verify():
        for tenant, (timestamp, raw) in profiles.items():
            assert recovered_profile(data, tokens[tenant], timestamp)[1] == raw
        assert list_profiles(data, tokens["alpha"], now + 1, now + 2) == []
        assert list_profiles(data, tokens["beta"], now, now + 1) == []

    try:
        start()
        for tenant, (_, raw) in profiles.items():
            status, body = upload(data, tokens[tenant], raw)
            assert status == 200 and json.loads(body) == {"inserted": 1}, (status, body)
        assert upload(data, tokens["alpha"], cpu_profile(now - 61_000_000_000, 1))[0] == 400
        assert upload(data, tokens["alpha"], cpu_profile(now + 600_000_000_000, 1))[0] == 400
        stop(force=True)
        with (directory / "wal.log").open("ab") as wal:
            wal.write(b"\x01\x02\x03")
        start()
        verify()
        if fault:
            manifest = directory / "manifest.json"
            original = manifest.read_bytes()
            filler = root / "filler"
            with filler.open("wb", buffering=0) as file:
                while True:
                    try:
                        file.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                        break
            if fault == "checkpoint":
                assert process.wait(timeout=8) != 0, "checkpoint ENOSPC did not surface"
                process = None
                assert manifest.read_bytes() == original
            else:
                status, body = upload(data, tokens["alpha"], cpu_profile(now + 2, 1, 65536))
                assert status == 503, (status, body)
                assert call(admin, "/readyz")[0] == 503
                stop(force=True)
            filler.unlink()
            start()
            verify()
            assert list_profiles(data, tokens["alpha"], now + 2, now + 3) == []
        stop()
        compacted = subprocess.run(args + ["--compact"], capture_output=True, check=True)
        assert json.loads(compacted.stdout)["status"] == "compacted"
        start()
        verify()
        stop()
        assert all(token not in log.read_text() for token in tokens.values())
        print(json.dumps({"recovered_profiles": 2, "tenant_isolation": True, "torn_tail": True,
                          "offline_compaction": True, "enospc": fault, "timestamp_bounds": True}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=8)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="profiles-smoke-") as directory:
        run(binary, Path(directory))
    if fault_root := os.environ.get("ARTEMIS_ENOSPC_ROOT"):
        for fault in ("append", "checkpoint"):
            with tempfile.TemporaryDirectory(prefix="profiles-fault-", dir=fault_root) as directory:
                run(binary, Path(directory), fault)


if __name__ == "__main__":
    main()
