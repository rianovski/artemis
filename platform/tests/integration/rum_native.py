#!/usr/bin/env python3
"""Run Java/Swift SDKs against HTTPS RUM and correlate requests with stored OTLP spans."""

import argparse
import base64
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import ssl
import struct
import subprocess
import tempfile
import threading
import time

from gateway_smoke import port, wait_ready

ROOT = Path(__file__).resolve().parents[2]
API = "/api/v1/rum/sessions"


def varint(value):
    result = bytearray()
    while value > 127:
        result.append((value & 127) | 128)
        value >>= 7
    result.append(value)
    return bytes(result)


def field(number, value):
    return varint((number << 3) | 2) + varint(len(value)) + value


def span_payload(traceparent):
    assert re.fullmatch(r"00-[a-f0-9]{32}-[a-f0-9]{16}-01", traceparent), "missing valid SDK trace context"
    _, trace, parent, _ = traceparent.split("-")
    start = time.time_ns()
    span = (field(1, bytes.fromhex(trace)) + field(2, secrets.token_bytes(8))
            + field(4, bytes.fromhex(parent)) + field(5, b"fixture.native") + b"\x30\x02"
            + b"\x39" + struct.pack("<Q", start) + b"\x41" + struct.pack("<Q", start + 1_000_000))
    service = field(1, field(1, b"service.name") + field(2, field(1, b"native-fixture-api")))
    return field(1, field(1, service) + field(2, field(2, span)))


