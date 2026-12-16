#!/usr/bin/env python3
"""Traces at the hub's rate with sealing on (R4 T5c).

Pushes OTLP/protobuf to artemis-traces at the hub's rate (531 spans a
second, ~700 bytes a span) for a while, then reports what sealing costs:
push latency (a seal is written under the engine lock), resident memory,
blocks, bytes on disk per span, and query latencies over the whole window.
For the last two minutes a reader runs an hour-long TraceQL metrics query
and a search over and over, so pushes show whether reads hold up writes.

Every trace has four spans over two services, like hubgen's; a third of
the traces send their last span one push later, as agents that flush on a
timer do, so some traces are sealed before their last span arrives. Trace
and span IDs and some attribute values are random, so the bytes-per-span
figure is on the pessimistic side.

  python3 -I tests/hub-compare/traces_load.py [--rate 531] [--minutes 20]
      [--bin target/release]
"""
import argparse
import hashlib
import json
import os
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import hubgen  # noqa: E402
import logs_load as ll  # noqa: E402
from metrics_compare import free_port, wait  # noqa: E402
from traces_compare import RESOURCE_INDEX, SPAN_INDEX, toml_list  # noqa: E402

TOKEN = "traces-load-" + os.urandom(16).hex()
SERVICES = ["checkout", "payments", "catalog", "search", "auth", "orders", "gateway", "cart",
            "chat-gateway", "chat-backend", "be-auth-idp", "be-demo-app"]
CLUSTERS = [("auth-prod", "auth-prod"), ("lab", "demo"), ("demo-shop-dev", "demo-shop-dev"),
            ("aureva-dev", "aureva-dev"), ("daicast-prod", "daicast-prod")]
ROUTES = ["/api/orders/{id}", "/api/cart/{id}", "/healthz", "/api/pay/{id}", "/api/v1/search"]


def start(binary, root, seal_bytes, seal_idle):
    data = os.path.join(root, "traces")
    os.makedirs(data, mode=0o700)
    bind, grpc, admin = free_port(), free_port(), free_port()
    cfg = os.path.join(root, "traces.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{admin}"',
            f'data_dir = "{data}"', "retention_secs = 1296000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8", "sampling_ppm = 1000000",
            "service_graph_enabled = true", "[logging]", 'level = "debug"',
            "[limits]", "max_tenant_spans = 100000", "max_total_spans = 200000", "max_query_spans = 20000000",
            "max_tenant_bytes = 134217728", "max_total_bytes = 268435456", "max_wal_bytes = 268435456",
            f"seal_bytes = {seal_bytes}", f"seal_idle_secs = {seal_idle}",
            "[indexes]", f"resource_attributes = {toml_list(RESOURCE_INDEX)}",
            f"span_attributes = {toml_list(SPAN_INDEX)}",
            "[[credentials]]", 'tenant = "hub"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "traces.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-traces"), "--config", cfg],
                            stdout=log, stderr=subprocess.STDOUT)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-traces", proc)
    return proc, f"http://127.0.0.1:{bind}", f"http://127.0.0.1:{admin}", data


