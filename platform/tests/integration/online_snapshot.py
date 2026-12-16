#!/usr/bin/env python3
"""Online snapshots under load: each store keeps taking writes while an
administrator asks for a snapshot (`POST /snapshots` on the admin port). The
snapshot, verified and restored with scripts/artemis_backup.py into a fresh
data directory, must hold every write acknowledged before the request and,
of the writes racing it, an unbroken prefix: never a later write without the
earlier ones, never a torn record. Metrics runs twice, journal and TSDB."""

import hashlib
import http.client
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
import time
import struct
from urllib.parse import urlencode

from logs_smoke import call, snappy_literal
from metrics_smoke import field, port, ready, request as metrics, varint
from profiles_smoke import cpu_profile, list_profiles, upload
from traces_smoke import make_trace, request as traces

ROOT = Path(__file__).resolve().parents[2]
CASES = (("metrics", "journal"), ("metrics", "tsdb"), ("logs", None), ("traces", None), ("profiles", None))


def load(kind, data, token, now):
    """`write(i)` stores record i; `present()` answers which are stored."""
    if kind == "metrics":
        start = now // 1_000_000

        def write(index):
            body = metrics_named(data, token, "snapshot_load", start + index, float(index))
            assert body == (204, b""), body

        def present():
            query = urlencode({"query": "snapshot_load[1h]", "time": f"{start // 1000 + 1800}"})
            status, body = metrics(data, "/api/v1/query?" + query, token)
            assert status == 200, (status, body)
            rows = json.loads(body)["data"]["result"]
            return [int(float(value)) for row in rows for _, value in row["values"]]
    elif kind == "logs":
        def write(index):
            body = json.dumps({"streams": [{"stream": {"app": "load"},
                                            "values": [[str(now + index), f"load {index}"]]}]}).encode()
            status, answer = call(data, "/loki/api/v1/push", token, body, {"Content-Type": "application/json"})
            assert (status, answer) == (204, b""), (status, answer)

        def present():
            query = urlencode({"query": '{app="load"}', "start": now, "end": now + 10**9,
                               "direction": "forward", "limit": 5000})
            status, body = call(data, "/loki/api/v1/query_range?" + query, token)
            assert status == 200, (status, body)
            return [int(line.split()[1]) for row in json.loads(body)["data"]["result"]
                    for _, line in row["values"]]
    elif kind == "traces":
        written = []

        def write(index):
            trace_id, payload = make_trace(10_000 + index, now + index * 1_000)
            status, body = traces(data, "/v1/traces", token, payload)
            assert (status, body) == (200, b""), (status, body)
            written.append(trace_id)

        def present():
            found = []
            for index, trace_id in enumerate(list(written)):
                status, _ = traces(data, "/api/traces/" + trace_id, token)
                assert status in (200, 404), status
                if status == 200:
                    found.append(index)
            return found
    else:
        written = []

        def write(index):
            status, body = upload(data, token, cpu_profile(now + index, 1_000 + index))
            assert status == 200 and json.loads(body) == {"inserted": 1}, (status, body)
            written.append(index)

        def present():
            # A listing holds 100 profiles by default: read in windows of 100 ns,
            # one profile per nanosecond.
            found = []
            for start in range(0, len(written) + 100, 100):
                rows = list_profiles(data, token, now + start, now + start + 100)
                found.extend(int(row["time_nanos"]) - now for row in rows)
            return sorted(found)
    return write, present


def metrics_named(data, token, name, millis, value):
    label = field(1, b"__name__") + field(2, name.encode())
    sample = b"\x09" + struct.pack("<d", value) + b"\x10" + varint(millis)
    series = field(1, label) + field(2, sample)
    raw = field(1, series)
    connection = http.client.HTTPConnection("127.0.0.1", data, timeout=5)
    try:
        connection.request("POST", "/api/v1/write", body=snappy_literal(raw), headers={
            "Authorization": "Bearer " + token, "Content-Type": "application/x-protobuf",
            "Content-Encoding": "snappy", "X-Prometheus-Remote-Write-Version": "0.1.0"})
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def admin(number, method, path, token=None):
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=120)
    headers = {"Authorization": "Bearer " + token} if token else {}
    try:
        connection.request(method, path, headers=headers)
        response = connection.getresponse()
        return response.status, json.loads(response.read() or b"null")
    finally:
        connection.close()


