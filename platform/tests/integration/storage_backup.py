#!/usr/bin/env python3
"""Restore snapshot and WAL data through each backend's normal HTTP API."""

import gzip
import hashlib
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

from logs_smoke import call
from metrics_smoke import port, ready, request as metrics
from profiles_smoke import cpu_profile, recovered_profile, upload
from traces_smoke import make_trace, request as traces

ROOT = Path(__file__).resolve().parents[2]
KINDS = ("metrics", "traces", "logs", "profiles")


def fixture(kind, data, token, now):
    if kind == "metrics":
        start = now // 1_000_000

        def write(index):
            status, body = metrics(data, "/api/v1/write", token, [(start + index, float(index + 1))])
            assert (status, body) == (204, b""), (status, body)

        def read():
            query = urlencode({"query": "crash_probe[5s]", "time": f"{start // 1000 + 2}.000"})
            status, body = metrics(data, "/api/v1/query?" + query, token)
            assert status == 200, (status, body)
            rows = json.loads(body)["data"]["result"]
            values = [(round(timestamp * 1000), float(value)) for row in rows for timestamp, value in row["values"]]
            assert values == [(start, 1.0), (start + 1, 2.0)], rows
            return rows
    elif kind == "traces":
        records = [make_trace(index, now + index * 10_000) for index in (1, 2)]

        def write(index):
            status, body = traces(data, "/v1/traces", token, records[index][1])
            assert (status, body) == (200, b""), (status, body)

        def read():
            output = []
            for index, (trace_id, _) in enumerate(records, 1):
                status, body = traces(data, "/api/traces/" + trace_id, token)
                assert status == 200, (status, body)
                trace = json.loads(body)
                names = sorted(span["name"] for batch in trace["batches"]
                               for scope in batch["scopeSpans"] for span in scope["spans"])
                assert names == [f"durable-{index}-{span}" for span in range(1, 5)], names
                output.append(trace)
            return output
    elif kind == "logs":
        values = [[str(now + index), f"backup event {index}", {"record": str(index)}] for index in range(2)]

        def write(index):
            body = json.dumps({"streams": [{"stream": {"app": "restore"}, "values": [values[index]]}]}).encode()
            status, body = call(data, "/loki/api/v1/push", token, gzip.compress(body),
                                {"Content-Type": "application/json", "Content-Encoding": "gzip"})
            assert (status, body) == (204, b""), (status, body)

        def read():
            query = urlencode({"query": '{app="restore"}', "start": now, "end": now + 2,
                               "direction": "forward"})
            status, body = call(data, "/loki/api/v1/query_range?" + query, token,
                                headers={"X-Loki-Response-Encoding-Flags": "categorize-labels"})
            assert status == 200, (status, body)
            rows = json.loads(body)["data"]["result"]
            assert rows == [{"stream": {"app": "restore"}, "values": [
                [stamp, line, {"structuredMetadata": metadata}] for stamp, line, metadata in values
            ]}], rows
            return rows
    else:
        records = [cpu_profile(now, 1_000_000, padding=8192), cpu_profile(now + 1, 3_000_000)]

        def write(index):
            status, body = upload(data, token, records[index])
            assert status == 200 and json.loads(body) == {"inserted": 1}, (status, body)

        def read():
            rows = [recovered_profile(data, token, now + index) for index in range(2)]
            assert [raw for _, raw in rows] == records
            return rows
    return write, read


