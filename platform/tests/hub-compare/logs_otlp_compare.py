#!/usr/bin/env python3
"""Compare Artemis' OTLP log mapping with the hub's Loki 3.6.2 (`otlp_config`).

The hub's Loki indexes ten resource attributes (cluster, namespace, pod,
container, node, service_name, source, platform, project, env), keeps every
other resource and log attribute as structured metadata and drops log
attributes named `loki.*` (artemis-loki-config). Loki here runs that config
(loki.yaml); artemis-logs gets the same OTLP requests with its Loki-compatible
OTLP settings. Then the same LogQL runs on both and the answers are compared
like logs_compare.py: stream labels (with structured metadata, as Loki returns
them), time and line.

The requests have the artemis-sensor's shapes (crates/agent/src/otlp.rs, logs.rs,
cluster/mobile.rs, cluster/rum.rs) plus an SDK-shaped resource with scope,
severity, trace context and typed attributes.

  python3 -I tests/hub-compare/logs_otlp_compare.py [--bin target/debug] [--reference-only]
"""
import argparse
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from logs_compare import SERVICE_NAME_FIELDS, canonical, compare, start_loki  # noqa: E402
from metrics_compare import free_port, request, wait  # noqa: E402
from otlp_metrics_compare import attrs, fx64, ld, varint, vi  # noqa: E402

TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"
INDEX = ["cluster", "namespace", "pod", "container", "node", "service_name", "source", "platform", "project", "env"]


def any_value(v):
    if isinstance(v, bool):
        return vi(2, int(v))  # bool_value
    if isinstance(v, int):
        return vi(3, v)  # int_value
    if isinstance(v, float):
        return varint(4 << 3 | 1) + struct.pack("<d", v)  # double_value
    if isinstance(v, dict):
        return ld(6, b"".join(ld(1, ld(1, k.encode()) + ld(2, any_value(x))) for k, x in v.items()))
    return ld(1, str(v).encode())


def typed_attrs(tag, pairs):
    return b"".join(ld(tag, ld(1, k.encode()) + ld(2, any_value(v))) for k, v in pairs)


def record(t, body, attributes=(), severity=None, trace=None, observed=None):
    out = fx64(1, t)
    if severity:
        out += vi(2, severity[0]) + ld(3, severity[1].encode())
    out += ld(5, any_value(body)) + typed_attrs(6, attributes)
    if trace:
        out += ld(9, bytes.fromhex(trace[0])) + ld(10, bytes.fromhex(trace[1]))
    if observed:
        out += fx64(11, observed)
    return out


def resource_logs(resource, records, scope=None):
    scope_msg = b""
    if scope:
        scope_msg = ld(1, ld(1, scope[0].encode()) + (ld(2, scope[1].encode()) if scope[1] else b""))
    return ld(1, ld(1, attrs(1, resource)) + ld(2, scope_msg + b"".join(ld(2, r) for r in records)))


