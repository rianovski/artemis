#!/usr/bin/env python3
"""Verify a restricted release container can recover profiles on a named volume."""

import gzip
import hashlib
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time
from urllib.parse import urlencode

from metrics_runtime import docker
from profiles_smoke import call, cpu_profile, recovered_profile, upload


def main():
    image = sys.argv[1] if len(sys.argv) > 1 else "artemis-profiles:phase7"
    fixtures = Path(sys.argv[2]) if len(sys.argv) > 2 else None
    name = "artemis-profiles-validation-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    scratch = Path(__file__).resolve().parents[2] / "artifacts"
    scratch.mkdir(exist_ok=True)
    docker("volume", "create", volume)
    try:
        with tempfile.TemporaryDirectory(prefix="profiles-runtime-", dir=scratch) as directory:
            config = Path(directory) / "profiles.toml"
            config.write_text(f'''bind = "0.0.0.0:9015"
allow_remote_ingress = true
data_dir = "/var/lib/artemis/profiles"
[[credentials]]
tenant = "validation"
token_sha256 = "{verifier}"
access = "read_write"
''')
            config.chmod(0o644)

            def start():
                docker("run", "-d", "--name", name, "--read-only", "--cap-drop=ALL",
                       "--security-opt=no-new-privileges:true", "--cpus=1", "--memory=256m", "--pids-limit=64",
                       "-p", "127.0.0.1::9015",
                       "--mount", f"type=bind,src={config},dst=/etc/artemis/profiles.toml,readonly",
                       "--mount", f"type=volume,src={volume},dst=/var/lib/artemis", image)
                number = int(docker("port", name, "9015/tcp").stdout.strip().rsplit(":", 1)[1])
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    state = json.loads(docker("inspect", name).stdout)[0]
                    assert state["State"]["Running"], docker("logs", name).stdout
                    try:
                        if call(number, "/querier.v1.QuerierService/ProfileTypes", token, b"",
                                {"Content-Type": "application/proto"})[0] == 200:
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                else:
                    raise AssertionError("profiles runtime did not become ready")
                assert state["Config"]["User"] == "65532:65532"
                assert state["HostConfig"]["ReadonlyRootfs"] and state["HostConfig"]["CapDrop"] == ["ALL"]
                assert "no-new-privileges:true" in state["HostConfig"]["SecurityOpt"]
                return number, state["Image"]

            number, image_id = start()
            timestamp = time.time_ns()
            expected = cpu_profile(timestamp, 5_000_000)
            status, body = upload(number, token, expected)
            assert status == 200 and json.loads(body) == {"inserted": 1}, (status, body)
            before = recovered_profile(number, token, timestamp)
            snapshots = {}
            for kind in ("goroutine", "threadcreate") if fixtures else ():
                profile = (fixtures / (kind + ".pb.gz")).read_bytes()
                params = urlencode({"name": kind, "service_name": "validation"})
                status, reply = call(number, "/api/v1/profiles?" + params, token, profile,
                                     {"Content-Type": "application/octet-stream"})
                assert status == 200 and json.loads(reply) == {"inserted": 1}, (status, reply)
                selector = urlencode({"selector": '{__name__="' + kind + '"}',
                                      "start_ns": timestamp - 3_600_000_000_000, "end_ns": timestamp + 1})
                status, reply = call(number, "/api/v1/profiles?" + selector, token)
                assert status == 200, (status, reply)
                row, = json.loads(reply)["profiles"]
                snapshots[row["id"]] = (kind, gzip.decompress(profile))
            docker("kill", "--signal=KILL", name)
            state = json.loads(docker("inspect", name).stdout)[0]["State"]
            assert state["ExitCode"] == 137 and not state["OOMKilled"]
            docker("rm", name)
            number, restarted = start()
            assert restarted == image_id and before[1] == expected
            assert recovered_profile(number, token, timestamp) == before
            for profile_id, (_, profile) in snapshots.items():
                status, raw = call(number, "/api/v1/profiles/" + profile_id, token)
                assert status == 200 and gzip.decompress(raw) == profile, status
            logs = docker("logs", name)
            assert token not in logs.stdout + logs.stderr
            docker("stop", "--time=5", name)
            assert json.loads(docker("inspect", name).stdout)[0]["State"]["ExitCode"] == 0
            print(json.dumps({"image_id": image_id, "uid": "65532:65532", "read_only_root": True,
                              "capabilities": [], "volume_sigkill_recovered_profiles": 1 + len(snapshots),
                              "runtime_snapshot_types": sorted(kind for kind, _ in snapshots.values()),
                              "clean_stop": True}))
    finally:
        docker("rm", "-f", name, check=False)
        docker("volume", "rm", volume)


if __name__ == "__main__":
    main()
