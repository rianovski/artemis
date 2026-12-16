#!/usr/bin/env python3
"""Verify file collection, rotation and structured OTLP through the TLS gateway."""

from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

from logs_smoke import call
from metrics_smoke import port, ready

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "kubernetes"))
from fixtures import certs


def run(binaries, root, cri_fixture=None):
    ports = set()
    while len(ports) < 5:
        ports.add(port())
    agent_port, gateway_port, gateway_admin, backend_port, backend_admin = sorted(ports)
    client, writer, reader = (secrets.token_urlsafe(32) for _ in range(3))

    def verifier(value):
        return hashlib.sha256(value.encode()).hexdigest()

    certs(root, "localhost")
    source = root / "application.log"
    history = root / "history.log"
    source.write_text('{"message":"before start"}\nold partial')
    history.write_text('{"message":"backfill"}\n')
    begin = time.time_ns()
    cri_config = ""
    cri_expected = []
    line_limit = 256
    batch_records = 16
    if cri_fixture:
        cri_path = root / "containerd.log"
        cri_path.write_bytes(cri_fixture.read_bytes())
        frame_lines = [line.split(" ", 3) for line in cri_path.read_text().splitlines()]
        assert len(frame_lines) == 4
        stdout = [frame for frame in frame_lines if frame[1] == "stdout"]
        stderr = [frame for frame in frame_lines if frame[1] == "stderr"]
        assert [frame[2] for frame in stdout] == ["F", "P", "F"]
        assert [frame[2] for frame in stderr] == ["F"]

        def timestamp(value):
            whole, fraction = value.removesuffix("Z").split(".")
            return int(datetime.fromisoformat(whole + "+00:00").timestamp()) * 10**9 + int(fraction.ljust(9, "0"))

        cri_expected = sorted([
            (timestamp(stdout[0][0]), "stdout", "short-stdout"),
            (timestamp(stdout[1][0]), "stdout", "long-start-" + "x" * 17000 + "-end"),
            (timestamp(stderr[0][0]), "stderr", "short-stderr"),
        ])
        begin = min(begin, cri_expected[0][0] - 1)
        line_limit, batch_records = 32768, 8
        cri_config = f'''
[[logs.file]]
path = {json.dumps(str(cri_path))}
name = "containerd"
format = "cri"
from_beginning = true
'''
    (root / "logs.toml").write_text(f'''bind = "127.0.0.1:{backend_port}"
admin_bind = "127.0.0.1:{backend_admin}"
data_dir = {json.dumps(str(root / "data"))}

[otlp]
indexed_resource_attributes = ["service.name"]

[[credentials]]
tenant = "validation"
token_sha256 = "{verifier(writer)}"
access = "write"

[[credentials]]
tenant = "validation"
token_sha256 = "{verifier(reader)}"
access = "read"
''')
    (root / "gateway.toml").write_text(f'''bind = "127.0.0.1:{gateway_port}"
admin_bind = "127.0.0.1:{gateway_admin}"

[tls]
cert_file = {json.dumps(str(root / "tls.crt"))}
key_file = {json.dumps(str(root / "tls.key"))}

[[tenants]]
id = "validation"
token_sha256 = "{verifier(client)}"
upstream_token_env = "ARTEMIS_TEST_LOG_WRITER"

[tenants.routes]
"/v1/logs" = "http://127.0.0.1:{backend_port}/v1/logs"
''')
    (root / "agent.toml").write_text(f'''[server]
bind = "127.0.0.1:{agent_port}"

[logs]
exporter_url = "https://localhost:{gateway_port}/v1/logs"
exporter_token_env = "ARTEMIS_TEST_LOG_CLIENT"
exporter_ca_file = {json.dumps(str(root / "ca.crt"))}

[logs.limits]
max_line_bytes = {line_limit}
batch_records = {batch_records}
poll_interval_ms = 100

[[logs.file]]
path = {json.dumps(str(source))}
name = "application"
format = "json"
exclude = "skip"
json_attributes = ["level", "count"]

[[logs.file]]
path = {json.dumps(str(history))}
name = "history"
format = "json"
from_beginning = true
{cri_config}
''')
    processes = []

    def append(text):
        with source.open("a") as output:
            output.write(text)

    def verify(messages, name="application", raw=False):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            assert all(process.poll() is None for process, _ in processes)
            query = urlencode({"query": '{service_name="' + name + '"}', "start": begin,
                               "end": time.time_ns(), "direction": "forward"})
            status, body = call(backend_port, "/loki/api/v1/query_range?" + query, reader,
                                headers={"X-Loki-Response-Encoding-Flags": "categorize-labels"})
            assert status == 200, (status, body)
            rows = [entry for row in json.loads(body)["data"]["result"] for entry in row["values"]]
            seen = [row[1] if raw else json.loads(row[1])["message"] for row in rows]
            if seen == messages:
                return rows
            assert seen == messages[:len(seen)], seen
            time.sleep(0.04)
        raise AssertionError(f"timed out waiting for {messages}")

    try:
        for service, admin, environment in (
            ("logs", backend_admin, {}),
            ("gateway", gateway_admin, {"ARTEMIS_TEST_LOG_WRITER": writer}),
            ("agent", agent_port, {"ARTEMIS_TEST_LOG_CLIENT": client}),
        ):
            log = root / f"{service}.log"
            with log.open("wb") as output:
                process = subprocess.Popen(
                    [binaries / f"artemis-{service}", "--config", root / f"{service}.toml"],
                    stdout=output, stderr=output, env=os.environ | environment,
                )
            processes.append((process, log))
            ready(process, admin)
        verify(["backfill"], "history")
        if cri_fixture:
            rows = verify([body for _, _, body in cri_expected], "containerd", raw=True)
            assert [(int(row[0]), row[2]["structuredMetadata"]["log_iostream"], row[1])
                    for row in rows] == cri_expected
        append(' suffix\n{"message":"appended","level":"info","count":3}\n'
               '{"message":"skip"}\ninvalid-json\n' + "x" * (line_limit + 2048) + '\n{"message":"par')
        rows = verify(["appended"])
        assert rows[0][2]["structuredMetadata"]["json_level"] == "info", rows
        assert rows[0][2]["structuredMetadata"]["json_count"] == "3", rows
        append('tial"}\n')
        verify(["appended", "partial"])
        source.rename(root / "application.log.1")
        source.write_text('{"message":"rotated"}\n')
        verify(["appended", "partial", "rotated"])
        source.write_text("")
        time.sleep(0.4)
        append('{"message":"truncated"}\n')
        verify(["appended", "partial", "rotated", "truncated"])
        expected_count = 5 + len(cri_expected)
        for _ in range(40):
            status, body = call(agent_port, "/logs/metrics")
            assert status == 200
            metrics = dict(line.split() for line in body.decode().splitlines())
            if int(metrics["artemis_log_exported_records_total"]) == expected_count:
                break
            time.sleep(0.05)
        else:
            raise AssertionError(f"export metrics did not reach {expected_count}")
        assert metrics["artemis_log_filtered_records_total"] == "1", metrics
        assert int(metrics["artemis_log_invalid_records_total"]) >= 2, metrics
        assert metrics["artemis_log_export_dropped_records_total"] == "0", metrics
        source.unlink()
        os.mkfifo(source)
        for _ in range(40):
            if call(agent_port, "/readyz")[0] == 503:
                break
            time.sleep(0.05)
        else:
            raise AssertionError("non-regular file was not rejected")
        processes[-1][0].terminate()
        assert processes[-1][0].wait(timeout=15) == 0
        print(json.dumps({"exported_records": expected_count, "cri_records": len(cri_expected),
                          "tls_gateway": True, "structured_attributes": True,
                          "tail_from_end": True, "from_beginning": True, "rotation": True,
                          "truncate": True, "non_regular_source_rejected": True, "clean_stop": True}))
    except Exception:
        for _, log in processes:
            print(log.read_text(), file=sys.stderr)
        raise
    finally:
        for process, _ in reversed(processes):
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-file-logs-") as directory:
        run(Path(sys.argv[1]).resolve(), Path(directory), Path(sys.argv[2]) if len(sys.argv) > 2 else None)
