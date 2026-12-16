#!/usr/bin/env python3
"""Ask Artemis to evaluate every query in the hub corpus and report which it rejects.

This is the first readiness measure (R0): it says whether Artemis can *parse and
plan* each query the hub serves, not whether the answer matches. Value
comparison against the reference stack is the job of the comparison harness.

The backends start on loopback with empty private data directories, so a
query that Artemis supports returns an empty but successful result.

  python3 -I tests/hub-corpus/support_check.py [--bin target/debug] [--out DIR]
"""
import argparse
import collections
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOKEN = "hub-corpus-support-check-" + os.urandom(8).hex()
TENANT = "corpus"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def write_config(kind, root):
    data = os.path.join(root, kind)
    os.makedirs(data, mode=0o700)
    bind, admin = free_port(), free_port()
    lines = [
        f'bind = "127.0.0.1:{bind}"',
        f'admin_bind = "127.0.0.1:{admin}"',
        f'data_dir = "{data}"',
        "retention_secs = 2592000",
        "maintenance_interval_secs = 60",
        "max_inflight_requests = 8",
        "max_tenant_requests = 8",
    ]
    if kind == "traces":
        lines += ["sampling_ppm = 1000000", "service_graph_enabled = false",
                  "[indexes]", 'resource_attributes = ["service.name"]', "span_attributes = []"]
    lines += ["[[credentials]]", f'tenant = "{TENANT}"',
              f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"',
              'access = "read_write"']
    path = os.path.join(root, f"{kind}.toml")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")
    return path, bind, admin


def wait_ready(admin, proc, kind):
    deadline = time.time() + 30
    while time.time() < deadline:
        if proc.poll() is not None:
            raise SystemExit(f"{kind} exited with {proc.returncode}")
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{admin}/readyz", timeout=1) as r:
                if r.status == 200:
                    return
        except (urllib.error.URLError, ConnectionError, OSError):
            pass
        time.sleep(0.2)
    raise SystemExit(f"{kind} not ready")


def get(port, path, params):
    url = f"http://127.0.0.1:{port}{path}?{urllib.parse.urlencode(params)}"
    req = urllib.request.Request(url, headers={"Authorization": f"Bearer {TOKEN}"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, r.read(4096).decode(errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read(4096).decode(errors="replace")
    except Exception as e:  # noqa: BLE001 - a crash or timeout is a result too
        return 0, f"{type(e).__name__}: {e}"


def reason(body):
    try:
        d = json.loads(body)
        msg = d.get("error") or d.get("message") or body
    except ValueError:
        msg = body
    msg = re.sub(r"\s+", " ", str(msg)).strip()
    msg = re.sub(r"\d+", "N", msg)
    msg = re.sub(r'"[^"]*"', '"…"', msg)
    msg = re.sub(r"`[^`]*`", "`…`", msg)
    return msg[:160]


def check(entries, run):
    results = []
    for e in entries:
        status, body = run(e)
        ok = 200 <= status < 300
        results.append({"query": e["query"], "served": e.get("served", 0),
                        "endpoint": e.get("endpoint"), "source": e.get("source", "hub"), "status": status,
                        "ok": ok, "reason": "" if ok else reason(body)})
    return results


def summarize(name, results):
    n = len(results)
    ok = sum(r["ok"] for r in results)
    served = sum(r["served"] for r in results) or 1
    served_ok = sum(r["served"] for r in results if r["ok"])
    reasons = collections.Counter()
    for r in results:
        if not r["ok"]:
            reasons[r["reason"]] += 1
    def part(src):
        rs = [r for r in results if r["source"] == src]
        return f'{sum(r["ok"] for r in rs)}/{len(rs)}'
    return {"signal": name, "queries": n, "accepted": ok, "hub": part("hub"), "code": part("console-code"),
            "accepted_pct": round(100 * ok / n, 1) if n else 0.0,
            "served_weighted_pct": round(100 * served_ok / served, 1),
            "rejections": reasons.most_common()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    corpus = {s: json.load(open(os.path.join(HERE, f"{s}.json"))) for s in ("promql", "logql", "traceql")}

    root = tempfile.mkdtemp(prefix="artemis-corpus-")
    os.chmod(root, 0o700)
    procs, ports = [], {}
    try:
        for kind in ("metrics", "logs", "traces"):
            cfg, bind, admin = write_config(kind, root)
            p = subprocess.Popen([os.path.join(args.bin, f"artemis-{kind}"), "--config", cfg],
                                 stdout=subprocess.DEVNULL, stderr=open(os.path.join(root, f"{kind}.log"), "w"))
            procs.append(p)
            wait_ready(admin, p, kind)
            ports[kind] = bind

        end = int(time.time())
        start = end - 3600

        def prom(e):
            if e.get("kind") == "range":
                rng = max(e.get("range_seconds") or [3600])
                return get(ports["metrics"], "/api/v1/query_range",
                           {"query": e["query"], "start": end - rng, "end": end, "step": max(rng // 60, 15)})
            return get(ports["metrics"], "/api/v1/query", {"query": e["query"], "time": end})

        def loki(e):
            if e.get("instant"):
                return get(ports["logs"], "/loki/api/v1/query", {"query": e["query"], "time": f"{end}000000000"})
            params = {"query": e["query"], "start": f"{start}000000000", "end": f"{end}000000000",
                      "limit": 100, "step": 60}
            return get(ports["logs"], "/loki/api/v1/query_range", params)

        def tempo(e):
            ep = e.get("endpoint") or "/api/search"
            if "<traceid>" in ep:
                return get(ports["traces"], ep.replace("<traceid>", "0" * 32), {"start": start, "end": end})
            params = {"q": e["query"] or "{}", "start": start, "end": end}
            if "metrics/query_range" in ep:
                params["step"] = "60"  # Artemis Insight sends whole seconds
            else:
                params["limit"] = 20
            for p in e.get("params", []):
                params.setdefault(p, {"spss": 3, "limit": 20, "exemplars": 5}.get(p, ""))
            return get(ports["traces"], ep, {k: v for k, v in params.items() if v != ""})

        results = {"promql": check(corpus["promql"], prom),
                   "logql": check(corpus["logql"], loki),
                   "traceql": check(corpus["traceql"], tempo)}
        alive = {k: p.poll() is None for k, p in zip(("metrics", "logs", "traces"), procs)}
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(timeout=15)
            except subprocess.TimeoutExpired:
                p.kill()
        shutil.rmtree(root, ignore_errors=True)

    summary = [summarize(k, v) for k, v in results.items()]
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "support.json"), "w") as f:
        json.dump({"backends_alive_after_run": alive, "summary": summary, "results": results}, f, indent=1)
        f.write("\n")
    for s in summary:
        print(f'{s["signal"]:8} {s["accepted"]:4}/{s["queries"]:<4} accepted ({s["accepted_pct"]}%, '
              f'{s["served_weighted_pct"]}% of served; hub {s["hub"]}, Artemis Insight code {s["code"]})')
        for msg, n in s["rejections"][:12]:
            print(f"    {n:4}  {msg}")
    print("backends alive after run:", alive)


if __name__ == "__main__":
    sys.exit(main())
