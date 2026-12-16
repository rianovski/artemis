#!/usr/bin/env python3
"""Verify log recovery across replacement of a restricted runtime container."""

import hashlib
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time
from urllib.parse import urlencode

from logs_smoke import call
from metrics_runtime import docker


def main():
    image = sys.argv[1] if len(sys.argv) > 1 else "artemis-logs:phase6"
    name = "artemis-logs-validation-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    scratch = Path(__file__).resolve().parents[2] / "artifacts"
    scratch.mkdir(exist_ok=True)
    docker("volume", "create", volume)
    try:
        with tempfile.TemporaryDirectory(prefix="logs-runtime-", dir=scratch) as directory:
            config = Path(directory) / "logs.toml"
            config.write_text(f'''bind = "0.0.0.0:9013"
allow_remote_ingress = true
data_dir = "/var/lib/artemis/logs"
maintenance_interval_secs = 3600
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier}"
access = "read_write"
''')
            config.chmod(0o644)

            def start():
                docker("run", "-d", "--name", name, "--read-only", "--cap-drop=ALL",
                       "--security-opt=no-new-privileges:true", "--cpus=1", "--memory=256m", "--pids-limit=64",
                       "-p", "127.0.0.1::9013", "--mount", f"type=bind,src={config},dst=/etc/artemis/logs.toml,readonly",
                       "--mount", f"type=volume,src={volume},dst=/var/lib/artemis", image)
                number = int(docker("port", name, "9013/tcp").stdout.strip().rsplit(":", 1)[1])
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    state = json.loads(docker("inspect", name).stdout)[0]
                    assert state["State"]["Running"], docker("logs", name).stdout
                    try:
                        if call(number, "/loki/api/v1/labels", token)[0] == 200:
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                else:
                    raise AssertionError("logs runtime did not become ready")
                assert state["Config"]["User"] == "65532:65532"
                assert state["HostConfig"]["ReadonlyRootfs"] and state["HostConfig"]["CapDrop"] == ["ALL"]
                assert "no-new-privileges:true" in state["HostConfig"]["SecurityOpt"]
                return number, state["Image"]

            number, image_id = start()
            timestamp = time.time_ns()
            expected = [str(timestamp), "persisted runtime event", {"source": "volume"}]
            payload = json.dumps({"streams": [{"stream": {"app": "validation"}, "values": [expected]}]}).encode()
            assert call(number, "/loki/api/v1/push", token, payload, {"Content-Type": "application/json"})[0] == 204
            docker("kill", "--signal=KILL", name)
            assert json.loads(docker("inspect", name).stdout)[0]["State"]["ExitCode"] == 137
            docker("rm", name)
            number, restarted = start()
            assert restarted == image_id
            params = urlencode({"query": '{app="validation"}', "start": timestamp, "end": timestamp + 1})
            status, body = call(number, "/loki/api/v1/query_range?" + params, token, headers={
                "X-Loki-Response-Encoding-Flags": "categorize-labels",
            })
            assert status == 200, (status, body)
            result = json.loads(body)["data"]
            assert result["encodingFlags"] == ["categorize-labels"]
            assert result["result"] == [{"stream": {"app": "validation"}, "values": [
                [str(timestamp), "persisted runtime event", {"structuredMetadata": {"source": "volume"}}],
            ]}]
            assert token not in docker("logs", name).stdout
            docker("stop", "--time=5", name)
            assert json.loads(docker("inspect", name).stdout)[0]["State"]["ExitCode"] == 0
            print(json.dumps({"image_id": image_id, "uid": "65532:65532", "read_only_root": True,
                              "capabilities": [], "volume_sigkill_recovered_events": 1, "clean_stop": True}))
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


if __name__ == "__main__":
    main()