def run(kind, binary, root, storage=None):
    ports = set()
    while len(ports) < 3:
        ports.add(port())
    data_port, admin_port, grpc_port = sorted(ports)
    token = secrets.token_urlsafe(32)
    source = root / "source"
    config = root / "service.toml"
    bundle = root / "backup"
    restored = root / "restored"
    process = None
    log = root / "service.log"
    launch = [binary, "--config", str(config)]
    write, read = fixture(kind, data_port, token, time.time_ns())
    grpc = f'grpc_bind = "127.0.0.1:{grpc_port}"\n' if kind in ("logs", "traces") else ""
    tsdb = '[limits]\nstorage = "tsdb"\n' if storage == "tsdb" else ""

    def configuration(directory):
        config.write_text(f'''bind = "127.0.0.1:{data_port}"
admin_bind = "127.0.0.1:{admin_port}"
data_dir = {json.dumps(str(directory))}
maintenance_interval_secs = 3600
{grpc}[[credentials]]
tenant = "validation"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
{tsdb}''')

    def start():
        nonlocal process
        with log.open("ab") as output:
            process = subprocess.Popen(launch, stdout=output, stderr=output)
        ready(process, admin_port)

    def stop():
        nonlocal process
        process.terminate()
        assert process.wait(timeout=10) == 0, log.read_text()
        process = None

    def command(*args, success=True):
        result = subprocess.run([sys.executable, ROOT / "scripts/artemis_backup.py", *args],
                                capture_output=True, text=True, timeout=20)
        assert (result.returncode == 0) == success, (result.stdout, result.stderr)
        return json.loads(result.stdout) if success else result.stderr

    try:
        configuration(source)
        start()
        write(0)
        assert "locked" in command("backup", source, bundle, success=False)
        assert not bundle.exists()
        stop()
        subprocess.run(launch + ["--compact"], capture_output=True, check=True, timeout=10)
        start()
        write(1)
        expected = read()
        stop()
        result = command("backup", source, bundle)
        # A compacted log journal keeps its few records in the WAL (lines are
        # sealed into blocks, not checkpointed into segments); a TSDB keeps its
        # data under tsdb/, which the backup must carry.
        assert result["kind"] == kind and result["files"] >= (2 if kind == "logs" else 3), result
        if storage == "tsdb":
            assert (bundle / "tsdb" / "state.json").exists() and list((bundle / "tsdb" / "wal").iterdir())
        assert (bundle / "wal.log").stat().st_size > 32 or storage == "tsdb"
        assert command("verify", bundle, "--kind", kind)["database_id"] == result["database_id"]
        wrong_kind = next(other for other in KINDS if other != kind)
        assert "kind differs" in command("verify", bundle, "--kind", wrong_kind, success=False)
        source = source.rename(root / "original")
        command("restore", bundle, restored, "--kind", kind)
        assert "already exists" in command("restore", bundle, restored, success=False)
        configuration(restored)
        start()
        assert read() == expected
        stop()
        wal = bundle / "wal.log"
        # A TSDB's journal WAL is a bare header; its data is under tsdb/.
        changed = max((bundle / "tsdb").rglob("*.seg"), key=lambda p: p.stat().st_size) if storage == "tsdb" else wal
        clean = changed.read_bytes()
        changed.write_bytes(clean[:-1] + bytes([clean[-1] ^ 1]))
        rejected = root / "corrupt-restore"
        assert "checksum differs" in command("restore", bundle, rejected, success=False)
        assert not rejected.exists()
        changed.write_bytes(clean)
        if storage == "tsdb":
            (bundle / "tsdb" / "stray").write_bytes(b"x")
            assert "differs" in command("verify", bundle, success=False)
            (bundle / "tsdb" / "stray").unlink()
        wal.unlink()
        wal.symlink_to(source / "wal.log")
        assert command("verify", bundle, success=False)
        print(json.dumps({"kind": kind, "storage": storage, "snapshot_and_wal_records": 2, "active_lock_rejected": True,
                          "wrong_kind_rejected": True, "destination_collision_rejected": True,
                          "checksum_and_symlink_rejected": True, "verified_live_restore": True}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=10)


if __name__ == "__main__":
    binaries = Path(sys.argv[1]).resolve()
    for kind, storage in [(kind, None) for kind in KINDS] + [("metrics", "tsdb")]:
        with tempfile.TemporaryDirectory(prefix=f"artemis-backup-{kind}-") as temporary:
            run(kind, str(binaries / f"artemis-{kind}"), Path(temporary), storage)