def trace(rng, t0):
    """One trace: (spans now, span sent late), each as (resource, span bytes)."""
    w = rng.randrange(len(CLUSTERS))
    cluster, project = CLUSTERS[w]
    si = rng.randrange(len(SERVICES))
    service, peer = SERVICES[si], SERVICES[(si + 1 + rng.randrange(3)) % len(SERVICES)]
    tid = rng.getrandbits(128).to_bytes(16, "big")
    ids = [rng.getrandbits(64).to_bytes(8, "big") for _ in range(4)]
    dur = int(rng.expovariate(1 / 120) * 10**6) + 10 * 10**6
    route = rng.choice(ROUTES).format(id=rng.randrange(10**6))
    code = rng.choice([200, 200, 200, 200, 201, 204, 404, 500, 503])
    failed = code >= 500
    pod = f"{service}-{rng.randrange(6)}-{rng.getrandbits(20):05x}"
    res = {"k8s.cluster.name": cluster, "artemis.project": project, "service.name": service,
           "service.version": f"1.{rng.randrange(4)}.0",
           "deployment.environment.name": "prod" if "prod" in project else "dev",
           "telemetry.sdk.language": ["go", "java", "python", "dotnet", "nodejs"][si % 5], "k8s.pod.name": pod,
           "host.name": f"node-{rng.randrange(40)}"}
    err = "upstream failed" if failed else None
    server = hubgen._span(tid, ids[0], None, f"GET {route.split('/')[2] if route.count('/') > 1 else route}",
                          "server", t0, t0 + dur,
                          {"http.route": route.rsplit("/", 1)[0] if "{" not in route else route,
                           "url.path": route, "http.request.method": "GET", "http.response.status_code": code,
                           "server.address": f"{service}.svc", "server.port": 8080,
                           "client.address": f"10.{rng.randrange(256)}.{rng.randrange(256)}.{rng.randrange(256)}",
                           "user_agent.original": rng.choice(["Mozilla/5.0 (Windows NT 10.0) Chrome/131.0",
                                                              "okhttp/4.12.0", "Dart/3.5 (dart:io)"]),
                           "artemis.http.host": f"{service}.example", "request.id": f"{rng.getrandbits(96):024x}"}, err)
    db = hubgen._span(tid, ids[1], ids[0], "SELECT orders", "client", t0 + 10**6, t0 + dur // 3,
                      {"db.system": "postgresql", "db.system.name": "postgresql", "db.operation.name": "SELECT",
                       "db.namespace": "shop",
                       "db.statement": f"SELECT * FROM orders WHERE id = {rng.randrange(10**7)} AND status = ?",
                       "server.address": "pg.svc", "server.port": 5432, "network.peer.address": "10.1.0.5"})
    call = hubgen._span(tid, ids[2], ids[0], "POST", "client", t0 + dur // 3, t0 + dur - 10**6,
                        {"http.request.method": "POST", "http.response.status_code": code,
                         "server.address": f"{peer}.svc", "server.port": 8080, "network.peer.address": "10.2.0.9",
                         "artemis.http.host": f"{peer}.example"}, err)
    peer_res = {**res, "service.name": peer, "k8s.pod.name": f"{peer}-{rng.randrange(6)}"}
    peer_server = hubgen._span(tid, ids[3], ids[2], "POST /internal", "server", t0 + dur // 3 + 10**6,
                               t0 + dur - 2 * 10**6,
                               {"http.route": "/internal", "http.response.status_code": code,
                                "server.address": f"{peer}.svc", "server.port": 8080}, err)
    return [(res, [server, db, call])], (peer_res, [peer_server]), tid


def push(url, body):
    req = urllib.request.Request(url + "/v1/traces", data=body, method="POST",
                                 headers={"Content-Type": "application/x-protobuf",
                                          "Authorization": f"Bearer {TOKEN}"})
    began = time.monotonic()
    with urllib.request.urlopen(req, timeout=120) as r:
        r.read()
    return time.monotonic() - began


