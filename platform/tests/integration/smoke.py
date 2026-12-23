#!/usr/bin/env python3
"""Exercise the compiled CLI, real HTTP listener, probes, and signal shutdown."""

import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def cli(binary, *args):
    return subprocess.run(
        [binary, *map(str, args)], capture_output=True, text=True, timeout=10
    )


def request(port, path, method="GET"):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
    try:
        connection.request(method, path)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def wait_ready(process, port):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        require(process.poll() is None, "agent exited before readiness")
        try:
            if request(port, "/readyz")[0] == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.05)
    raise AssertionError("agent did not become ready within 10 seconds")


def run_server(binary, directory, stop_signal):
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        port = reserve.getsockname()[1]
    config = directory / "agent.toml"
    config.write_text(
        f'[server]\nbind = "127.0.0.1:{port}"\nshutdown_timeout_secs = 2\n'
    )
    with tempfile.TemporaryFile(mode="w+") as output:
        process = subprocess.Popen(
            [binary, "--config", str(config)], stdout=output, stderr=output
        )
        try:
            wait_ready(process, port)
            status, body = request(port, "/healthz")
            require(status == 200, "liveness status")
            health = json.loads(body)
            require(health["service"] == "artemis-agent", "service name")
            require(health["telemetry_enabled"] is False, "honest feature status")
            require(health["milestone"] == "phase-1", "milestone")
            require(request(port, "/v1/metrics", "POST")[0] == 404, "no fake ingest")
            require(request(port, "/healthz", "POST")[0] == 405, "read-only health")
            require(cli(binary, "--config", config, "--healthcheck").returncode == 0, "live probe")
            occupied = cli(binary, "--config", config)
            require(occupied.returncode != 0, "occupied port must fail")
            process.send_signal(stop_signal)
            require(process.wait(timeout=5) == 0, "graceful shutdown exit status")
            output.seek(0)
            logs = [json.loads(line) for line in output if line.strip()]
            require(any(line["fields"].get("message") == "agent stopped" for line in logs), "shutdown log")
            require(cli(binary, "--config", config, "--healthcheck").returncode != 0, "stopped probe")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    require(cli(binary, "--version").stdout.strip().startswith("artemis-agent "), "version")
    require(cli(binary, "--help").returncode == 0, "help")
    require(cli(binary, "--unknown").returncode != 0, "unknown argument")
    require(cli(binary, "--config").returncode != 0, "missing config path")
    require(cli(binary, "--check-config", "--healthcheck").returncode != 0, "conflicting modes")
    for path in ["configs/agent.toml", "configs/agent.docker.toml"]:
        require(cli(binary, "--config", path, "--check-config").returncode == 0, "example config")
    with tempfile.TemporaryDirectory(prefix="artemis-smoke-") as temporary:
        directory = Path(temporary)
        missing = directory / "missing.toml"
        require(cli(binary, "--config", missing, "--check-config").returncode != 0, "missing config")
        invalid = directory / "invalid.toml"
        invalid.write_text('password = "do-not-log-me"\n')
        result = cli(binary, "--config", invalid, "--check-config")
        require(result.returncode != 0, "unknown fields")
        require("do-not-log-me" not in result.stderr, "config value leaked")
        invalid.write_bytes(b"x" * 65_537)
        result = cli(binary, "--config", invalid, "--check-config")
        require(result.returncode != 0 and "limit" in result.stderr, "config size limit")
        invalid.write_bytes(b"\xff")
        require(cli(binary, "--config", invalid, "--check-config").returncode != 0, "invalid UTF-8")
        for stop_signal in [signal.SIGTERM, signal.SIGINT] if os.name == "posix" else [signal.SIGINT]:
            run_server(binary, directory, stop_signal)
    print("PASS: CLI, config failures, HTTP health, live/dead probes, bind failures, SIGTERM/SIGINT")


if __name__ == "__main__":
    main()
