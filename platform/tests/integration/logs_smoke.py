#!/usr/bin/env python3
"""Exercise the log server over HTTP and verify durable replay after SIGKILL."""

import gzip
import errno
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
from urllib.parse import urlencode

from metrics_smoke import field, port, varint


def call(number, path, token=None, body=None, headers=None):
    options = dict(headers or {})
    if token:
        options["Authorization"] = "Bearer " + token
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=5)
    try:
        connection.request("POST" if body is not None else "GET", path, body=body, headers=options)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def snappy_literal(payload):
    length = len(payload) - 1
    width = (length.bit_length() + 7) // 8
    prefix = bytes([length << 2]) if length < 60 else bytes([(59 + width) << 2]) + length.to_bytes(width, "little")
    return varint(len(payload)) + prefix + payload


def loki_snappy(timestamp, line):
    seconds, nanos = divmod(timestamp, 1_000_000_000)
    stamp = b"\x08" + varint(seconds) + b"\x10" + varint(nanos)
    metadata = field(3, field(1, b"level") + field(2, b"info"))
    entry = field(1, stamp) + field(2, line.encode()) + metadata
    return snappy_literal(field(1, field(1, b'{app="checkout"}') + field(2, entry)))


def otlp(timestamp):
    attribute = field(1, b"service.name") + field(2, field(1, b"checkout-otlp"))
    resource = field(1, field(1, attribute))
    record = (
        b"\x09" + struct.pack("<Q", timestamp) + b"\x10\x09" + field(3, b"INFO")
        + field(5, field(1, b"checkout from OTLP"))
        + field(9, bytes([0xA5]) * 16) + field(10, bytes([0xB6]) * 8)
    )
    return field(1, resource + field(2, field(2, record)))