def run(kind, storage, binary, root):
    ports = set()
    while len(ports) < 3:
        ports.add(port())
    data_port, admin_port, grpc_port = sorted(ports)
    token = secrets.token_urlsafe(32)
    admin_token = secrets.token_urlsafe(32)
    source = root / "source"
    restored = root / "restored"
    config = root / "service.toml"
    log = root / "service.log"
    grpc = f'grpc_bind = "127.0.0.1:{grpc_port}"\n' if kind in ("logs", "traces") else ""
    tsdb = '[limits]\nstorage = "tsdb"\n' if storage == "tsdb" else ""
    process = None

    def configuration(directory):
        config.write_text(f'''bind = "127.0.0.1:{data_port}"
admin_bind = "127.0.0.1:{admin_port}"
data_dir = {json.dumps(str(directory))}
maintenance_interval_secs = 3600
admin_token_sha256 = "{hashlib.sha256(admin_token.encode()).hexdigest()}"
{grpc}[[credentials]]
tenant = "validation"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
{tsdb}''')

    def start():
        nonlocal process
        with log.open("ab") as output:
            process = subprocess.Popen([binary, "--config", str(config)], stdout=output, stderr=output)
        ready(process, admin_port)

    def stop():
        nonlocal process
        process.terminate()
        assert process.wait(timeout=20) == 0, log.read_text()[-4000:]
        process = None

    def script(*args, success=True):
        result = subprocess.run([sys.executable, ROOT / "scripts/artemis_backup.py", *map(str, args)],
                                capture_output=True, text=True, timeout=120)
        assert (result.returncode == 0) == success, (result.stdout, result.stderr)
        return json.loads(result.stdout) if success else result.stderr

    write, present = load(kind, data_port, token, time.time_ns())
    acknowledged = 0
    stop_writing = threading.Event()
    failure = []

    def writer():
        nonlocal acknowledged
        try:
            while not stop_writing.is_set():
                write(acknowledged)
                acknowledged += 1
        except Exception as error:  # surfaced after the join
            failure.append(error)

    try:
        configuration(source)
        start()
        for index in range(50):
            write(index)
        acknowledged = 50
        assert admin(admin_port, "POST", "/snapshots")[0] == 403
        thread = threading.Thread(target=writer)
        thread.start()
        time.sleep(0.3)
        before = acknowledged
        status, answer = admin(admin_port, "POST", "/snapshots", admin_token)
        time.sleep(0.3)
        stop_writing.set()
        thread.join(timeout=30)
        assert not failure, failure
        assert status == 200, answer
        manifest = answer["data"]
        assert manifest["kind"] == kind
        listed = admin(admin_port, "GET", "/snapshots")[1]["data"]
        assert [entry["name"] for entry in listed] == [manifest["name"]]
        total = acknowledged
        live = present()
        assert live == list(range(total)), (len(live), total)
        stop()

        snapshot = source / "snapshots" / manifest["name"]
        verified = script("snapshot-verify", snapshot, "--kind", kind)
        assert verified["files"] == len(manifest["files"])
        wrong = next(other for other in ("logs", "metrics", "profiles", "traces") if other != kind)
        assert "kind differs" in script("snapshot-verify", snapshot, "--kind", wrong, success=False)
        script("snapshot-restore", snapshot, restored, "--kind", kind)
        assert not (restored / "snapshot.json").exists()
        assert (restored.stat().st_mode & 0o077) == 0
        configuration(restored)
        start()
        found = present()
        stop()
        assert found == list(range(len(found))), "the snapshot holds a write without an earlier one"
        assert before <= len(found) <= total, (before, len(found), total)

        # A changed byte or an extra file fails verification.
        biggest = max(manifest["files"], key=lambda entry: entry["bytes"])
        target = snapshot / biggest["path"]
        contents = bytearray(target.read_bytes())
        contents[-1] ^= 1
        target.write_bytes(bytes(contents))
        assert "checksum differs" in script("snapshot-verify", snapshot, success=False)
        contents[-1] ^= 1
        target.write_bytes(bytes(contents))
        (snapshot / "stray").write_bytes(b"x")
        assert "differ" in script("snapshot-verify", snapshot, success=False)
        (snapshot / "stray").unlink()
        script("snapshot-verify", snapshot)

        print(json.dumps({"kind": kind, "storage": storage, "files": len(manifest["files"]),
                          "acknowledged_before_request": before, "restored": len(found),
                          "written_in_total": total, "prefix_consistent": True,
                          "tamper_and_stray_rejected": True}))
    finally:
        stop_writing.set()
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=10)


if __name__ == "__main__":
    binaries = Path(sys.argv[1]).resolve()
    for kind, storage in CASES:
        with tempfile.TemporaryDirectory(prefix=f"artemis-snapshot-{kind}-") as temporary:
            run(kind, storage, str(binaries / f"artemis-{kind}"), Path(temporary))