def requests(t0):
    """(body, what): one request per shape, records a millisecond apart."""
    out = []
    t = t0
    pod = [("cluster", "demo-shop-dev"), ("namespace", "shop"), ("pod", "web-1"), ("container", "web"),
           ("node", "aks-node-0"), ("service_name", "web"), ("project", "demo-shop"), ("env", "dev"),
           ("platform", "k8s")]
    lines = ["GET /health 200", '{"level":"error","msg":"db down"}', "level=warn msg=slow"]
    out.append((resource_logs(pod, [record(t + i * 10**6, line, [("filename", "/var/log/pods/shop_web-1/web/0.log"),
                                                                    ("stream", "stdout")], observed=t + 5 * 10**9)
                                    for i, line in enumerate(lines)]), "pod"))
    t += 10 * 10**6
    mobile = [("service_name", "demo-app"), ("service.name", "demo-app"), ("source", "mobile"),
              ("cluster", "demo-shop-dev"), ("project", "demo-shop"), ("env", "prod"), ("namespace", "artemis")]
    out.append((resource_logs(mobile, [record(t, "app started", [("kind", "lifecycle"), ("session.id", "s-1"),
                                                                 ("loki.format", "logfmt")]),
                                       record(t + 10**6, "crash", [("kind", "error"), ("os.version", "17")])]),
                "mobile"))
    t += 10 * 10**6
    rum = [("source", "rum"), ("cluster", "demo-shop-dev"), ("project", "demo-shop"), ("env", "prod"),
           ("namespace", "artemis")]
    out.append((resource_logs(rum, [record(t + i, f"rum line {i}", [("kind", "view")]) for i in range(2)]),
                "rum-without-app"))
    t += 10 * 10**6
    sdk = [("service.name", "checkout"), ("service.namespace", "shop"), ("k8s.pod.name", "checkout-1"),
           ("deployment.environment.name", "prod"), ("cluster", "demo-shop-dev")]
    out.append((resource_logs(sdk, [
        record(t, "order placed", [("order.id", 42), ("paid", True), ("amount", 12.5), ("http.route", "/order")],
               severity=(9, "INFO"), trace=("0af7651916cd43dd8448eb211c80319c", "b7ad6b7169203331")),
        record(t + 10**6, {"event": "checkout", "items": 3}, severity=(17, "ERROR")),
    ], scope=("io.opentelemetry.logback", "1.2.0")), "sdk"))
    t += 10 * 10**6
    bare = [("cluster", "demo-shop-dev"), ("namespace", "kube-system"), ("pod", "coredns-1"), ("container", "coredns")]
    out.append((resource_logs(bare, [record(t, "plugin/reload: Running configuration")]), "no-service"))
    t += 10 * 10**6
    # The agent's VM file logs: service_name from the file's name, no service.name.
    vm_file = [("cluster", "demo-shop-vm"), ("node", "vm-1"), ("platform", "vm"), ("project", "demo-shop"),
               ("source", "file"), ("service_name", "syslog")]
    out.append((resource_logs(vm_file, [record(t, "Nov 25 kernel: eth0 up", [("filename", "/host/var/log/syslog"),
                                                                            ("log.file.name", "syslog")])]),
                "vm-file"))
    return out


QUERIES = ['{cluster="demo-shop-dev"}', '{source="mobile"}', '{source="rum"}', '{namespace="shop"}',
           '{service_name="checkout"}', '{service_name="unknown_service"}', '{pod="coredns-1"}',
           '{cluster="demo-shop-dev"} | detected_level="error"', '{cluster="demo-shop-dev"} | kind="error"',
           '{cluster="demo-shop-dev"} | trace_id="0af7651916cd43dd8448eb211c80319c"',
           'sum by (service_name) (count_over_time({cluster="demo-shop-dev"}[10m]))',
           'sum by (source, env) (count_over_time({cluster="demo-shop-dev"}[10m]))', '{cluster="demo-shop-vm"}',
           'sum by (service_name) (count_over_time({platform="vm"}[10m]))']


