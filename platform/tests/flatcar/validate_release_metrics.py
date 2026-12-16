#!/usr/bin/env python3
"""Verify typed histogram durability and release rollback on a disposable Flatcar guest."""

import argparse
from contextlib import contextmanager
import hashlib
import http.client
import json
from pathlib import Path
import secrets
import shlex
import ssl
import struct
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests/integration"))
sys.path.insert(0, str(ROOT / "tests/kubernetes"))
from metrics_smoke import field, port
from fixtures import certs

UNITS = [f"artemis@{service}.service" for service in ("agent", "gateway", "metrics", "traces", "logs", "profiles")]
ADMIN = (8080, 8081, 9010, 9012, 9014, 9016)


def run(ssh, previous, candidate):
    def guest(*args, content=None, check=True):
        return subprocess.run(ssh + [shlex.join(args)], input=content, capture_output=True,
                              timeout=45, check=check)

    guest("sudo", "test", "-f", "/run/artemis-disposable-validation")
    assert guest("systemd-detect-virt").stdout.strip() == b"qemu"
    guest("sudo", "systemctl", "stop", *UNITS)
    guest("sudo", "/opt/artemis/install-release", "activate", candidate)
    client, writer = (secrets.token_urlsafe(32) for _ in range(2))
    data_name = "histogram-release-" + secrets.token_hex(6)

    def put(path, content):
        if isinstance(content, str):
            content = content.encode()
        guest("sudo", "sh", "-c", "umask 077; cat > " + shlex.quote(path), content=content)

    def sha(value):
        return hashlib.sha256(value.encode()).hexdigest()

    put("/etc/artemis/metrics.toml", f'''bind = "127.0.0.1:9009"
admin_bind = "127.0.0.1:9010"
data_dir = "{data_name}"
[[credentials]]
tenant = "release-validation"
token_sha256 = "{sha(writer)}"
access = "read_write"
''')
    put("/etc/artemis/agent.toml", f'''[server]
bind = "127.0.0.1:8080"
[metrics]
exporter_url = "https://localhost:4318/v1/metrics"
exporter_token_env = "ARTEMIS_RELEASE_CLIENT"
exporter_ca_file = "/run/credentials/artemis@agent.service/ca.crt"
spool_dir = "{data_name}-spool"
[metrics.limits]
flush_interval_ms = 100
export_attempts = 1
''')
    put("/etc/artemis/agent.env", f"ARTEMIS_RELEASE_CLIENT={client}\n")
    put("/etc/artemis/gateway.env", f"ARTEMIS_RELEASE_WRITER={writer}\n")
    put("/etc/artemis/gateway.toml", f'''bind = "127.0.0.1:4318"
admin_bind = "127.0.0.1:8081"
[tls]
cert_file = "/run/credentials/artemis@gateway.service/tls.crt"
key_file = "/run/credentials/artemis@gateway.service/tls.key"
[[tenants]]
id = "release-validation"
token_sha256 = "{sha(client)}"
upstream_token_env = "ARTEMIS_RELEASE_WRITER"
[tenants.routes]
"/v1/metrics" = "http://127.0.0.1:9009/v1/metrics"
''')

    forwarded = {}
    for remote in (*ADMIN, 4318, 9009):
        local = port()
        while local in forwarded.values():
            local = port()
        forwarded[remote] = local

    @contextmanager
    def tunnel():
        rules = [arg for remote, local in forwarded.items() for arg in ("-L", f"127.0.0.1:{local}:127.0.0.1:{remote}")]
        process = subprocess.Popen(ssh[:-1] + ["-N", "-o", "ExitOnForwardFailure=yes", *rules, ssh[-1]],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=5)

    def request(remote, path, body=None, token=None):
        connection = http.client.HTTPConnection("127.0.0.1", forwarded[remote], timeout=3)
        headers = {"Content-Type": "application/x-protobuf"} if body is not None else {}
        if token:
            headers["Authorization"] = "Bearer " + token
        try:
            connection.request("POST" if body is not None else "GET", path, body, headers)
            response = connection.getresponse()
            return response.status, response.read()
        finally:
            connection.close()

    def wait(check, description, seconds=90):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                if check():
                    return
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.2)
        raise AssertionError(description)

    def ready():
        for number in ADMIN:
            wait(lambda: request(number, "/readyz")[0] == 200, f"readiness {number}")

    with tempfile.TemporaryDirectory(prefix="artemis-release-pki-") as directory:
        root = Path(directory)
        certs(root, "localhost")
        for source, destination in [("ca.crt", "agent.ca.crt"), ("tls.crt", "gateway.tls.crt"), ("tls.key", "gateway.tls.key")]:
            put("/etc/artemis/" + destination, (root / source).read_bytes())
        for service in ("agent", "gateway"):
            dropin = f"/etc/systemd/system/artemis@{service}.service.d"
            guest("sudo", "install", "-d", "-m", "0755", dropin)
            guest("sudo", "install", "-m", "0644", f"/opt/artemis/current/systemd/{service}-tls.conf", dropin + "/tls.conf")
        guest("sudo", "systemctl", "daemon-reload")
        guest("sudo", "systemctl", "enable", *UNITS)
        guest("sudo", "systemctl", "start", *(unit for unit in UNITS if unit != "artemis@gateway.service"))
        stamp = time.time_ns()
        point = b"\x11" + struct.pack("<Q", stamp - 1) + b"\x19" + struct.pack("<Q", stamp)
        point += b"\x21" + struct.pack("<Q", 3) + b"\x29" + struct.pack("<d", 32)
        point += field(6, struct.pack("<QQQQ", 0, 2, 1, 0)) + field(7, struct.pack("<ddd", 0, 10, 50))
        point += b"\x59" + struct.pack("<d", 3) + b"\x61" + struct.pack("<d", 20)
        histogram = field(1, point) + b"\x10\x02"
        metric = field(1, b"release_latency") + field(3, b"ms") + field(9, histogram)
        body = field(1, field(2, field(2, metric)))

        def value(expression):
            path = "/api/v1/query?" + urlencode({"query": expression, "time": f"{stamp / 1e9 + 1:.9f}"})
            status, data = request(9009, path, token=writer)
            assert status == 200, data
            return json.loads(data)["data"]["result"]

        def verify(quantile=True):
            for suffix, expected in [("count", 3), ("sum", 32), ("min", 3), ("max", 20)]:
                rows = value("release_latency_" + suffix)
                assert len(rows) == 1 and float(rows[0]["value"][1]) == expected, rows
            rows = value("release_latency_bucket")
            assert {row["metric"]["le"]: float(row["value"][1]) for row in rows} == {"0": 0, "10": 2, "50": 3, "+Inf": 3}, rows
            if quantile:
                rows = value("histogram_quantile(0.5, release_latency_bucket)")
                assert len(rows) == 1 and float(rows[0]["value"][1]) == 7.5, rows

        with tunnel():
            wait(lambda: request(8080, "/healthz")[0] == 200, "agent health")
            assert request(8080, "/v1/metrics", body)[0] == 200
            guest("sudo", "systemctl", "kill", "--kill-whom=main", "--signal=SIGKILL", "artemis@agent.service")
            guest("sudo", "systemctl", "stop", "artemis@agent.service")
            guest("sudo", "systemctl", "start", "artemis@gateway.service", "artemis@agent.service")
            ready()
            wait(lambda: bool(value("release_latency_count")), "spool replay")
            verify()
            assert b"artemis_recovered_samples_total 1\n" in request(8080, "/metrics")[1]
            context = ssl.create_default_context(cafile=str(root / "ca.crt"))
            conn = http.client.HTTPSConnection("localhost", forwarded[4318], context=context, timeout=3)
            try:
                conn.request("POST", "/v1/metrics", body, {"Content-Type": "application/x-protobuf"})
                response = conn.getresponse()
                response.read()
                assert response.status == 401
            finally:
                conn.close()
            for unit in UNITS:
                properties = guest("systemctl", "show", unit, "-p", "DynamicUser", "-p", "CPUQuotaPerSecUSec", "-p", "MemoryMax", "-p", "TasksMax").stdout.decode()
                assert "DynamicUser=yes" in properties and "MemoryMax=536870912" in properties and "TasksMax=64" in properties and "CPUQuotaPerSecUSec=1s" in properties, properties
            guest("sudo", "systemctl", "restart", "artemis@metrics.service")
            ready()
            verify()

        old_boot = guest("cat", "/proc/sys/kernel/random/boot_id").stdout
        guest("sudo", "systemctl", "reboot", check=False)

        def rebooted():
            result = guest("cat", "/proc/sys/kernel/random/boot_id", check=False)
            return result.returncode == 0 and result.stdout.strip() and result.stdout != old_boot

        wait(rebooted, "guest reboot", seconds=240)
        with tunnel():
            ready()
            verify()
            guest("sudo", "systemctl", "stop", *UNITS)
            guest("sudo", "/opt/artemis/install-release", "activate", previous)
            guest("sudo", "systemctl", "start", "artemis@metrics.service")
            wait(lambda: request(9010, "/readyz")[0] == 200, "rollback backend")
            verify(quantile=False)
            guest("sudo", "systemctl", "stop", "artemis@metrics.service")
            guest("sudo", "/opt/artemis/install-release", "activate", candidate)
            guest("sudo", "systemctl", "start", *UNITS)
            ready()
            verify()
        print(json.dumps({"architecture": guest("uname", "-m").stdout.decode().strip(),
                          "kernel": guest("uname", "-r").stdout.decode().strip(),
                          "candidate": candidate, "previous": previous,
                          "histogram_spool_sigkill_replay": True, "tls_gateway": True,
                          "resource_controls": True, "backend_restart": True,
                          "guest_reboot": True, "previous_release_reads_new_histogram_components": True,
                          "candidate_reactivated": True}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ssh-config", required=True)
    parser.add_argument("host")
    parser.add_argument("previous")
    parser.add_argument("candidate")
    args = parser.parse_args()
    run(["ssh", "-F", args.ssh_config, "-o", "BatchMode=yes", args.host], args.previous, args.candidate)
