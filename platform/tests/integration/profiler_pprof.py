#!/usr/bin/env python3
"""Query CPU and blocked-time profiles captured by real eBPF probes."""

import gzip
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from logs_smoke import call
from metrics_smoke import port, ready
from profiles_smoke import PATH, list_profiles

PROFILER = "/workspace/target/release/artemis-profiler"
BACKEND = "/workspace/target/release/artemis-profiles"


def capture(kind, shared=False):
    blocked = kind == "off_cpu"
    name = "artemis-shared-fixture" if shared else ("artemis-cpu-fixture" if blocked else "artemis-pie-fixture")
    workload = ["/usr/local/bin/" + name, "--threads"] + (["--sleep"] if blocked else [])
    target = subprocess.Popen(workload)
    try:
        time.sleep(0.1)
        args = ["--off-cpu", "--kernel-stacks"] if blocked else ["--frequency", "50"]
        obj = "/offcpu.bpf.o" if blocked else "/cpu.bpf.o"
        result = subprocess.run(
            [PROFILER, "--pprof", "--pid", str(target.pid), "--object", obj,
             "--duration", "2", *args],
            check=True, capture_output=True, timeout=15,
        )
        summary = json.loads(result.stderr)
        assert summary["event"] == "pprof_written", summary
        assert summary["collector_uid"] == 65532 and summary["collector_cap_eff"] == 0
        assert summary["samples"] > 10 and summary["rows"] >= 2, summary
        assert summary["missing_stack_rows"] < summary["rows"], summary
        assert summary["resolved_functions"] > 0, summary
        if blocked:
            assert 1_000_000_000 < summary["sample_nanos"] < 4_500_000_000, summary
        else:
            assert summary["sample_nanos"] == summary["samples"] * 20_000_000, summary
        assert 0 < len(gzip.decompress(result.stdout)) <= 1 << 20
        return result.stdout, summary, target.pid
    finally:
        target.terminate()
        target.wait(timeout=5)


def run(root):
    data, admin = port(), port()
    while data == admin:
        admin = port()
    token = secrets.token_urlsafe(32)
    config = root / "profiles.toml"
    config.write_text(f'''bind = "127.0.0.1:{data}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
maintenance_interval_secs = 3600
[[credentials]]
tenant = "ebpf"
token_sha256 = "{hashlib.sha256(token.encode()).hexdigest()}"
access = "read_write"
''')
    config.chmod(0o600)
    start = time.time_ns() - 1_000_000
    captures = {kind: (kind, capture(kind)) for kind in ("cpu", "off_cpu")}
    captures.update({kind + "_shared": (kind, capture(kind, shared=True)) for kind in ("cpu", "off_cpu")})
    end = time.time_ns() + 1_000_000
    headers = {"Content-Type": "application/json"}

    def upload(kind, body):
        path = PATH + "?" + urlencode({"name": "ebpf_" + kind, "service_name": "fixture"})
        return call(data, path, token, body, {"Content-Type": "application/octet-stream"})

    def query(path, body):
        status, payload = call(data, path, token, json.dumps(body).encode(), headers)
        assert status == 200, (status, payload)
        return json.loads(payload)

    process = subprocess.Popen([BACKEND, "--config", str(config)])
    try:
        ready(process, admin)
        for label, (_, (body, _, _)) in captures.items():
            status, reply = upload(label, body)
            assert status == 200 and json.loads(reply) == {"inserted": 1}, (status, reply)
        process.kill()
        assert process.wait(timeout=5) == -signal.SIGKILL
        process = subprocess.Popen([BACKEND, "--config", str(config)])
        ready(process, admin)
        records = list_profiles(data, token, start, end)
        assert len(records) == len(captures), records

        evidence = {}
        for label, (kind, (body, summary, pid)) in captures.items():
            name = "ebpf_" + label
            profile, = [row for row in records if name in {item["name"] for item in row["types"]}]
            status, raw = call(data, PATH + "/" + profile["id"], token)
            assert status == 200 and gzip.decompress(raw) == gzip.decompress(body)
            status, reply = upload(label, body)
            assert status == 200 and json.loads(reply) == {"inserted": 0}, (status, reply)
            for sample, unit, total in ((kind, "nanoseconds", summary["sample_nanos"]),
                                        ("samples", "count", summary["samples"])):
                type_id = f"{name}:{sample}:{unit}:{kind}:nanoseconds"
                assert type_id in {item["ID"] for item in profile["types"]}, profile["types"]
                result = query(PATH + "/query", {
                    "startNs": str(start), "endNs": str(end), "profileTypeID": type_id,
                })
                assert result["profiles"] == 1 and int(result["total"]) == total, result
                assert sum(int(row["value"]) for row in result["stacks"]) == total
                symbols = ["artemis_cpu_inner" if kind == "cpu" else "artemis_offcpu_wait"]
                if label.endswith("_shared"):
                    symbols = (["artemis_cpu_outer", "artemis_shared_spin"] if kind == "cpu"
                               else ["artemis_offcpu_wait", "artemis_shared_wait"])
                    assert b"/usr/local/lib/libartemis-profile-fixture.so" in gzip.decompress(raw)
                names = {frame.get("name") for row in result["stacks"] for frame in row["frames"]}
                assert all(symbol in names for symbol in symbols), result
                graph = query("/querier.v1.QuerierService/SelectMergeStacktraces", {
                    "start": str(start // 1_000_000), "end": str(end // 1_000_000 + 1),
                    "profileTypeID": type_id,
                })["flamegraph"]
                assert int(graph["total"]) == total and all(symbol in graph["names"] for symbol in symbols), graph
            if output := os.environ.get("ARTEMIS_PPROF_OUTPUT"):
                (Path(output) / f"{label}.pb.gz").write_bytes(body)
            evidence[label] = summary | {"namespace_pid": pid, "profile_id": profile["id"]}
        process.terminate()
        assert process.wait(timeout=8) == 0
        print(json.dumps({
            "captures": evidence, "wal_replay": True, "duplicate_upload": True,
            "native_query_totals": True, "connect_flamegraph_totals": True,
        }))
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=8)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-ebpf-pprof-") as directory:
        run(Path(directory))
