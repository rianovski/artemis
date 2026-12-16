#!/usr/bin/env python3
"""Create local Kind validation credentials, TLS material and service configs."""

import argparse
import hashlib
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

GATEWAY_DNS = "artemis-gateway.artemis.svc.cluster.local"
BACKENDS = {"metrics": (9009, 9010, None), "traces": (9011, 9012, 4317),
            "logs": (9013, 9014, 4319), "profiles": (9015, 9016, None)}


def certs(root, dns=GATEWAY_DNS):
    with tempfile.TemporaryDirectory(prefix="artemis-ca-") as directory:
        scratch = Path(directory)
        key = scratch / "ca.key"
        csr = scratch / "gateway.csr"
        extensions = scratch / "server.ext"
        extensions.write_text(f"""basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid,issuer
subjectAltName=DNS:{dns},DNS:artemis-gateway.artemis.svc,DNS:artemis-gateway
""")
        commands = [
            ["req", "-new", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
             "-sha256", "-days", "3", "-subj", "/CN=Artemis Kind test CA", "-keyout", key, "-out", root / "ca.crt",
             "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign",
             "-addext", "subjectKeyIdentifier=hash"],
            ["req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-sha256",
             "-subj", "/CN=" + dns, "-keyout", root / "tls.key", "-out", csr],
            ["x509", "-req", "-in", csr, "-CA", root / "ca.crt", "-CAkey", key, "-CAserial", scratch / "ca.srl",
             "-CAcreateserial", "-days", "3", "-sha256", "-extfile", extensions, "-out", root / "tls.crt"],
        ]
        for command in commands:
            subprocess.run(["openssl", *command], check=True, capture_output=True)


def sha(token):
    return hashlib.sha256(token.encode()).hexdigest()


def create(root):
    os.umask(0o077)
    root.mkdir(mode=0o700)
    for folder in ("config", "upstreams", "probe", "agent"):
        (root / folder).mkdir(mode=0o700)
    tokens = {}
    for tenant in ("alpha", "beta"):
        tokens[tenant] = {role: secrets.token_urlsafe(32) for role in ("client", "writer", "reader", "profile")}
        (root / "upstreams" / f"ARTEMIS_UPSTREAM_{tenant.upper()}").write_text(tokens[tenant]["writer"])
        for role in ("client", "reader", "profile"):
            (root / "probe" / f"{tenant.upper()}_{role.upper()}").write_text(tokens[tenant][role])
    (root / "agent" / "token").write_text(tokens["alpha"]["client"])
    certs(root)
    (root / "config" / "agent.toml").write_text(f'''[server]
bind = "0.0.0.0:8080"
allow_remote_metrics = true

[metrics]
exporter_url = "https://{GATEWAY_DNS}:4318/v1/metrics"
exporter_token_env = "ARTEMIS_EXPORT_TOKEN"
exporter_ca_file = "/etc/artemis/trust/ca.crt"

[metrics.limits]
flush_interval_ms = 50
''')
    gateway = '''bind = "0.0.0.0:4318"
admin_bind = "127.0.0.1:8081"
allow_remote_ingress = true
allow_insecure_http = true
audit_log = true

[tls]
cert_file = "/etc/artemis/tls/tls.crt"
key_file = "/etc/artemis/tls/tls.key"
max_connections = 128
'''
    for tenant, keys in tokens.items():
        gateway += f'''
[[tenants]]
id = "{tenant}"
token_sha256 = "{sha(keys["client"])}"
upstream_token_env = "ARTEMIS_UPSTREAM_{tenant.upper()}"
requests_per_second = 150
burst = 32
max_inflight_requests = 16
queue_items = 32
queue_bytes = 4194304

[tenants.routes]
"/v1/metrics" = "http://artemis-metrics:9009/v1/metrics"
"/api/v1/write" = "http://artemis-metrics:9009/api/v1/write"
"/v1/traces" = "http://artemis-traces:9011/v1/traces"
"/v1/logs" = "http://artemis-logs:9013/v1/logs"
'''
    (root / "config" / "gateway.toml").write_text(gateway)
    for kind, (data, admin, grpc) in BACKENDS.items():
        config = f'''bind = "0.0.0.0:{data}"
admin_bind = "127.0.0.1:{admin}"
allow_remote_ingress = true
data_dir = "/var/lib/artemis/{kind}"
retention_secs = 86400
maintenance_interval_secs = 3600
'''
        if grpc:
            config += f'grpc_bind = "127.0.0.1:{grpc}"\n'
        for tenant, keys in tokens.items():
            writer = keys["profile" if kind == "profiles" else "writer"]
            for access, token in (("write", writer), ("read", keys["reader"])):
                config += f'''
[[credentials]]
tenant = "{tenant}"
token_sha256 = "{sha(token)}"
access = "{access}"
'''
        (root / "config" / f"{kind}.toml").write_text(config)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    create(parser.parse_args().output)