def run(binary, root, fault=None):
    ports = set()
    while len(ports) < 3:
        ports.add(port())
    data, grpc, admin = sorted(ports)
    tokens = {tenant: secrets.token_urlsafe(32) for tenant in ("alpha", "beta")}
    configuration = root / "logs.toml"
    configuration.write_text(f'''bind = "127.0.0.1:{data}"
grpc_bind = "127.0.0.1:{grpc}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / 'data'))}
maintenance_interval_secs = {2 if fault == "checkpoint" else 3600}
'''+ "".join(f'''
[[credentials]]
tenant = "{tenant}"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''' for tenant, token in tokens.items()))
    configuration.chmod(0o600)
    args = [binary, "--config", str(configuration)]
    assert subprocess.run(args + ["--check-config"], capture_output=True, check=True).stdout.strip() == b"configuration valid"
    process = None
    log = root / "server.log"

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
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.02)
        raise AssertionError("logs startup timeout")

    def stop(kill):
        nonlocal process
        process.send_signal(signal.SIGKILL if kill else signal.SIGTERM)
        assert process.wait(timeout=6) == (-signal.SIGKILL if kill else 0), log.read_text()
        process = None

    def read(expression, token, start_ns, end_ns):
        query = urlencode({"query": expression, "start": start_ns, "end": end_ns, "direction": "forward"})
        status, body = call(data, "/loki/api/v1/query_range?" + query, token, headers={
            "X-Loki-Response-Encoding-Flags": "categorize-labels",
        })
        assert status == 200, (status, body)
        result = json.loads(body)["data"]
        assert result["encodingFlags"] == ["categorize-labels"]
        return result["result"]

    now = time.time_ns() - 1_000_000
    try:
        start()
        body = json.dumps({"streams": [{"stream": {"app": "checkout"}, "values": [
            [str(now), "alpha json", {"level": "info"}],
            [str(now), "alpha duplicate"],
            [str(now), "alpha duplicate"],
        ]}]}).encode()
        assert call(data, "/loki/api/v1/push", tokens["alpha"], gzip.compress(body), {
            "Content-Type": "application/json", "Content-Encoding": "gzip",
        })[0] == 204
        assert call(data, "/loki/api/v1/push", tokens["beta"], loki_snappy(now + 1, "beta snappy"), {
            "Content-Type": "application/x-protobuf",
        })[0] == 204
        assert call(data, "/otlp/v1/logs", tokens["alpha"], otlp(now + 2), {
            "Content-Type": "application/x-protobuf",
        }) == (200, b"")
        assert call(data, "/loki/api/v1/labels")[0] == 401
        assert call(data, "/loki/api/v1/labels", tokens["alpha"], headers={"X-Scope-OrgID": "beta"})[0] == 403
        assert call(data, "/loki/api/v1/push", tokens["alpha"], b"x" * (16 * 1_048_576 + 1), {
            "Content-Type": "application/json",
        })[0] == 413

        def verify():
            alpha = read('{app="checkout"}', tokens["alpha"], now, now + 10)
            assert alpha[0]["values"] == [
                [str(now), "alpha json", {"structuredMetadata": {"level": "info"}}],
                [str(now), "alpha duplicate", {}],
                [str(now), "alpha duplicate", {}],
            ], alpha
            beta = read('{app="checkout"}', tokens["beta"], now, now + 10)
            assert beta[0]["values"] == [[str(now + 1), "beta snappy", {"structuredMetadata": {"level": "info"}}]], beta
            correlated = read('{service_name="checkout-otlp"} | severity_text="INFO" | trace_id="' + "a5" * 16 + '"',
                              tokens["alpha"], now, now + 10)
            entry = correlated[0]["values"][0]
            assert entry[:2] == [str(now + 2), "checkout from OTLP"]
            assert entry[2]["structuredMetadata"]["span_id"] == "b6" * 8
            assert read('{service_name="checkout-otlp"}', tokens["beta"], now, now + 10) == []
            status, body = call(data, "/loki/api/v1/label/app/values", tokens["alpha"])
            assert status == 200 and json.loads(body)["data"] == ["checkout"]
            for expression in (
                "up offset + 1e999", "up OFFSET 1e999", "up[1e999]",
                "(" * 33 + "vector(1)" + ")" * 33,
                "vector(1)" + "+1" * 200,
            ):
                status, _ = call(data, "/loki/api/v1/query?" + urlencode({"query": expression}), tokens["alpha"])
                assert status == 400, (expression, status)
                assert call(admin, "/readyz")[0] == 200
                status, body = call(data, "/loki/api/v1/query?" + urlencode({"query": "vector(1)"}), tokens["beta"])
                assert status == 200 and json.loads(body)["data"]["result"][0]["value"][1] == "1", body
            status, body = call(data, "/loki/api/v1/query?" + urlencode({"query": "vector(1)+vector(2)*vector(3)", "time": "1000000000"}), tokens["alpha"])
            assert status == 200 and json.loads(body)["data"]["result"] == [{"metric": {}, "value": [1000000000.0, "7"]}], (status, body)

        verify()
        stop(kill=True)
        with (root / "data" / "wal.log").open("ab") as journal:
            journal.write(b"\x01\x02\x03")
        start()
        verify()
        accepted_under_pressure = []
        if fault:
            manifest = root / "data" / "manifest.json"
            previous = manifest.read_bytes()
            filler = root / "filler"
            with filler.open("wb", buffering=0) as output:
                while True:
                    try:
                        output.write(b"x" * 4096)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                        break
            if fault == "checkpoint":
                assert process.wait(timeout=8) != 0, "checkpoint ENOSPC did not surface"
                process = None
                assert manifest.read_bytes() == previous, "failed checkpoint published a manifest"
            else:
                for offset in range(64):
                    timestamp = now + 100 + offset
                    line = f"disk-pressure-{offset} " + "x" * 4096
                    payload = json.dumps({"streams": [{"stream": {"app": "diskfill"}, "values": [
                        [str(timestamp), line],
                    ]}]}).encode()
                    status, _ = call(data, "/loki/api/v1/push", tokens["alpha"], payload, {
                        "Content-Type": "application/json",
                    })
                    if status == 503:
                        break
                    assert status == 204, status
                    accepted_under_pressure.append([str(timestamp), line, {}])
                else:
                    raise AssertionError("disk-full append did not fail")
                assert call(admin, "/readyz")[0] == 503
                stop(kill=True)
            filler.unlink()
            start()
            verify()
            recovered = read('{app="diskfill"}', tokens["alpha"], now, now + 200)
            if accepted_under_pressure:
                assert recovered[0]["values"] == accepted_under_pressure
            else:
                assert recovered == []
        stop(kill=False)
        compacted = subprocess.run(args + ["--compact"], capture_output=True, check=True)
        assert json.loads(compacted.stdout)["status"] == "compacted"
        start()
        verify()
        stop(kill=False)
        assert all(token not in log.read_text() for token in tokens.values())
        print(json.dumps({
            "recovered_events": 5 + len(accepted_under_pressure), "tenants": 2, "enospc": fault,
            "loki_json_gzip": True, "loki_snappy_protobuf": True,
            "otlp_http": True, "correlation_filter": True, "offline_compaction": True, "torn_tail": True,
        }))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=6)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory(prefix="artemis-logs-smoke-") as directory:
        run(binary, Path(directory))
    if root := os.environ.get("ARTEMIS_ENOSPC_ROOT"):
        info = os.statvfs(root)
        assert os.path.ismount(root) and info.f_blocks * info.f_frsize <= 16 * 1024 * 1024
        for fault in ("append", "checkpoint"):
            with tempfile.TemporaryDirectory(prefix="artemis-logs-enospc-", dir=root) as directory:
                run(binary, Path(directory), fault)


if __name__ == "__main__":
    main()
