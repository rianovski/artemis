#!/usr/bin/env python3
"""Logs at the hub's rate with sealing on (R4 L6).

Pushes Loki JSON to artemis-logs at the hub's rate (2,518 lines a second,
~430 bytes a line, 485 streams) for a while, then reports what sealing
costs: push latency (a seal is written under the engine lock), resident
memory, blocks, bytes on disk per line, and a few query latencies over the
whole window.

Lines are built to compress no better than real ones: every line carries a
random trace ID and request ID next to its repetitive fields, so the
bytes-per-line figure is on the pessimistic side.

  python3 -I tests/hub-compare/logs_load.py [--rate 2518] [--minutes 20]
      [--speedup 1] [--bin target/release]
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
import logs_compare as lc  # noqa: E402

TOKEN = "logs-load-" + os.urandom(16).hex()
SERVICES = ["checkout", "payments", "catalog", "search", "auth", "orders", "gateway", "cart"]
PATHS = ["/api/v1/cart/{}", "/api/v1/orders/{}", "/api/v1/pay/{}", "/healthz", "/api/v1/search?q={}"]
MESSAGES = ["request completed", "upstream timeout", "cache miss", "payment declined", "order created",
            "retrying request", "connection reset by peer", "validation failed for field amount"]


def streams(n):
    out = []
    for i in range(n):
        out.append({"cluster": f"cluster-{i % 5}", "namespace": f"ns-{i % 23}", "pod": f"pod-{i}-{i * 7919 % 99991:05d}",
                    "container": ["app", "sidecar", "agent"][i % 3], "service_name": SERVICES[i % len(SERVICES)],
                    "source": ["app", "rum", "mobile", "dbo"][i % 4], "env": "prod" if i % 3 else "dev"})
    return out


def line(rng, n):
    status = rng.choice([200, 200, 200, 201, 204, 400, 404, 500, 503])
    path = rng.choice(PATHS).format(rng.randrange(10**6))
    fields = [("ts", f"2026-11-25T{n % 24:02d}:{n % 60:02d}:{rng.randrange(60):02d}.{rng.randrange(1000):03d}Z"),
              ("level", rng.choice(["info", "info", "info", "warn", "error", "debug"])),
              ("msg", rng.choice(MESSAGES)), ("method", rng.choice(["GET", "POST", "PUT"])), ("path", path),
              ("status", str(status)), ("duration_ms", f"{rng.expovariate(1 / 80):.2f}"),
              ("bytes", str(rng.randrange(200, 60000))), ("trace_id", f"{rng.getrandbits(128):032x}"),
              ("span_id", f"{rng.getrandbits(64):016x}"), ("request_id", f"{rng.getrandbits(128):032x}"),
              ("user_id", f"u{rng.randrange(50000)}"), ("client_ip", f"10.{rng.randrange(256)}.{rng.randrange(256)}.{rng.randrange(256)}"),
              ("user_agent", rng.choice(["Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0",
                                          "okhttp/4.12.0", "Dart/3.5 (dart:io)", "Go-http-client/2.0"]))]
    return " ".join(f'{k}="{v}"' if " " in v else f"{k}={v}" for k, v in fields)


def start(binary, root, seal_bytes):
    data = os.path.join(root, "logs")
    os.makedirs(data, mode=0o700)
    bind, grpc, admin = lc.free_port(), lc.free_port(), lc.free_port()
    cfg = os.path.join(root, "logs.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{admin}"',
            f'data_dir = "{data}"', "retention_secs = 1296000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8", "[logging]", 'level = "debug"',
            "[limits]", "max_tenant_events = 200000", "max_total_events = 400000",
            "max_tenant_bytes = 134217728", "max_total_bytes = 268435456",
            "max_tenant_streams = 4096", "max_total_streams = 8192", "max_visited_events = 20000000",
            "max_wal_bytes = 268435456",
            'index_labels = ["cluster", "namespace", "service_name", "source", "env"]',
            f"seal_bytes = {seal_bytes}", "seal_age_secs = 900", "seal_grace_secs = 60",
            "[[credentials]]", 'tenant = "hub"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "logs.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-logs"), "--config", cfg],
                            stdout=log, stderr=subprocess.STDOUT)
    lc.wait(f"http://127.0.0.1:{admin}/readyz", "artemis-logs", proc)
    return proc, f"http://127.0.0.1:{bind}", f"http://127.0.0.1:{admin}", data


def admin_metric(admin_url, name):
    with urllib.request.urlopen(admin_url + "/metrics", timeout=10) as r:
        for line in r.read().decode().splitlines():
            if line.startswith(name + " "):
                return int(float(line.split()[1]))
    return None


def rss_mib(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) // 1024 if out else None


def disk(path):
    total = 0
    for dirpath, _, files in os.walk(path):
        total += sum(os.path.getsize(os.path.join(dirpath, f)) for f in files)
    return total


def push(url, body):
    req = urllib.request.Request(url + "/loki/api/v1/push", data=body, method="POST",
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {TOKEN}"})
    began = time.monotonic()
    with urllib.request.urlopen(req, timeout=120) as r:
        r.read()
    return time.monotonic() - began


def query(url, path, params):
    req = urllib.request.Request(f"{url}{path}?{urllib.parse.urlencode(params)}",
                                 headers={"Authorization": f"Bearer {TOKEN}"})
    began = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=300) as r:
            doc = json.loads(r.read())
    except urllib.error.HTTPError as error:
        return round(time.monotonic() - began, 3), f"HTTP {error.code}: {error.read().decode()[:120]}"
    return round(time.monotonic() - began, 3), len(doc["data"]["result"])


def pct(values, p):
    values = sorted(values)
    return round(values[min(len(values) - 1, int(p / 100 * len(values)))], 3) if values else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rate", type=int, default=2518, help="lines per second of wall-clock time")
    ap.add_argument("--streams", type=int, default=485)
    ap.add_argument("--minutes", type=float, default=20)
    ap.add_argument("--speedup", type=float, default=1, help="data time per wall-clock second")
    ap.add_argument("--seal-bytes", type=int, default=134217728)
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "release"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--server-log", help="copy artemis-logs' log here before cleaning up")
    args = ap.parse_args()
    rng = random.Random(7)
    labels = streams(args.streams)
    root = tempfile.mkdtemp(prefix="artemis-logs-load-")
    os.chmod(root, 0o700)
    proc = None
    try:
        proc, url, admin, data = start(args.bin, root, args.seal_bytes)
        batch_lines = 1800  # one push stays under the 1 MiB body limit
        interval = batch_lines / args.rate
        t0 = time.monotonic()
        data_start = (int(time.time()) - int(args.minutes * 60 * args.speedup) - 120) * 10**9
        latencies, rss, lines, raw_bytes, n, lag, refused = [], [], 0, 0, 0, 0.0, 0
        deadline = t0 + args.minutes * 60
        # For the last two minutes a reader runs the heaviest query over and
        # over; pushes then show whether reads hold up writes.
        busy, busy_latencies, busy_queries = threading.Event(), [], []
        stop_reader = threading.Event()

        def reader():
            while not stop_reader.is_set():
                now_ns = data_start + int((time.monotonic() - t0) * args.speedup * 10**9)
                busy_queries.append(query(url, "/loki/api/v1/query_range", {
                    "query": 'sum by (service_name) (count_over_time({source="app"} |= "error" [5m]))',
                    "start": max(data_start, now_ns - 3600 * 10**9), "end": now_ns, "step": 60}))

        reader_thread = threading.Thread(target=reader, daemon=True)
        while time.monotonic() < deadline:
            if not busy.is_set() and time.monotonic() > deadline - 120:
                busy.set()
                reader_thread.start()
            due = t0 + n * interval
            now = time.monotonic()
            if now < due:
                time.sleep(due - now)
            lag = max(lag, time.monotonic() - due)
            wall = (t0 + n * interval - t0)
            at = data_start + int(wall * args.speedup * 10**9)
            per_stream, batch_raw = {}, 0
            for k in range(batch_lines):
                # A push carries at most 256 streams; agents push a node's
                # streams together, so each push takes a rotating 200.
                s = (n * 200 + rng.randrange(200)) % len(labels)
                text = line(rng, n * batch_lines + k)
                batch_raw += len(text)
                per_stream.setdefault(s, []).append([str(at + k * 1000), text])
            body = json.dumps({"streams": [{"stream": labels[s], "values": v} for s, v in per_stream.items()]}).encode()
            try:
                latency = push(url, body)
                (busy_latencies if busy.is_set() else latencies).append(latency)
            except urllib.error.HTTPError as error:
                if error.code != 429:
                    raise
                refused += 1
                n += 1
                continue
            lines += batch_lines
            raw_bytes += batch_raw
            n += 1
            if n % 25 == 0:
                rss.append(rss_mib(proc.pid))
        load_s = time.monotonic() - t0
        stop_reader.set()
        if busy.is_set():
            reader_thread.join()
        blocks = lc.sealed_blocks(admin)
        footer_bytes = admin_metric(admin, "artemis_logs_sealed_footer_bytes")
        disk_blocks = disk(os.path.join(data, "blocks"))
        disk_total = disk(data)
        end = data_start + int(load_s * args.speedup * 10**9) + 10**9
        q = {}
        q["narrow_full_window"] = query(url, "/loki/api/v1/query_range", {
            "query": '{namespace="ns-3", service_name="search"} |= "timeout"', "start": data_start, "end": end,
            "limit": 1000, "direction": "backward"})
        q["broad_latest_100"] = query(url, "/loki/api/v1/query_range", {
            "query": '{env="prod"}', "start": data_start, "end": end, "limit": 100, "direction": "backward"})
        q["count_by_service_10m"] = query(url, "/loki/api/v1/query_range", {
            "query": 'sum by (service_name) (count_over_time({source="app"} |= "error" [1m]))',
            "start": max(data_start, end - 600 * 10**9), "end": end, "step": 60})
        q["count_by_service_1h"] = query(url, "/loki/api/v1/query_range", {
            "query": 'sum by (service_name) (count_over_time({source="app"} |= "error" [5m]))',
            "start": max(data_start, end - 3600 * 10**9), "end": end, "step": 60})
        alive = proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
        if args.server_log:
            shutil.copyfile(os.path.join(root, "logs.log"), args.server_log)
        shutil.rmtree(root, ignore_errors=True)
    summary = {
        "rate_lines_per_s": args.rate, "speedup": args.speedup, "minutes": args.minutes, "streams": args.streams,
        "lines": lines, "refused_pushes": refused, "raw_bytes": raw_bytes, "avg_line_bytes": round(raw_bytes / max(lines, 1)),
        "load_seconds": round(load_s), "driver_max_lag_s": round(lag, 3), "artemis_alive": alive,
        "push_latency_s": {"p50": pct(latencies, 50), "p99": pct(latencies, 99), "max": pct(latencies, 100),
                           "mean": round(statistics.mean(latencies), 3)},
        "push_latency_during_queries_s": {"p50": pct(busy_latencies, 50), "p99": pct(busy_latencies, 99),
                                          "max": pct(busy_latencies, 100), "pushes": len(busy_latencies)},
        "queries_during_load": {"count": len(busy_queries),
                                "latency_s": {"p50": pct([q[0] for q in busy_queries], 50),
                                              "max": pct([q[0] for q in busy_queries], 100)},
                                "errors": sorted({q[1] for q in busy_queries if isinstance(q[1], str)})},
        "rss_mib": {"max": max(filter(None, rss), default=None), "last": rss[-1] if rss else None},
        "sealed_blocks": blocks, "sealed_footer_bytes": footer_bytes,
        "footer_bytes_per_block": round(footer_bytes / blocks) if footer_bytes and blocks else None, "disk_blocks_bytes": disk_blocks, "disk_total_bytes": disk_total,
        "disk_bytes_per_line": round(disk_total / max(lines, 1), 1),
        "compression_ratio": round(raw_bytes / max(disk_total, 1), 2),
        "fifteen_days_gib_at_hub_rate": round(disk_total / max(lines, 1) * 2518 * 86400 * 15 / 2**30, 1),
        "queries_s_and_rows": q,
    }
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "logs-load.json"), "w") as f:
        json.dump(summary, f, indent=1)
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
