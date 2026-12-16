#!/usr/bin/env python3
"""Verify the hardened traces image with a persistent Docker volume."""

import hashlib
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time

from metrics_runtime import docker
from traces_smoke import make_trace, request


def main():
    image = sys.argv[1] if len(sys.argv) > 1 else "artemis-traces:phase5"
    name = "artemis-traces-validation-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    scratch = Path(__file__).resolve().parents[2] / "artifacts"
    scratch.mkdir(exist_ok=True)
    docker("volume", "create", volume)
    try:
        with tempfile.TemporaryDirectory(prefix="traces-runtime-", dir=scratch) as directory:
            config = Path(directory) / "traces.toml"
            config.write_text(f'''bind = "0.0.0.0:9011"
allow_remote_ingress = true
data_dir = "/var/lib/artemis/traces"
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
                       "-p", "127.0.0.1::9011", "--mount", f"type=bind,src={config},dst=/etc/artemis/traces.toml,readonly",
                       "--mount", f"type=volume,src={volume},dst=/var/lib/artemis", image)
                port = int(docker("port", name, "9011/tcp").stdout.strip().rsplit(":", 1)[1])
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    state = json.loads(docker("inspect", name).stdout)[0]
                    assert state["State"]["Running"], docker("logs", name).stdout
                    try:
                        if request(port, "/api/echo", token)[0] == 200:
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                else:
                    raise AssertionError("traces runtime readiness deadline exceeded")
                assert state["Config"]["User"] == "65532:65532"
                assert state["HostConfig"]["ReadonlyRootfs"] and state["HostConfig"]["CapDrop"] == ["ALL"]
                assert "no-new-privileges:true" in state["HostConfig"]["SecurityOpt"]
                return port, state["Image"]

            number, image_id = start()
            start_ns = time.time_ns()
            trace_id, payload = make_trace(1, start_ns)
            assert request(number, "/v1/traces", token, payload) == (200, b"")
            docker("kill", "--signal=KILL", name)
            state = json.loads(docker("inspect", name).stdout)[0]
            assert state["State"]["ExitCode"] == 137
            docker("rm", name)
            number, restarted_image = start()
            assert image_id == restarted_image
            status, body = request(number, "/api/traces/" + trace_id, token)
            assert status == 200, (status, body)
            spans = [span for resource in json.loads(body)["batches"] for scope in resource["scopeSpans"] for span in scope["spans"]]
            assert {span["name"] for span in spans} == {f"durable-1-{i}" for i in range(1, 5)}
            assert {int(span["startTimeUnixNano"]) for span in spans} == {start_ns + i for i in range(1, 5)}
            assert token not in docker("logs", name).stdout
            docker("stop", "--time=5", name)
            assert json.loads(docker("inspect", name).stdout)[0]["State"]["ExitCode"] == 0
            print(json.dumps({"image_id": image_id, "uid": "65532:65532", "read_only_root": True,
                              "capabilities": [], "volume_sigkill_recovered_spans": len(spans), "clean_stop": True}))
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


if __name__ == "__main__":
    main()
