#!/usr/bin/env python3
"""Check the agent's distroless runtime without depending on an in-image shell."""

import json
import secrets
import time
import sys
from urllib.request import urlopen

from metrics_runtime import docker


def main():
    image = sys.argv[1] if len(sys.argv) > 1 else "artemis-agent:dev"
    name = "artemis-agent-runtime-" + secrets.token_hex(6)
    try:
        docker("run", "-d", "--name", name, "--init", "--read-only",
               "--cap-drop=ALL", "--security-opt=no-new-privileges:true",
               "--cpus=0.5", "--memory=128m", "--pids-limit=64",
               "-p", "127.0.0.1::8080", image)
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            state = json.loads(docker("inspect", name).stdout)[0]
            assert state["State"]["Running"], docker("logs", name).stdout
            result = docker("exec", name, "artemis-agent", "--config",
                            "/etc/artemis/agent.toml", "--healthcheck", check=False)
            if result.returncode == 0:
                break
            time.sleep(0.1)
        else:
            raise AssertionError("agent readiness deadline exceeded")
        host = state["HostConfig"]
        assert state["Config"]["User"] == "65532:65532"
        assert host["ReadonlyRootfs"] is True
        assert host["CapDrop"] == ["ALL"]
        assert "no-new-privileges:true" in host["SecurityOpt"]
        assert host["Memory"] == 128 * 1024 * 1024
        assert host["NanoCpus"] == 500_000_000
        assert host["PidsLimit"] == 64
        assert host["Init"] is True
        assert not state["Mounts"], "the default runtime must not shadow its read-only config"
        rows = docker("top", name, "-eo", "uid,pid,comm").stdout.splitlines()[1:]
        assert rows and all(row.split()[0] == "65532" for row in rows), rows
        assert any("artemis-agent" in row for row in rows), rows
        binding, = state["NetworkSettings"]["Ports"]["8080/tcp"]
        assert binding["HostIp"] == "127.0.0.1"
        with urlopen("http://127.0.0.1:" + binding["HostPort"] + "/readyz", timeout=3) as response:
            body = json.load(response)
            assert response.status == 200 and body["status"] == "ready", body
            assert body["telemetry_enabled"] is False, body
        docker("stop", "--time=15", name)
        state = json.loads(docker("inspect", name).stdout)[0]
        assert state["State"]["ExitCode"] == 0
        print(json.dumps({"image_id": state["Image"], "actual_uid": 65532,
                          "read_only_configuration": True, "capabilities_dropped": True,
                          "resource_limits_verified": True, "external_readiness": True,
                          "collection_disabled_by_default": True, "clean_stop": True}))
    finally:
        docker("rm", "-f", name, check=False)


if __name__ == "__main__":
    main()