def run(options, root):
    expected_events = getattr(options, "expected_events", 5)
    expected_errors = getattr(options, "expected_errors", 1)
    fixture_spec = importlib.util.spec_from_file_location("tls_fixtures", ROOT / "tests/kubernetes/fixtures.py")
    fixture_module = importlib.util.module_from_spec(fixture_spec)
    fixture_spec.loader.exec_module(fixture_module)
    certificates = root / "certificates"
    certificates.mkdir(mode=0o700)
    fixture_module.certs(certificates, dns="localhost")
    unrelated = root / "unrelated-certificates"
    unrelated.mkdir(mode=0o700)
    fixture_module.certs(unrelated, dns="unrelated.invalid")
    trust = ssl.create_default_context(cafile=str(certificates / "ca.crt"))
    public = {platform: secrets.token_urlsafe(32) for platform in options.platforms}
    private = {platform: secrets.token_urlsafe(32) for platform in options.platforms}
    isolation_token = secrets.token_urlsafe(32) if getattr(options, "isolation_probe", False) else None
    trace_token = secrets.token_urlsafe(32)
    digest = lambda value: hashlib.sha256(value.encode()).hexdigest()
    numbers = set()
    while len(numbers) < 6:
        numbers.add(port())
    ingest, query, admin, trace_port, trace_admin, trace_grpc = sorted(numbers)

    def request(number, method, path, token=None, body=None, tls=True):
        connection = (http.client.HTTPSConnection("localhost", number, context=trust, timeout=8)
                      if tls else http.client.HTTPConnection("127.0.0.1", number, timeout=8))
        headers = {"Content-Type": "application/x-protobuf"}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            connection.request(method, path, body=body, headers=headers)
            response = connection.getresponse()
            raw = response.read(2_000_000)
            return response.status, json.loads(raw) if raw else None
        finally:
            connection.close()

    backend_errors = []
    backend_contexts = []
    redirect_received = []

    class RedirectSink(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            leaked = any(self.headers.get(key) is not None for key in
                         ("traceparent", "X-Artemis-RUM-Route", "X-Artemis-RUM-Lease"))
            redirect_received.append(not leaked)
            self.send_response(500 if leaked else 200)
            self.send_header("Content-Length", "2")
            self.end_headers()
            self.wfile.write(b"{}")

    redirect_sink = None
    redirect_thread = None
    if getattr(options, "redirect_probe", False):
        redirect_sink = ThreadingHTTPServer(("127.0.0.1", 0), RedirectSink)
        redirect_sink.daemon_threads = True
        redirect_thread = threading.Thread(target=redirect_sink.serve_forever, daemon=True)
        redirect_thread.start()

    class Backend(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            try:
                assert self.headers.get("X-Artemis-RUM-Route") is None, "internal routing marker reached backend"
                assert self.headers.get("X-Artemis-RUM-Lease") is None, "internal lease marker reached backend"
                context = self.headers.get("traceparent", "")
                payload = span_payload(context)
                status, _ = request(trace_port, "POST", "/v1/traces", trace_token, payload, tls=False)
                assert status == 200, "backend span ingest failed"
                backend_contexts.append(context)
                self.send_response(302 if redirect_sink else 200)
                if redirect_sink:
                    self.send_header("Location", f"http://localhost:{redirect_sink.server_port}/fixture/sink")
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")
            except Exception as error:
                backend_errors.append(type(error).__name__)
                self.send_response(500)
                self.send_header("Content-Length", "0")
                self.end_headers()

    backend = ThreadingHTTPServer(("127.0.0.1", 0), Backend)
    backend.daemon_threads = True
    server_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server_tls.load_cert_chain(certificates / "tls.crt", certificates / "tls.key")
    backend.socket = server_tls.wrap_socket(backend.socket, server_side=True)
    thread = threading.Thread(target=backend.serve_forever, daemon=True)
    thread.start()
    config = root / "rum.toml"
    config.write_text(f'''ingest_bind = "127.0.0.1:{ingest}"
query_bind = "127.0.0.1:{query}"
admin_bind = "127.0.0.1:{admin}"
data_dir = {json.dumps(str(root / "data"))}
deletion_ledger_dir = {json.dumps(str(root / "ledger"))}
deletion_anchor_dir = {json.dumps(str(root / "anchor"))}
shutdown_timeout_secs = 3
[ingest_tls]
cert_file = {json.dumps(str(certificates / "tls.crt"))}
key_file = {json.dumps(str(certificates / "tls.key"))}
[query_tls]
cert_file = {json.dumps(str(certificates / "tls.crt"))}
key_file = {json.dumps(str(certificates / "tls.key"))}
''' + "".join(f'''
[[projects]]
tenant = "native-fixture"
id = "{platform}"
public_key_sha256 = "{digest(public[platform])}"
platforms = ["{platform}"]
[[credentials]]
tenant = "native-fixture"
project = "{platform}"
token_sha256 = "{digest(private[platform])}"
permissions = ["rum:read", "privacy:erase"]
''' for platform in options.platforms))
    if isolation_token:
        with config.open("a") as output:
            output.write(f'''
[[projects]]
tenant = "native-fixture"
id = "scope-probe"
public_key_sha256 = "{digest(secrets.token_urlsafe(32))}"
platforms = ["{options.platforms[0]}"]
[[credentials]]
tenant = "native-fixture"
project = "scope-probe"
token_sha256 = "{digest(isolation_token)}"
permissions = ["rum:read"]
''')
    trace_config = root / "traces.toml"
    trace_config.write_text(f'''bind = "127.0.0.1:{trace_port}"
grpc_bind = "127.0.0.1:{trace_grpc}"
admin_bind = "127.0.0.1:{trace_admin}"
data_dir = {json.dumps(str(root / "traces"))}
maintenance_interval_secs = 3600
[[credentials]]
tenant = "native-fixture"
token_sha256 = "{digest(trace_token)}"
access = "read_write"
''')
    launch = [str(options.rum), "--config", str(config)]
    processes = []
    outputs = []
    results = {}

    def start(command, ready_port, log_name):
        output = (root / log_name).open("ab")
        outputs.append(output)
        process = subprocess.Popen(command, stdout=output, stderr=output)
        processes.append(process)
        wait_ready(process, ready_port)
        return process

    def stop(process, abrupt=False):
        if abrupt:
            process.kill()
        else:
            process.terminate()
        status = process.wait(timeout=8)
        assert status == (-9 if abrupt else 0), "unexpected server shutdown status"

    def events(platform, identity):
        status, streams = request(query, "GET", f"{API}/{identity}/streams", private[platform])
        assert status == 200
        assert len(streams["streams"]) == 1
        stream = streams["streams"][0]
        path = f"{API}/{identity}/events?stream_id={stream['stream_id']}&epoch={stream['epoch']}&limit=100"
        status, page = request(query, "GET", path, private[platform])
        assert status == 200
        return page["events"]

    try:
        subprocess.run(launch + ["--init-storage"], check=True, capture_output=True, timeout=10)
        start([str(options.traces), "--config", str(trace_config)], trace_admin, "traces.log")
        rum = start(launch, admin, "rum.log")
        for platform in options.platforms:
            key_file = root / f"{platform}.public-key"
            key_file.write_text(public[platform])
            environment = os.environ.copy()
            environment.update(ARTEMIS_RUM_ENDPOINT=f"https://localhost:{ingest}",
                               ARTEMIS_RUM_PUBLIC_KEY_FILE=str(key_file),
                               ARTEMIS_RUM_TEST_CA_FILE=str(certificates / "ca.crt"),
                               ARTEMIS_RUM_BACKEND_URL=f"https://localhost:{backend.server_port}/fixture/backend?SECRET_CANARY=private")
            if redirect_sink:
                environment["ARTEMIS_RUM_REDIRECT_PORT"] = str(redirect_sink.server_port)
            if platform == "android":
                truststore = root / "jvm-trust.p12"
                java_home = Path(environment.get("JAVA_HOME", "/opt/homebrew/opt/openjdk@17"))
                wrong_truststore = root / "jvm-wrong-trust.p12"
                for target, authority in [(truststore, certificates), (wrong_truststore, unrelated)]:
                    subprocess.run([str(java_home / "bin/keytool"), "-importcert", "-noprompt", "-alias", "fixture",
                                    "-file", str(authority / "ca.crt"), "-keystore", str(target),
                                    "-storetype", "PKCS12", "-storepass", "fixture-only"],
                                   check=True, capture_output=True, timeout=15)
                environment["JAVA_HOME"] = str(java_home)
                environment["JAVA_OPTS"] = f'-Djavax.net.ssl.trustStore="{truststore}" -Djavax.net.ssl.trustStorePassword=fixture-only'
                command = [str(options.android)]
            else:
                command = [str(options.ios)]
            for rejection in ("untrusted-ca", "wrong-hostname"):
                denied_env = environment.copy()
                # Without a backend fixture, both SDK fixtures exercise the ingest TLS endpoint.
                denied_env.pop("ARTEMIS_RUM_BACKEND_URL", None)
                if rejection == "untrusted-ca":
                    denied_env["ARTEMIS_RUM_TEST_CA_FILE"] = str(unrelated / "ca.crt")
                    if platform == "android":
                        denied_env["JAVA_OPTS"] = f'-Djavax.net.ssl.trustStore="{wrong_truststore}" -Djavax.net.ssl.trustStorePassword=fixture-only'
                else:
                    denied_env["ARTEMIS_RUM_ENDPOINT"] = f"https://127.0.0.1:{ingest}"
                denied = subprocess.run(command, env=denied_env, capture_output=True, text=True, timeout=getattr(options, "runner_timeout", 30))
                assert denied.returncode != 0, f"{platform} accepted {rejection}"
                status, empty = request(query, "GET", API, private[platform])
                assert status == 200 and empty["sessions"] == [], f"{platform} ingested with {rejection}"
            completed = subprocess.run(command, env=environment, capture_output=True, text=True, timeout=getattr(options, "runner_timeout", 60))
            if completed.returncode != 0:
                diagnostics = [line for line in completed.stderr.splitlines()
                               if re.fullmatch(r"Artemis iOS collector fixture [a-zA-Z0-9 :_().-]{1,160}", line)]
                for line in diagnostics:
                    print(line, flush=True)
            assert completed.returncode == 0, f"{platform} SDK fixture failed (exit {completed.returncode})"
            result = json.loads(completed.stdout.strip().splitlines()[-1])
            identity = result["session_id"]
            assert re.fullmatch(r"[a-f0-9]{32}", identity)
            assert result.get("consent_revoked", result.get("revoked")) is True
            status, sessions = request(query, "GET", API, private[platform])
            assert status == 200 and len(sessions["sessions"]) == 1
            assert sessions["sessions"][0]["id"] == identity
            assert sessions["sessions"][0]["start"]["platform"] == platform
            stored = events(platform, identity)
            assert len(stored) == result.get("sent_events", result.get("sent")) == expected_events
            event_values = stored
            assert {"view", "action", "error", "network"} <= {event["kind"] for event in event_values}
            status, summary = request(query, "GET", f"{API}/{identity}/summary", private[platform])
            assert status == 200 and summary["event_count"] == expected_events and summary["error_count"] == expected_errors
            assert summary["network_duration_ms"]["count"] == 1
            assert summary["network_duration_ms"]["missing"] == 0
            status, timeline = request(query, "GET", f"{API}/{identity}/timeline", private[platform])
            assert status == 200 and timeline["complete"] is True
            assert {row["event"]["id"] for row in timeline["events"]} == {event["id"] for event in stored}
            encoded = json.dumps(stored)
            assert all(sentinel not in encoded for sentinel in ("SECRET_CANARY", "PRIVATE_SENTINEL", public[platform], private[platform]))
            network = next(event for event in event_values if event["kind"] == "network")
            assert f"00-{network['trace_id']}-{network['span_id']}-01" in backend_contexts
            status, trace = request(trace_port, "GET", f"/api/traces/{network['trace_id']}", trace_token, tls=False)
            assert status == 200
            spans = [span for resource in trace["batches"] for scope in resource["scopeSpans"] for span in scope["spans"]]
            assert len(spans) == 1
            assert base64.b64decode(spans[0]["traceId"]).hex() == network["trace_id"]
            assert base64.b64decode(spans[0]["parentSpanId"]).hex() == network["span_id"]
            assert spans[0]["name"] == "fixture.native"
            for other in options.platforms:
                if other != platform:
                    assert request(query, "GET", f"{API}/{identity}", private[other])[0] == 404
            if isolation_token:
                assert request(query, "GET", f"{API}/{identity}", isolation_token)[0] == 404
            assert request(query, "GET", API, public[platform])[0] == 401
            results[platform] = {"id": identity, "events": stored}
        assert not backend_errors, "backend trace fixture failed"
        if redirect_sink:
            assert len(redirect_received) == len(options.platforms) and all(redirect_received), "generated trace context leaked on redirect"
        stop(rum, abrupt=True)
        rum = start(launch, admin, "rum.log")
        for platform, result in results.items():
            assert events(platform, result["id"]) == result["events"], "SDK events changed after process recovery"
            status, erased = request(query, "DELETE", f"{API}/{result['id']}", private[platform])
            assert status == 200 and erased["physical_purge_complete"] is False
        stop(rum, abrupt=True)
        rum = start(launch, admin, "rum.log")
        for platform, result in results.items():
            assert request(query, "GET", f"{API}/{result['id']}", private[platform])[0] == 404
        for process in processes:
            if process.poll() is None:
                stop(process)
        logs = "".join(path.read_text() for path in root.glob("*.log"))
        assert all(secret not in logs for secret in [*public.values(), *private.values(), trace_token, *([isolation_token] if isolation_token else [])])
        print(json.dumps({"status": "pass", "platforms": options.platforms, "events_per_sdk": expected_events,
                          "checks": ["HTTPS SDK upload", "SDK rejects untrusted CA and hostname", "default-off consent and revoke", "prequeue privacy",
                                     "project isolation", "indexed session summary and timeline", "native request to durable backend trace",
                                     "SIGKILL recovery", "durable logical erase"] + getattr(options, "extra_checks", []),
                          "runtime": getattr(options, "runtime", "host JVM and/or macOS Swift"), "pilot": False}, indent=2))
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=8)
        for output in outputs:
            output.close()
        backend.shutdown()
        backend.server_close()
        thread.join(timeout=2)
        if redirect_sink:
            redirect_sink.shutdown(); redirect_sink.server_close(); redirect_thread.join(timeout=2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", choices=["android", "ios", "both"], default="both")
    parser.add_argument("--rum", type=Path, default=ROOT / "target/debug/artemis-rum")
    parser.add_argument("--traces", type=Path, default=ROOT / "target/debug/artemis-traces")
    parser.add_argument("--android", type=Path, default=ROOT / "sdk/android/collector-fixture/build/install/collector-fixture/bin/collector-fixture")
    parser.add_argument("--ios", type=Path, default=ROOT / "sdk/ios/.build/debug/ArtemisRUMCollectorFixture")
    options = parser.parse_args()
    options.platforms = ["android", "ios"] if options.platform == "both" else [options.platform]
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="artemis-rum-native-") as temporary:
        run(options, Path(temporary))
