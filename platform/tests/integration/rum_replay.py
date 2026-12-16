#!/usr/bin/env python3
"""Replay API fixture: verified TLS, SIGKILL, retry, bounds and deletion restore."""
import gzip
import hashlib
import http.client
import importlib.util
import json
from pathlib import Path
import secrets
import shutil
import ssl
import subprocess
import sys
import tempfile
from gateway_smoke import port, wait_ready

ROOT = Path(__file__).resolve().parents[2]


def run(binary, root):
    spec = importlib.util.spec_from_file_location("certs", ROOT / "tests/kubernetes/fixtures.py")
    fixtures = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fixtures)
    tls = root / "tls"
    tls.mkdir(mode=0o700)
    fixtures.certs(tls, dns="localhost")
    trust = ssl.create_default_context(cafile=str(tls / "ca.crt"))
    ports = set()
    while len(ports) < 3:
        ports.add(port())
    ingest, query, admin = sorted(ports)
    tokens = {name: secrets.token_urlsafe(32) for name in ["public", "rum", "replay", "erase", "other"]}
    digest = lambda text: hashlib.sha256(text.encode()).hexdigest()
    config = root / "rum.toml"
    config.write_text(f'''ingest_bind = "127.0.0.1:{ingest}"
query_bind = "127.0.0.1:{query}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
deletion_ledger_dir = {json.dumps(str(root / "ledger"))}
deletion_anchor_dir = {json.dumps(str(root / "anchor"))}
shutdown_timeout_secs = 2
''' + "".join(f'''
[{name}_tls]
cert_file = {json.dumps(str(tls / "tls.crt"))}
key_file = {json.dumps(str(tls / "tls.key"))}
''' for name in ["ingest", "query"]) + "".join(f'''
[[projects]]
tenant = "fixture"
id = "{project}"
public_key_sha256 = "{digest(tokens['public'] if project == 'web' else secrets.token_urlsafe(32))}"
platforms = ["web"]
origins = ["https://app.example.test"]
''' for project in ["web", "other"]) + "".join(f'''
[[credentials]]
tenant = "fixture"
project = "{'other' if key == 'other' else 'web'}"
token_sha256 = "{digest(tokens[key])}"
permissions = ["{permission}"]
''' for key, permission in [("rum", "rum:read"), ("replay", "replay:read"), ("erase", "privacy:erase"), ("other", "replay:read")]))
    config.chmod(0o600)
    launch = [str(binary), "--config", str(config)]
    processes = []
    log = (root / "server.log").open("ab")

    def start():
        process = subprocess.Popen(launch, stdout=log, stderr=log)
        processes.append(process)
        wait_ready(process, admin)
        return process

    def kill(process):
        process.kill()
        assert process.wait(timeout=10) == -9

    def request(number, method, path, headers=None, value=None, compress=False, raw=None):
        headers = {"Content-Type": "application/json", **(headers or {})}
        body = raw if raw is not None else (json.dumps(value).encode() if value is not None else None)
        if compress:
            body = gzip.compress(body)
            headers["Content-Encoding"] = "gzip"
        connection = http.client.HTTPSConnection("localhost", number, context=trust, timeout=10)
        try:
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            payload = response.read(1_048_577)
            assert len(payload) <= 1_048_576
            return response.status, {k.lower(): v for k,v in response.getheaders()}, json.loads(payload) if payload else None
        finally:
            connection.close()

    def reader(key):
        return {"Authorization": "Bearer " + tokens[key]}

    try:
        subprocess.run(launch + ["--init-storage"], check=True, capture_output=True, timeout=15)
        process = start()
        public = {"X-Artemis-Project-Key": tokens["public"], "Origin": "https://app.example.test"}
        status, _, session = request(ingest, "POST", "/v1/rum/sessions", public, {
            "schema_version": 1, "platform": "web", "application": "fixture", "release": "1", "build_id": "build",
            "consent": {"rum": True, "replay": True}})
        assert status == 201
        identity, capability = session["session_id"], session["ingest_token"]
        public["Authorization"] = "Bearer " + capability
        upload = f"/v1/rum/sessions/{identity}/replay"
        private = f"/api/v1/rum/sessions/{identity}/replay"
        batch = {"schema_version": 1, "codec": "rrweb@2.2.2", "privacy_policy_version": 1,
                 "stream_id": secrets.token_hex(16), "epoch": 0, "batch_id": secrets.token_hex(16),
                 "first_sequence": 0, "checkpoint": True, "checkpoint_sequence": 0, "gap_reason": None,
                 "events": [{"type": 2, "timestamp": 1000, "data": {"node": {"type": 0, "id": 1,
                     "childNodes": [{"type": 3, "id": 2, "textContent": "*****"}]}, "initialOffset": {"top": 0, "left": 0}}}]}
        status, _, receipt = request(ingest, "POST", upload, public, batch, compress=True)
        assert status == 200 and receipt["duplicate"] is False
        chunk = receipt["chunk"]
        download = private + "/" + chunk["blob_id"]
        files = list((root / "data/replay").glob("*.gz"))
        assert len(files) == 1
        stored = files[0].read_bytes()
        assert hashlib.sha256(stored).hexdigest() == chunk["compressed_sha256"]
        assert hashlib.sha256(gzip.decompress(stored)).hexdigest() == chunk["sha256"]
        assert len(stored) == chunk["compressed_bytes"]
        for key, expected in [("rum", 403), ("erase", 403), ("other", 404)]:
            assert request(query, "GET", download, reader(key))[0] == expected
        assert request(query, "GET", download)[0] == 401
        status, headers, payload = request(query, "GET", download, reader("replay"))
        assert status == 200 and payload == batch
        assert headers["cache-control"] == "no-store" and headers["x-content-type-options"] == "nosniff"
        assert "sandbox" in headers["content-security-policy"] and "access-control-allow-origin" not in headers
        kill(process)
        backup = root / "before-erase.redb"
        shutil.copyfile(root / "data/metadata.redb", backup)
        process = start()
        assert request(query, "GET", download, reader("replay"))[2] == batch
        status, _, retry = request(ingest, "POST", upload, public, batch)
        assert status == 200 and retry == {"chunk": chunk, "duplicate": True}
        changed = {**batch, "events": [{**batch["events"][0], "timestamp": 1001}]}
        assert request(ingest, "POST", upload, public, changed)[0] == 409
        assert request(ingest, "POST", upload, public, raw=b" " * 1_048_577, compress=True)[0] == 413
        assert request(ingest, "POST", upload, {**public, "Content-Encoding": "gzip"}, raw=b"broken")[0] == 400
        assert len(list((root / "data/replay").glob("*.gz"))) == 1
        status, _, page = request(query, "GET", private, reader("replay"))
        assert status == 200 and page["chunks"] == [chunk] and page["complete"] is True
        assert request(query, "DELETE", f"/api/v1/rum/sessions/{identity}", reader("erase"))[0] == 200
        assert not list((root / "data/replay").iterdir())
        kill(process)
        shutil.copyfile(backup, root / "data/metadata.redb")
        process = start()
        assert request(query, "GET", download, reader("replay"))[0] == 404
        assert request(ingest, "POST", upload, public, batch)[0] == 404
        process.terminate()
        assert process.wait(timeout=10) == 0
        log.flush()
        content = (root / "server.log").read_text()
        assert all(token not in content for token in [*tokens.values(), capability])
        return {"passed": True, "transport": "verified TLS", "codec": "rrweb@2.2.2", "pilot": False,
                "checks": ["gzip upload/checksums", "reader/project isolation", "SIGKILL receipt durability",
                           "exact retry/conflict", "decompression bounds", "physical blob deletion",
                           "old metadata restore with current deletion witnesses", "credential-free logs"],
                "browser_recorder_tested": False}
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
        log.close()


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/artemis-rum"
    with tempfile.TemporaryDirectory(prefix="artemis-replay-") as temporary:
        result = run(binary, Path(temporary))
    output = ROOT / "artifacts/rum-replay"
    output.mkdir(parents=True, exist_ok=True)
    (output / "integration.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result))