def get(url, path, params=None):
    query = f"?{urllib.parse.urlencode(params)}" if params else ""
    req = urllib.request.Request(f"{url}{path}{query}", headers={"Authorization": f"Bearer {TOKEN}"})
    began = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=300) as r:
            doc = json.loads(r.read())
    except urllib.error.HTTPError as error:
        return round(time.monotonic() - began, 3), f"HTTP {error.code}: {error.read().decode()[:120]}"
    if "traces" in doc:
        size = len(doc["traces"])
    elif "series" in doc:
        size = len(doc["series"])
    elif "batches" in doc or "resourceSpans" in doc or "trace" in doc:
        spans = doc.get("batches") or doc.get("resourceSpans") or doc.get("trace", {}).get("resourceSpans", [])
        size = sum(len(s.get("spans", [])) for b in spans for s in b.get("scopeSpans", b.get("instrumentationLibrarySpans", [])))
    else:
        size = len(doc)
    return round(time.monotonic() - began, 3), size


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rate", type=int, default=531, help="spans per second")
    ap.add_argument("--minutes", type=float, default=20)
    ap.add_argument("--seal-bytes", type=int, default=134217728)
    ap.add_argument("--seal-idle", type=int, default=30)
    ap.add_argument("--speedup", type=float, default=1,
                    help="data time per wall-clock second (spans per wall-clock second stay --rate)")
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "release"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--server-log", help="copy artemis-traces' log here before cleaning up")
    args = ap.parse_args()
    rng = random.Random(11)
    root = tempfile.mkdtemp(prefix="artemis-traces-load-")
    os.chmod(root, 0o700)
    proc = None
    try:
        proc, url, admin, data = start(args.bin, root, args.seal_bytes, args.seal_idle)
        traces_per_push = max(1, args.rate // 4)  # a second's spans, pushed together
        t0 = time.monotonic()
        # With --speedup the data starts far enough back to end near now.
        data_start = time.time_ns() - int(args.minutes * 60 * max(args.speedup - 1, 0) * 10**9)

        def data_now():
            return data_start + int((time.monotonic() - t0) * args.speedup * 10**9)

        latencies, busy_latencies, busy_queries, rss = [], [], [], []
        spans = raw = n = refused = 0
        lag = 0.0
        late, sampled, refusals = [], [], set()
        deadline = t0 + args.minutes * 60
        busy, stop_reader = threading.Event(), threading.Event()

        def reader():
            while not stop_reader.wait(0.2):
                end_s = data_now() // 10**9
                if end_s <= data_start // 10**9:
                    continue
                busy_queries.append(get(url, "/api/metrics/query_range", {
                    "q": '{ resource.service.name = "checkout" } | quantile_over_time(duration, .9) by (span.http.route)',
                    "start": max(data_start // 10**9, end_s - 3600), "end": end_s, "step": "60s"}))
                busy_queries.append(get(url, "/api/search", {
                    "q": '{ span.http.response.status_code = 500 && resource.k8s.cluster.name = "lab" }',
                    "start": max(data_start // 10**9, end_s - 3600), "end": end_s, "limit": 20}))

        reader_thread = threading.Thread(target=reader, daemon=True)
        while time.monotonic() < deadline:
            if not busy.is_set() and time.monotonic() > deadline - 120:
                busy.set()
                reader_thread.start()
            due = t0 + n
            now = time.monotonic()
            if now < due:
                time.sleep(due - now)
            lag = max(lag, time.monotonic() - due)
            groups, count = list(late), len(late)
            late = []
            base = data_now()
            for k in range(traces_per_push):
                now_spans, last, tid = trace(rng, base - 3 * 10**9 + k * 10**6)
                groups += now_spans
                count += 3
                if rng.random() < 1 / 3:
                    late.append(last)
                else:
                    groups.append(last)
                    count += 1
                if rng.random() < 0.01:
                    sampled.append(tid)
            # A request carries at most 256 ResourceSpans.
            pushed = True
            for i in range(0, len(groups), 250):
                body = b"".join(hubgen._resource_spans(r, s) for r, s in groups[i:i + 250])
                try:
                    latency = push(url, body)
                    (busy_latencies if busy.is_set() else latencies).append(latency)
                except urllib.error.HTTPError as error:
                    if error.code != 429:
                        raise SystemExit(f"push failed: {error.code} {error.read().decode()[:300]}")
                    refused += 1
                    refusals.add(error.read().decode()[:160])
                    pushed = False
                    continue
                raw += len(body)
            if pushed:
                spans += count
            n += 1
            if n % 10 == 0:
                rss.append(ll.rss_mib(proc.pid))
        load_s = time.monotonic() - t0
        stop_reader.set()
        if busy.is_set():
            reader_thread.join()
        blocks = ll.admin_metric(admin, "artemis_traces_sealed_blocks")
        footer_bytes = ll.admin_metric(admin, "artemis_traces_sealed_footer_bytes")
        disk_blocks = ll.disk(os.path.join(data, "blocks"))
        disk_total = ll.disk(data)
        start_s, end_s = data_start // 10**9 - 60, data_now() // 10**9 + 1
        by_id = [get(url, f"/api/traces/{tid.hex()}") for tid in sampled[:200]]
        q = {
            "trace_by_id_p50": pct([t for t, _ in by_id], 50),
            "trace_by_id_max": pct([t for t, _ in by_id], 100),
            "trace_by_id_missing_or_short": sum(1 for _, s in by_id if not isinstance(s, int) or s < 3),
            "search_service_full_window": get(url, "/api/search", {
                "q": '{ resource.service.name = "payments" }', "start": start_s, "end": end_s, "limit": 20}),
            "search_unindexed_full_window": get(url, "/api/search", {
                "q": '{ span.db.statement =~ "SELECT.*" && duration > 60ms }', "start": start_s, "end": end_s,
                "limit": 20}),
            "metrics_rate_by_service_1h": get(url, "/api/metrics/query_range", {
                "q": "{ } | rate() by (resource.service.name)", "start": max(start_s, end_s - 3600), "end": end_s,
                "step": "60s"}),
            "metrics_hub_errors_by_service_1h": get(url, "/api/metrics/query_range", {
                "q": '{ resource.k8s.cluster.name="aureva-dev" && resource.artemis.project="aureva-dev" && status=error }'
                     ' | count_over_time() by (resource.service.name)',
                "start": max(start_s, end_s - 3600), "end": end_s, "step": "60s"}),
            "metrics_hub_errors_by_service_whole_window": get(url, "/api/metrics/query_range", {
                "q": '{ resource.k8s.cluster.name="aureva-dev" && resource.artemis.project="aureva-dev" && status=error }'
                     ' | count_over_time() by (resource.service.name)',
                "start": start_s, "end": end_s, "step": "300s"}),
            "metrics_p90_by_route_1h": get(url, "/api/metrics/query_range", {
                "q": '{ kind = server } | quantile_over_time(duration, .9) by (span.http.route)',
                "start": max(start_s, end_s - 3600), "end": end_s, "step": "60s"}),
        }
        alive = proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
        if args.server_log:
            shutil.copyfile(os.path.join(root, "traces.log"), args.server_log)
        shutil.rmtree(root, ignore_errors=True)
    summary = {
        "rate_spans_per_s": args.rate, "speedup": args.speedup, "minutes": args.minutes, "spans": spans, "refused_pushes": refused, "refusals": sorted(refusals),
        "raw_bytes": raw, "avg_span_bytes": round(raw / max(spans, 1)), "load_seconds": round(load_s),
        "driver_max_lag_s": round(lag, 3), "artemis_alive": alive,
        "push_latency_s": {"p50": pct(latencies, 50), "p99": pct(latencies, 99), "max": pct(latencies, 100),
                           "mean": round(statistics.mean(latencies), 3) if latencies else None},
        "push_latency_during_queries_s": {"p50": pct(busy_latencies, 50), "p99": pct(busy_latencies, 99),
                                          "max": pct(busy_latencies, 100), "pushes": len(busy_latencies)},
        "queries_during_load": {"count": len(busy_queries),
                                "latency_s": {"p50": pct([q[0] for q in busy_queries], 50),
                                              "max": pct([q[0] for q in busy_queries], 100)},
                                "errors": sorted({q[1] for q in busy_queries if isinstance(q[1], str)})},
        "rss_mib": {"max": max(filter(None, rss), default=None), "last": rss[-1] if rss else None},
        "sealed_blocks": blocks, "sealed_footer_bytes": footer_bytes,
        "disk_blocks_bytes": disk_blocks, "disk_total_bytes": disk_total,
        "disk_bytes_per_span": round(disk_total / max(spans, 1), 1),
        "compression_ratio": round(raw / max(disk_total, 1), 2),
        "fifteen_days_gib_at_hub_rate": round(disk_total / max(spans, 1) * 531 * 86400 * 15 / 2**30, 1),
        "queries_s_and_size": q,
    }
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "traces-load.json"), "w") as f:
        json.dump(summary, f, indent=1)
    print(json.dumps(summary, indent=1))


def pct(values, p):
    return ll.pct(values, p)


if __name__ == "__main__":
    main()
