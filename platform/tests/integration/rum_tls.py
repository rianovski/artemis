#!/usr/bin/env python3
"""Exercise RUM HTTPS trust, listener separation, and atomic startup rejection."""

import hashlib
import http.client
import importlib.util
import json
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile

from gateway_smoke import port, wait_ready

ROOT = Path(__file__).resolve().parents[2]
HOST = "artemis-rum.test"
ORIGIN = "https://app.example.test"


def certificate_fixture(directory):
    spec = importlib.util.spec_from_file_location("artemis_tls_fixtures", ROOT / "tests/kubernetes/fixtures.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    directory.mkdir(mode=0o700)
    module.certs(directory, dns=HOST)


def run(binary, root):
    fixture = root / "certificates"
    certificate_fixture(fixture)
    public, reader = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    digest = lambda value: hashlib.sha256(value.encode()).hexdigest()
    numbers = set()
    while len(numbers) != 3:
        numbers.add(port())
    ingest, query, admin = sorted(numbers)
    config = root / "rum.toml"
    source = f'''ingest_bind = "127.0.0.1:{ingest}"
query_bind = "127.0.0.1:{query}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
deletion_ledger_dir = {json.dumps(str(root / "ledger"))}
deletion_anchor_dir = {json.dumps(str(root / "anchor"))}
body_timeout_ms = 500
shutdown_timeout_secs = 3

[ingest_tls]
cert_file = {json.dumps(str(fixture / "tls.crt"))}
key_file = {json.dumps(str(fixture / "tls.key"))}
max_connections = 4

[query_tls]
cert_file = {json.dumps(str(fixture / "tls.crt"))}
key_file = {json.dumps(str(fixture / "tls.key"))}
max_connections = 4

[[projects]]
tenant = "tls-fixture"
id = "web"
public_key_sha256 = "{digest(public)}"
origins = ["{ORIGIN}"]
platforms = ["web"]

[[credentials]]
tenant = "tls-fixture"
project = "web"
token_sha256 = "{digest(reader)}"
permissions = ["rum:read"]
'''
    launch = [binary, "--config", str(config)]
    trust = ssl.create_default_context(cafile=str(fixture / "ca.crt"))
    log = root / "rum.log"
    process = None

    def connect(number, context=trust, hostname=HOST):
        connection = socket.create_connection(("127.0.0.1", number), timeout=3)
        try:
            return context.wrap_socket(connection, server_hostname=hostname)
        except BaseException:
            connection.close()
            raise

    def https(number, method, path, headers=None, value=None):
        body = b"" if value is None else json.dumps(value).encode()
        fields = {"Host": HOST, "Content-Length": str(len(body)), "Connection": "close"}
        if value is not None:
            fields["Content-Type"] = "application/json"
        fields.update(headers or {})
        request = f"{method} {path} HTTP/1.1\r\n" + "".join(f"{name}: {content}\r\n" for name, content in fields.items()) + "\r\n"
        with connect(number) as connection:
            connection.sendall(request.encode() + body)
            response = http.client.HTTPResponse(connection)
            response.begin()
            raw = response.read()
            return response.status, dict(response.getheaders()), json.loads(raw) if raw else None

    def reject_startup(invalid):
        config.write_text(invalid)
        checked = subprocess.run(launch + ["--check-config"], capture_output=True, timeout=8)
        assert checked.returncode != 0, "invalid RUM TLS configuration passed validation"
        rejected = subprocess.run(launch, capture_output=True, timeout=8)
        assert rejected.returncode != 0, "invalid RUM TLS configuration started"
        for number in (ingest, query, admin):
            with socket.socket() as probe:
                probe.settimeout(1)
                assert probe.connect_ex(("127.0.0.1", number)) != 0, "failed startup left a listener open"
        assert not (root / "data").exists(), "invalid TLS startup created storage"
        for result in (checked, rejected):
            assert public.encode() not in result.stdout + result.stderr
            assert reader.encode() not in result.stdout + result.stderr

    try:
        reject_startup(source.replace('admin_bind = "127.0.0.1:', 'admin_bind = "0.0.0.0:'))
        bad_key = json.dumps(str(fixture / "ca.crt"))
        key_line = f"key_file = {json.dumps(str(fixture / 'tls.key'))}"
        reject_startup(source.replace(key_line, f"key_file = {bad_key}", 1))
        first, second = source.split("[query_tls]", 1)
        reject_startup(first + "[query_tls]" + second.replace(key_line, f"key_file = {bad_key}", 1))
        config.write_text(source)
        checked = subprocess.run(launch + ["--check-config"], capture_output=True, timeout=8)
        assert checked.returncode == 0 and checked.stdout.strip() == b"configuration valid"
        subprocess.run(launch + ["--init-storage"], check=True, capture_output=True, timeout=8)
        with log.open("wb") as output:
            process = subprocess.Popen(launch, stdout=output, stderr=output)
        wait_ready(process, admin)
        for number in (ingest, query):
            for context, hostname in ((ssl.create_default_context(), HOST), (trust, "wrong-host.example.test")):
                try:
                    with connect(number, context, hostname):
                        pass
                except ssl.SSLCertVerificationError:
                    pass
                else:
                    raise AssertionError("RUM TLS accepted an unverified certificate or hostname")
            assert https(number, "GET", "/healthz")[0] == 404
            # The TLS ports must never accept an HTTP request as plaintext.
            plaintext = http.client.HTTPConnection("127.0.0.1", number, timeout=3)
            try:
                plaintext.request("GET", "/healthz")
                plaintext.getresponse()
            except (OSError, http.client.HTTPException):
                pass
            else:
                raise AssertionError("RUM TLS port answered plaintext HTTP")
            finally:
                plaintext.close()

        start = {"schema_version": 1, "platform": "web", "application": "tls-fixture", "release": "1",
                 "build_id": "internal", "consent": {"rum": True, "replay": False}}
        public_headers = {"X-Artemis-Project-Key": public, "Origin": ORIGIN}
        private_headers = {"Authorization": "Bearer " + reader}
        status, headers, session = https(ingest, "POST", "/v1/rum/sessions", public_headers, start)
        assert status == 201
        assert headers["access-control-allow-origin"] == ORIGIN and headers["cache-control"] == "no-store"
        status, headers, listing = https(query, "GET", "/api/v1/rum/sessions", private_headers)
        assert status == 200 and listing["sessions"][0]["id"] == session["session_id"]
        assert "access-control-allow-origin" not in headers
        assert "capability_hash" not in json.dumps(listing)
        assert session["ingest_token"] not in json.dumps(listing)
        assert https(ingest, "GET", "/api/v1/rum/sessions", private_headers)[0] == 404
        assert https(query, "POST", "/v1/rum/sessions", public_headers, start)[0] == 404
        assert https(query, "GET", "/api/v1/rum/sessions", {"Authorization": "Bearer " + public})[0] == 401
        assert https(query, "GET", "/api/v1/rum/sessions", {"Authorization": "Bearer " + session["ingest_token"]})[0] == 401
        assert https(ingest, "POST", "/v1/rum/sessions", {"X-Artemis-Project-Key": reader, "Origin": ORIGIN}, start)[0] == 401
        process.terminate()
        assert process.wait(timeout=8) == 0, "RUM did not stop cleanly"
        assert public not in log.read_text() and reader not in log.read_text()
        assert session["ingest_token"] not in log.read_text()
        print(json.dumps({"ingest_https": True, "query_https": True, "bad_ca_and_hostname_rejected": True,
                          "plaintext_rejected": True, "public_private_separation": True,
                          "invalid_tls_atomic_startup": True, "clean_stop": True}))
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=8)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="artemis-rum-tls-") as directory:
        run(str(Path(sys.argv[1]).resolve()), Path(directory))
