#!/usr/bin/env python3
"""Verify private Kind traffic, TLS, tenant routing and recovered telemetry."""

import argparse
from functools import lru_cache
import gzip
import hashlib
import http.client
import json
import os
from pathlib import Path
import socket
import ssl
import struct
import time
from urllib.parse import urlencode

from logs_smoke import otlp as log_otlp
from metrics_smoke import field, remote_write
from profiles_smoke import cpu_profile
from traces_smoke import make_trace

GATEWAY = "artemis-gateway.artemis.svc.cluster.local"
CA = "/trust/ca.crt"
STATE = Path("/state/seed.json")
TARGETS = {"metrics": ("artemis-metrics", 9009), "traces": ("artemis-traces", 9011),
           "logs": ("artemis-logs", 9013), "profiles": ("artemis-profiles", 9015),
           "agent": ("artemis-agent", 8080), "gateway": (GATEWAY, 4318)}
PROTO = {"Content-Type": "application/x-protobuf"}
REMOTE_WRITE = PROTO | {"Content-Encoding": "snappy", "X-Prometheus-Remote-Write-Version": "0.1.0"}
PROFILE_CONTENT = {"Content-Type": "application/octet-stream"}


def token(tenant, role):
    return os.environ[f"{tenant.upper()}_{role.upper()}"]


@lru_cache
def trusted_context():
    return ssl.create_default_context(cafile=CA)


def request(target, path, body=None, bearer=None, headers=None, context=None):
    host, port = TARGETS[target]
    options = dict(headers or {})
    if bearer:
        options["Authorization"] = "Bearer " + bearer
    if target == "gateway":
        connection = http.client.HTTPSConnection(host, port, timeout=18, context=context or trusted_context())
    else:
        connection = http.client.HTTPConnection(host, port, timeout=12)
    try:
        connection.request("GET" if body is None else "POST", path, body, options)
        response = connection.getresponse()
        payload = response.read(8_388_609)
        assert len(payload) <= 8_388_608
        return response.status, payload
    finally:
        connection.close()


def ok(result, expected=200):
    status, body = result
    assert status == expected, (status, body[:400])
    return body


def metric_otlp(now, value):
    point = b"\x19" + struct.pack("<Q", now) + b"\x31" + struct.pack("<q", value)
    gauge = field(5, field(1, point))
    metric = field(1, b"artemis_kind_agent_fixture") + gauge
    return field(1, field(2, field(2, metric)))


def metric_values(tenant, selector, now):
    at = now // 1_000_000_000 + 2
    path = "/api/v1/query?" + urlencode({"query": selector, "time": str(at)})
    result = json.loads(ok(request("metrics", path, bearer=token(tenant, "reader"))))
    return [float(value) for row in result["data"]["result"] for _, value in row["values"]]


def trace_lookup(tenant, trace_id):
    return request("traces", "/api/traces/" + trace_id, bearer=token(tenant, "reader"))


def log_values(tenant, now, end):
    query = urlencode({"query": '{service_name="checkout-otlp"}', "start": now,
                       "end": end, "direction": "forward"})
    payload = json.loads(ok(request("logs", "/loki/api/v1/query_range?" + query,
                                    bearer=token(tenant, "reader"))))
    return [row for stream in payload["data"]["result"] for row in stream["values"]]


def profiles(tenant, now, end):
    path = "/api/v1/profiles?" + urlencode({"start_ns": now, "end_ns": end, "limit": 256})
    return json.loads(ok(request("profiles", path, bearer=token(tenant, "reader"))))["profiles"]


def verify(state):
    now = state["now"]
    assert metric_values("alpha", "artemis_kind_agent_fixture[5s]", now) == [11.0]
    assert metric_values("beta", "artemis_kind_agent_fixture[5s]", now) == []
    for index, tenant in enumerate(("alpha", "beta")):
        other = "beta" if tenant == "alpha" else "alpha"
        timestamp = now + index * 1_000_000
        assert metric_values(tenant, "crash_probe[5s]", now) == [float(index + 22)]
        trace_id = state["trace_ids"][tenant]
        trace = json.loads(ok(trace_lookup(tenant, trace_id)))
        names = sorted(span["name"] for batch in trace["batches"] for scope in batch["scopeSpans"]
                       for span in scope["spans"])
        assert names == [f"durable-{1001 + index}-{span}" for span in range(1, 5)]
        assert trace_lookup(other, trace_id)[0] == 404
        logs = log_values(tenant, now, now + 2_000_000)
        assert len(logs) == 1 and logs[0][:2] == [str(timestamp), "checkout from OTLP"], logs
        rows = profiles(tenant, now, now + 2_000_000)
        assert len(rows) == 1 and rows[0]["time_nanos"] == str(timestamp), rows
        download = "/api/v1/profiles/" + rows[0]["id"]
        raw = gzip.decompress(ok(request("profiles", download, bearer=token(tenant, "reader"))))
        assert hashlib.sha256(raw).hexdigest() == state["profile_sha256"][tenant]
        assert request("profiles", download, bearer=token(other, "reader"))[0] == 404
    return {"agent_tls_pipeline": True, "durable_backends": 4, "tenant_isolation": True}


