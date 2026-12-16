#!/usr/bin/env python3
"""Verify the non-root runtime image and persistence in a real Docker volume."""

import hashlib
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

from metrics_smoke import request


def docker(*args, check=True):
    result = subprocess.run(["docker", *args], capture_output=True, text=True)
    if check and result.returncode:
        raise RuntimeError(result.stderr)
    return result


def main():
    image = sys.argv[1] if len(sys.argv) > 1 else "artemis-metrics:phase3"
    suffix = secrets.token_hex(6)
    name, volume = "artemis-metrics-validation-" + suffix, "artemis-metrics-data-" + suffix
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    docker("volume", "create", volume)
    try:
        scratch = Path(__file__).resolve().parents[2] / "artifacts"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="artemis-runtime-", dir=scratch) as directory:
            config = Path(directory) / "metrics.toml"
            config.write_text(f'''bind = "0.0.0.0:9009"
admin_bind = "127.0.0.1:9010"
allow_remote_ingress = true
data_dir = "/var/lib/artemis/metrics"
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier}"
access = "read_write"
''')
            config.chmod(0o644)  # Contains a random verifier only; container mount is read-only.

            def start():
                docker("run", "-d", "--name", name, "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--cpus=1", "--memory=256m", "--pids-limit=64",
                       "-p", "127.0.0.1::9009", "--mount", f"type=bind,src={config},dst=/etc/artemis/metrics.toml,readonly", "--mount", f"type=volume,src={volume},dst=/var/lib/artemis", image)
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    probe = docker("exec", name, "artemis-metrics", "--config", "/etc/artemis/metrics.toml", "--healthcheck", check=False)
                    if probe.returncode == 0:
                        break
                    state = json.loads(docker("inspect", name).stdout)[0]
                    assert state["State"]["Running"], docker("logs", name).stdout
                    time.sleep(0.05)
                else:
                    raise AssertionError("runtime readiness deadline exceeded")
                state = json.loads(docker("inspect", name).stdout)[0]
                assert state["Config"]["User"] == "65532:65532"
                assert state["HostConfig"]["ReadonlyRootfs"] is True
                assert state["HostConfig"]["CapDrop"] == ["ALL"]
                assert "no-new-privileges:true" in state["HostConfig"]["SecurityOpt"]
                mounts = {mount["Destination"]: mount for mount in state["Mounts"]}
                assert mounts["/etc/artemis/metrics.toml"]["RW"] is False
                assert mounts["/var/lib/artemis"]["Type"] == "volume"
                assert mounts["/var/lib/artemis"]["Name"] == volume
                assert mounts["/var/lib/artemis"]["RW"] is True
                return int(docker("port", name, "9009/tcp").stdout.strip().rsplit(":", 1)[1]), state["Image"]

            number, image_id = start()
            timestamp = int(time.time() * 1_000)
            assert request(number, "/api/v1/write", token, [(timestamp, 42.0)])[0] == 204
            docker("kill", "--signal=KILL", name)
            assert json.loads(docker("inspect", name).stdout)[0]["State"]["ExitCode"] == 137
            docker("rm", name)
            number, restarted_image = start()
            assert image_id == restarted_image
            status, body = request(number, "/api/v1/query?" + urlencode({"query": "crash_probe", "time": str(timestamp // 1_000 + 1)}), token)
            assert status == 200, (status, body)
            assert json.loads(body)["data"]["result"][0]["value"][1] == "42"
            logs = docker("logs", name).stdout
            assert token not in logs
            docker("stop", "--time=5", name)
            state = json.loads(docker("inspect", name).stdout)[0]
            assert state["State"]["ExitCode"] == 0
            print(json.dumps({"image_id": image_id, "uid": "65532:65532", "read_only_root": True, "capabilities": [], "volume_sigkill_recovery": True, "clean_stop": True}))
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


if __name__ == "__main__":
    main()
