#!/usr/bin/env python3
"""Exercise gateway CLI/listeners, credentials, audit redaction, and drain deadlines."""

import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time


def port():
    with socket.socket() as reserve:
        reserve.bind(("127.0.0.1", 0))
        return reserve.getsockname()[1]


def request(number, path, token=None, body=None, extra=None):
    connection = http.client.HTTPConnection("127.0.0.1", number, timeout=8)
    headers = {"Content-Type": "application/x-protobuf"}
    if token:
        headers["Authorization"] = "Bearer " + token
    headers.update(extra or {})
    try:
        connection.request("POST" if body is not None else "GET", path, body=body, headers=headers)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def wait_ready(process, number):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        assert process.poll() is None, "gateway exited before readiness"
        try:
            if request(number, "/readyz")[0] == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.02)
    raise AssertionError("gateway did not become ready")


def main():
    binary = str(Path(sys.argv[1]).resolve())
    token = secrets.token_urlsafe(32)
    digest = hashlib.sha256(token.encode()).hexdigest()
    hashed = subprocess.run([binary, "--hash-token"], input=token + "\n", text=True, capture_output=True, timeout=5)
    assert hashed.returncode == 0 and hashed.stdout.strip() == digest
    invalid = subprocess.run([binary, "--hash-token"], input="short", text=True, capture_output=True, timeout=5)
    assert invalid.returncode != 0 and "short" not in invalid.stderr
    assert subprocess.run([binary, "--help"], capture_output=True, timeout=5).returncode == 0
    assert subprocess.run([binary, "--version"], capture_output=True, text=True, timeout=5).stdout.strip().startswith("artemis-gateway ")
    started = threading.Event()
    release = threading.Event()
    holding = False
    captures = []

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            assert self.headers.get("X-Scope-OrgID") == "smoke"
            assert self.headers.get("Authorization") is None
            body = self.rfile.read(int(self.headers["Content-Length"]))
            captures.append(body)
            started.set()
            if holding:
                release.wait(timeout=10)
            try:
                self.send_response(200)
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", "0")
                self.end_headers()
            except (BrokenPipeError, ConnectionResetError):
                pass

    receiver = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
    thread = threading.Thread(target=receiver.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="artemis-gateway-smoke-") as temporary:
            for deadline_test in [False, True]:
                data_port, admin_port = port(), port()
                while admin_port == data_port:
                    admin_port = port()
                config = Path(temporary) / "gateway.toml"
                config.write_text(f'bind="127.0.0.1:{data_port}"\nadmin_bind="127.0.0.1:{admin_port}"\nshutdown_timeout_secs=1\n[limits]\nbody_timeout_ms=100\nupstream_timeout_ms=30000\nresponse_timeout_ms=30000\nexport_attempts=1\n[[tenants]]\nid="smoke"\ntoken_sha256="{digest}"\n[tenants.routes]\n"/v1/metrics"="http://127.0.0.1:{receiver.server_port}/v1/metrics"\n')
                assert subprocess.run([binary, "--config", str(config), "--check-config"], capture_output=True, timeout=5).returncode == 0
                with tempfile.TemporaryFile(mode="w+") as output:
                    process = subprocess.Popen([binary, "--config", str(config)], stdout=output, stderr=output)
                    caller = None
                    outcomes = []
                    try:
                        wait_ready(process, admin_port)
                        assert subprocess.run([binary, "--config", str(config), "--healthcheck"], capture_output=True, timeout=5).returncode == 0
                        assert json.loads(request(admin_port, "/healthz")[1])["service"] == "artemis-gateway"
                        if deadline_test:
                            started.clear()
                            release.clear()
                            holding = True
                            def invoke():
                                try:
                                    outcomes.append(request(data_port, "/v1/metrics", token, b"\x0a\x00")[0])
                                except (OSError, http.client.HTTPException):
                                    outcomes.append("disconnected")
                            caller = threading.Thread(target=invoke)
                            caller.start()
                            assert started.wait(timeout=5)
                            before = time.monotonic()
                            process.send_signal(signal.SIGTERM)
                            assert process.wait(timeout=5) != 0
                            assert time.monotonic() - before < 4
                        else:
                            assert request(data_port, "/v1/metrics", body=b"")[0] == 401
                            assert request(data_port, "/healthz", token)[0] == 403
                            assert request(data_port, "/v1/metrics", token, b"", {"X-Scope-OrgID": "other"})[0] == 403
                            assert request(data_port, "/v1/metrics", token, b"\x0a\x00")[0] == 200
                            assert captures[-1] == b"\x0a\x00"
                            slow = http.client.HTTPConnection("127.0.0.1", data_port, timeout=5)
                            try:
                                slow.putrequest("POST", "/v1/metrics")
                                slow.putheader("Authorization", "Bearer " + token)
                                slow.putheader("Content-Type", "application/x-protobuf")
                                slow.putheader("Content-Length", "2")
                                slow.endheaders()
                                slow.send(b"\x0a")
                                assert slow.getresponse().status == 408
                            finally:
                                slow.close()
                            process.send_signal(signal.SIGTERM)
                            assert process.wait(timeout=5) == 0
                        output.seek(0)
                        logs = output.read()
                        assert token not in logs and digest not in logs
                        assert ("deadline exceeded" if deadline_test else "gateway stopped") in logs
                        if not deadline_test:
                            assert '"target":"artemis.audit"' in logs
                    finally:
                        release.set()
                        if caller:
                            caller.join(timeout=8)
                            assert not caller.is_alive()
                            assert outcomes and 200 not in outcomes, outcomes
                        if process.poll() is None:
                            process.kill()
                            process.wait(timeout=5)
    finally:
        release.set()
        receiver.shutdown()
        receiver.server_close()
        thread.join(timeout=5)
    print("PASS: gateway CLI/hash/config/probe, auth/tenant headers, separate admin, body timeout, audit redaction, clean stop and forced drain deadline")


if __name__ == "__main__":
    main()