def seed():
    now = time.time_ns() // 1_000_000 * 1_000_000
    payload = metric_otlp(now, 11)
    assert request("gateway", "/v1/metrics", payload, headers=PROTO)[0] == 401
    assert request("gateway", "/v1/metrics", payload, token("alpha", "client"),
                   PROTO | {"X-Scope-OrgID": "beta"})[0] == 403
    try:
        request("gateway", "/v1/metrics", payload, token("alpha", "client"),
                PROTO, context=ssl.create_default_context())
    except ssl.SSLCertVerificationError:
        pass
    else:
        raise AssertionError("the untrusted gateway CA was accepted")
    with socket.create_connection((GATEWAY, 4318), timeout=3) as connection:
        wrong_name = ssl.create_default_context(cafile=CA)
        try:
            wrong_name.wrap_socket(connection, server_hostname="wrong.artemis.svc.cluster.local")
        except ssl.SSLCertVerificationError:
            pass
        else:
            raise AssertionError("the wrong gateway hostname was accepted")
    plaintext = http.client.HTTPConnection(GATEWAY, 4318, timeout=4)
    try:
        plaintext.request("GET", "/")
        plaintext.getresponse()
    except (OSError, http.client.HTTPException):
        pass
    else:
        raise AssertionError("TLS listener accepted plaintext HTTP")
    finally:
        plaintext.close()
    ok(request("agent", "/v1/metrics", payload, headers=PROTO))
    deadline = time.monotonic() + 20
    while not metric_values("alpha", "artemis_kind_agent_fixture[5s]", now):
        assert time.monotonic() < deadline, "agent export did not reach the backend"
        time.sleep(0.1)
    state = {"now": now, "trace_ids": {}, "profile_sha256": {}}
    for index, tenant in enumerate(("alpha", "beta")):
        timestamp = now + index * 1_000_000
        client = token(tenant, "client")
        metrics = remote_write([(timestamp // 1_000_000, float(index + 22))])
        ok(request("gateway", "/api/v1/write", metrics, client, REMOTE_WRITE), 204)
        assert request("metrics", "/api/v1/write", metrics, token(tenant, "reader"), REMOTE_WRITE)[0] == 403
        trace_id, trace = make_trace(1001 + index, timestamp)
        ok(request("gateway", "/v1/traces", gzip.compress(trace), client, PROTO | {"Content-Encoding": "gzip"}))
        state["trace_ids"][tenant] = trace_id
        ok(request("gateway", "/v1/logs", log_otlp(timestamp), client, PROTO))
        profile = cpu_profile(timestamp, 1_000_000 * (index + 1))
        path = "/api/v1/profiles?name=process_cpu&service_name=kube-probe"
        ok(request("profiles", path, gzip.compress(profile), token(tenant, "profile"), PROFILE_CONTENT))
        state["profile_sha256"][tenant] = hashlib.sha256(profile).hexdigest()
    result = verify(state)
    STATE.write_text(json.dumps(state))
    return result | {"tls_ca_rejected": True, "tls_hostname_rejected": True,
                     "tls_plaintext_rejected": True, "credential_checks": True}


def denied():
    for target in ("gateway", "metrics"):
        host, port = TARGETS[target]
        assert socket.getaddrinfo(host, port), target
        try:
            with socket.create_connection((host, port), timeout=2):
                raise AssertionError(f"unlabeled pod connected to {target}")
        except OSError:
            pass
    return {"network_policy_denied_targets": ["gateway", "metrics"]}


def outage():
    now = time.time_ns()
    metrics = remote_write([(now // 1_000_000, 99.0)])
    status, _ = request("gateway", "/api/v1/write", metrics, token("alpha", "client"), REMOTE_WRITE)
    assert status == 502, status
    trace_id, trace = make_trace(9001, now)
    ok(request("gateway", "/v1/traces", trace, token("beta", "client"), PROTO))
    assert trace_lookup("beta", trace_id)[0] == 200
    return {"metrics_unavailable": status, "unaffected_beta_trace": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", choices=["seed", "verify", "denied", "outage"])
    mode = parser.parse_args().phase
    if mode == "verify":
        result = verify(json.loads(STATE.read_text()))
    else:
        result = {"seed": seed, "denied": denied, "outage": outage}[mode]()
    print(json.dumps(result))


if __name__ == "__main__":
    main()
