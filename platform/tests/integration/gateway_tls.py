#!/usr/bin/env python3
"""Check verified TLS, bounded connections and startup failure on invalid keys."""

import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time

from gateway_smoke import port, wait_ready

ROOT = Path(__file__).resolve().parents[2]
HOST = "artemis-gateway"


def run(binary, root):
    fixture = root / "fixture"
    subprocess.run([sys.executable, ROOT / "tests/kubernetes/fixtures.py", fixture],
                   check=True, capture_output=True, timeout=15)
    token = secrets.token_urlsafe(32)
    digest = hashlib.sha256(token.encode()).hexdigest()
    captured = []

    class Receiver(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            captured.append(self.rfile.read(int(self.headers["Content-Length"])))
            self.send_response(200)
            self.send_header("Content-Type", "application/x-protobuf")
            self.send_header("Content-Length", "0")
            self.end_headers()

    receiver = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
    thread = threading.Thread(target=receiver.serve_forever, daemon=True)
    thread.start()
    data, admin = port(), port()
    while admin == data:
        admin = port()
    configuration = root / "gateway.toml"
    source = f'''bind = "127.0.0.1:{data}"
admin_bind = "127.0.0.1:{admin}"

[tls]
cert_file = {json.dumps(str(fixture / "tls.crt"))}
key_file = {json.dumps(str(fixture / "tls.key"))}
max_connections = 2

[limits]
body_timeout_ms = 500

[[tenants]]
id = "validation"
token_sha256 = "{digest}"
[tenants.routes]
"/v1/metrics" = "http://127.0.0.1:{receiver.server_port}/v1/metrics"
'''
    configuration.write_text(source)
    launch = [binary, "--config", str(configuration)]
    process = None
    log = root / "gateway.log"
    trust = ssl.create_default_context(cafile=str(fixture / "ca.crt"))

    def connect(context=trust, hostname=HOST):
        connection = socket.create_connection(("127.0.0.1", data), timeout=3)
        try:
            return context.wrap_socket(connection, server_hostname=hostname)
        except BaseException:
            connection.close()
            raise

    try:
        check = subprocess.run(launch + ["--check-config"], capture_output=True, check=True, timeout=8)
        assert check.stdout.strip() == b"configuration valid"
        configuration.write_text(source.replace(str(fixture / "tls.key"), str(fixture / "ca.crt")))
        rejected = subprocess.run(launch + ["--check-config"], capture_output=True, timeout=8)
        assert rejected.returncode != 0 and b"invalid gateway TLS private key" in rejected.stderr
        configuration.write_text(source)
        with log.open("wb") as output:
            process = subprocess.Popen(launch, stdout=output, stderr=output)
        wait_ready(process, admin)
        for context, name in ((ssl.create_default_context(), HOST), (trust, "wrong-host")):
            try:
                connect(context, name)
            except ssl.SSLCertVerificationError:
                pass
            else:
                raise AssertionError("unverified TLS peer was accepted")
        with connect() as first, connect() as second:
            assert first.version() in ("TLSv1.2", "TLSv1.3") and second.version() == first.version()
            try:
                with connect():
                    raise AssertionError("TLS connection cap was exceeded")
            except OSError:
                pass
            time.sleep(0.75)
            reopened = connect()
        with reopened as client:
            body = b"\x0a\x00"
            client.sendall((f"POST /v1/metrics HTTP/1.1\r\nHost: {HOST}\r\nAuthorization: Bearer {token}\r\n"
                            "Content-Type: application/x-protobuf\r\nContent-Length: 2\r\nConnection: close\r\n\r\n"
                            ).encode() + body)
            response = http.client.HTTPResponse(client)
            response.begin()
            assert response.status == 200 and response.read() == b"", response.status
            assert captured == [body]
        process.terminate()
        assert process.wait(timeout=8) == 0, log.read_text()
        assert token not in log.read_text()
        print(json.dumps({"tls": True, "connection_limit": 2, "slots_released": True,
                          "bad_ca_and_hostname_rejected": True, "bad_private_key_rejected": True,
                          "authenticated_forwarding": True, "clean_stop": True}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=8)
        receiver.shutdown()
        receiver.server_close()
        thread.join(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-gateway-tls-") as directory:
        run(str(Path(sys.argv[1]).resolve()), Path(directory))