def start_artemis(binary, root):
    data = os.path.join(root, "logs")
    os.makedirs(data, mode=0o700)
    bind, grpc, admin = free_port(), free_port(), free_port()
    cfg = os.path.join(root, "logs.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{admin}"',
            f'data_dir = "{data}"', "retention_secs = 1296000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8",
            "[limits]", f"index_labels = {json.dumps(INDEX)}",
            "[loki_compat]", "discover_log_levels = true", f"discover_service_name = {SERVICE_NAME_FIELDS}",
            'metadata_collision = "replace"',
            "[otlp]", 'mapping = "loki"', f"indexed_resource_attributes = {json.dumps(INDEX)}",
            'drop_log_attributes = "^loki\\\\..*"',
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "logs.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-logs"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-logs", proc)
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def difference(ref, art):
    """What differs, for a mismatch: series or entries only on one side, and points that differ."""
    (rk, rv), (ak, av) = ref, art
    if rk != ak:
        return {"kinds": [rk, ak]}
    if rk == "streams":
        return {"only_loki": [[dict(k[0]), k[1], k[2]] for k in rv - av][:5],
                "only_artemis": [[dict(k[0]), k[1], k[2]] for k in av - rv][:5]}
    out = {"only_loki": [dict(k) for k in set(rv) - set(av)], "only_artemis": [dict(k) for k in set(av) - set(rv)],
           "points": []}
    for k in set(rv) & set(av):
        a, b = dict(rv[k]), dict(av[k])
        for t in sorted(set(a) | set(b)):
            if a.get(t) != b.get(t):
                out["points"].append([dict(k), t, a.get(t), b.get(t)])
    out["points"] = out["points"][:10]
    return out


def run(base, headers, query, start_ns, end_ns):
    params = {"query": query, "start": start_ns, "end": end_ns, "limit": 100, "direction": "forward"}
    if query.startswith("sum"):
        params["step"] = 60
    status, body = request(f"{base}/loki/api/v1/query_range?{urllib.parse.urlencode(params)}", headers=headers)
    try:
        return status, json.loads(body)
    except ValueError:
        return status, {"error": body[:300].decode(errors="replace")}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--reference-only", action="store_true", help="print Loki's streams and stop")
    args = ap.parse_args()
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    proc = loki = None
    results, refused = [], []
    try:
        loki, loki_url = start_loki()
        if not args.reference_only:
            proc, art_url, art_headers = start_artemis(args.bin, root)
        t0 = (time.time_ns() - 120 * 10**9) // 10**6 * 10**6
        for body, what in requests(t0):
            status, resp = request(loki_url + "/otlp/v1/logs", data=body,
                                   headers={"Content-Type": "application/x-protobuf"})
            if status not in (200, 204):
                raise SystemExit(f"loki refused {what}: {status} {resp[:300]!r}")
            if proc is not None:
                status, resp = request(art_url + "/otlp/v1/logs", data=body,
                                       headers={"Content-Type": "application/x-protobuf", **art_headers})
                if status not in (200, 204):
                    refused.append({"request": what, "status": status, "body": resp[:300].decode(errors="replace")})
        time.sleep(3)
        # An end off the step grid: Loki moves it down to the grid (align_queries_with_step).
        start_ns, end_ns = t0 - 60 * 10**9, time.time_ns()
        for q in QUERIES:
            rs, rdoc = run(loki_url, {}, q, start_ns, end_ns)
            if args.reference_only:
                print("==", q, rs)
                for s in (rdoc.get("data") or {}).get("result") or []:
                    print("  ", s.get("stream") or s.get("metric"), [v[1] for v in s.get("values", [])][:4])
                continue
            as_, adoc = run(art_url, art_headers, q, start_ns, end_ns)
            if rs != 200:
                verdict = "ref_error"
            elif as_ != 200:
                verdict = "rejected"
            else:
                verdict = compare(canonical(rdoc), canonical(adoc))
            results.append({"query": q, "verdict": verdict,
                            "artemis_error": None if as_ == 200 else str(adoc.get("error", adoc))[:200],
                            **({"difference": difference(canonical(rdoc), canonical(adoc))}
                               if verdict == "mismatch" else {})})
        alive = proc is None or proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
        if loki is not None:
            subprocess.run(["docker", "rm", "-f", loki], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)
    if args.reference_only:
        return 0
    verdicts = {}
    for r in results:
        verdicts[r["verdict"]] = verdicts.get(r["verdict"], 0) + 1
    summary = {"loki": "grafana/loki:3.6.2", "window_ns": [start_ns, end_ns], "artemis_alive": alive, "requests_refused_by_artemis": refused,
               "verdicts": verdicts,
               "agree": f'{sum(r["verdict"] in ("match", "close") for r in results)}/{len(results)}'}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "logs-otlp.json"), "w") as f:
        json.dump({"summary": summary, "results": results}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))
    return 0 if not refused and all(r["verdict"] in ("match", "close") for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
