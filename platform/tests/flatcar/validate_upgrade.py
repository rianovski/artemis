#!/usr/bin/env python3
"""Exercise native release activation and durable data on a disposable Flatcar guest."""

import argparse
import hashlib
import http.client
import json
from pathlib import Path
import secrets
import shlex
import subprocess
import sys
import time


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "integration"))
from metrics_smoke import port
from storage_backup import fixture


PORTS = {"metrics": (9009, 9010), "traces": (9011, 9012),
         "logs": (9013, 9014), "profiles": (9015, 9016)}
SERVICES = ("agent", "gateway", *PORTS)
UNITS = tuple(f"artemis@{service}.service" for service in SERVICES)
INSTALLER = "/opt/artemis/install-release"


def run(ssh, previous, candidate):
    def guest(*args, input_text=None, check=True):
        return subprocess.run(ssh + [shlex.join(args)], input=input_text, text=True,
                              capture_output=True, timeout=45, check=check)

    guest("sudo", "test", "-f", "/run/artemis-disposable-validation")
    guest("sudo", "systemctl", "stop", *UNITS)
    guest("sudo", INSTALLER, "activate", previous)

    token = secrets.token_urlsafe(32)
    verifier = hashlib.sha256(token.encode()).hexdigest()
    data_dir = f"upgrade-validation-{secrets.token_hex(6)}"
    for kind, (ingest, admin) in PORTS.items():
        config = f'''bind = "127.0.0.1:{ingest}"
admin_bind = "127.0.0.1:{admin}"
data_dir = "{data_dir}"
maintenance_interval_secs = 3600

[[credentials]]
tenant = "upgrade-validation"
token_sha256 = "{verifier}"
access = "read_write"
'''
        guest("sudo", "bash", "-c", f"umask 077; cat > /etc/artemis/{kind}.toml", input_text=config)

    forwarded = {}
    for remote in (item for pair in PORTS.values() for item in pair):
        local = port()
        while local in forwarded.values():
            local = port()
        forwarded[remote] = local
    rules = [arg for remote, local in forwarded.items()
             for arg in ("-L", f"127.0.0.1:{local}:127.0.0.1:{remote}")]
    tunnel = subprocess.Popen(ssh[:-1] + ["-N", "-o", "ExitOnForwardFailure=yes", *rules, ssh[-1]])
    now = time.time_ns()
    records = {
        kind: fixture(kind, forwarded[ingest], token, now)
        for kind, (ingest, _) in PORTS.items()
    }

    def start():
        guest("sudo", "systemctl", "start", *UNITS)
        for _, admin in PORTS.values():
            for _ in range(80):
                if tunnel.poll() is not None:
                    raise RuntimeError("SSH forwarding stopped")
                conn = http.client.HTTPConnection("127.0.0.1", forwarded[admin], timeout=1)
                try:
                    conn.request("GET", "/readyz")
                    response = conn.getresponse()
                    response.read()
                    if response.status == 200:
                        break
                except OSError:
                    pass
                finally:
                    conn.close()
                time.sleep(0.1)
            else:
                raise RuntimeError(f"Service at admin port {admin} did not become ready")

    def switch(release):
        guest("sudo", "systemctl", "stop", *UNITS)
        guest("sudo", INSTALLER, "activate", release)
        assert guest("readlink", "/opt/artemis/current").stdout.strip() == f"releases/{release}"
        start()

    try:
        guest("sudo", "systemctl", "enable", *UNITS)
        start()
        denied = guest("sudo", INSTALLER, "activate", candidate, check=False)
        assert denied.returncode != 0 and "before activating" in denied.stderr
        assert guest("readlink", "/opt/artemis/current").stdout.strip() == f"releases/{previous}"
        for write, read in records.values():
            write(0)
            write(1)
            read()
        switch(candidate)
        for unit in UNITS:
            link = guest("readlink", f"/etc/systemd/system/multi-user.target.wants/{unit}").stdout.strip()
            assert link == "/etc/systemd/system/artemis@.service", (unit, link)
        for _, read in records.values():
            read()
        switch(previous)
        for kind, (_, read) in records.items():
            read()
            print(json.dumps({"backend": kind, "records": 2, "upgrade": "pass", "rollback": "pass"}))
        print(json.dumps({"live_activation_rejected": True, "stable_boot_links": True,
                          "previous": previous, "candidate": candidate}))
    finally:
        tunnel.terminate()
        tunnel.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ssh-config", required=True)
    parser.add_argument("host")
    parser.add_argument("previous")
    parser.add_argument("candidate")
    options = parser.parse_args()
    run(["ssh", "-F", options.ssh_config, "-o", "BatchMode=yes", options.host],
        options.previous, options.candidate)
