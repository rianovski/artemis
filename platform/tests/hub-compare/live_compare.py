#!/usr/bin/env python3
"""M3: the hub's TraceQL and LogQL corpora, read-only, against the live hub
(Tempo and Loki behind artemis-query-proxy) and the Artemis stores fed by the
gateway mirror. Same verdicts as the lab comparisons, plus each side's
latency and the pods' memory.

  KUBECONFIG=~/.config/artemis-hub/console-tunnel.kubeconfig \
    ARTEMIS_READ_TOKEN=... python3 tests/hub-compare/live_compare.py [--window-min 30]

It opens kubectl port-forwards to the four services and only ever sends
GET queries; nothing is written on either side.
"""

import argparse
import collections
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import logs_compare as lc  # noqa: E402
import traces_compare as tc  # noqa: E402
from metrics_compare import free_port, request  # noqa: E402

GOOD = ("match", "close", "match_count")
SERVICES = {
    "tempo": ("artemis-hub", "deploy/artemis-tempo-query-frontend", 13200),
    "loki": ("artemis-hub", "svc/artemis-loki", 13100),
    "artemis-traces": ("artemis", "svc/artemis-traces", 9011),
    "artemis-logs": ("artemis", "svc/artemis-logs", 9013),
}
READY = {"tempo": "/ready", "loki": "/ready", "artemis-traces": "/api/echo", "artemis-logs": "/ready"}


def forward(ns, target, port):
    local = free_port()
    proc = subprocess.Popen(["kubectl", "-n", ns, "port-forward", target, f"{local}:{port}"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    deadline = time.time() + 20
    while time.time() < deadline:
        status, _ = request(f"http://127.0.0.1:{local}/", timeout=2)
        if status:
            return proc, f"http://127.0.0.1:{local}"
        time.sleep(0.3)
    proc.kill()
    raise SystemExit(f"port-forward to {target} did not come up")


def timed(fn, *a):
    t0 = time.perf_counter()
    status, doc = fn(*a)
    return status, doc, time.perf_counter() - t0


def p95(xs):
    xs = sorted(xs)
    return round(xs[min(len(xs) - 1, int(len(xs) * 0.95))], 3) if xs else None


def run(corpus, evaluate, canonical, compare, ref, art, start_s, end_s, shift=False):
    results, ref_t, art_t = [], [], []
    for e in corpus:
        rs, rdoc, rt = timed(evaluate, ref[0], ref[1], e, start_s, end_s)
        as_, adoc, at = timed(evaluate, art[0], art[1], e, start_s, end_s)
        if rs != 200:
            verdict = "ref_error"
        elif as_ != 200:
            verdict = "rejected"
        else:
            ref_t.append(rt)
            art_t.append(at)
            verdict = compare(canonical(rdoc), canonical(adoc))
            if verdict == "mismatch" and shift:
                for s in (60, -60):
                    if compare(canonical(rdoc), tc.shifted(canonical(adoc), s)) in ("match", "close"):
                        verdict = f"match_shifted_{s:+d}s"
                        break
        row = {"query": e["query"], "served": e.get("served", 0), "verdict": verdict,
               "ref_s": round(rt, 3), "artemis_s": round(at, 3)}
        if verdict in ("ref_error", "rejected", "mismatch"):
            row["ref_error"] = None if rs == 200 else str(rdoc.get("error", rdoc))[:200]
            row["artemis_error"] = None if as_ == 200 else str(adoc.get("error", adoc))[:200]
        results.append(row)
    served = sum(r["served"] for r in results) or 1
    answered = [r for r in results if r["verdict"] not in ("ref_error", "empty_both")]
    return {
        "verdicts": dict(collections.Counter(r["verdict"] for r in results)),
        "good_of_answered": f"{sum(r['verdict'] in GOOD for r in answered)}/{len(answered)}",
        "served_weighted_good": round(sum(r["served"] for r in results if r["verdict"] in GOOD) / served, 4),
        "p95_ref_s": p95(ref_t), "p95_artemis_s": p95(art_t),
        "results": results,
    }


def memory():
    out = {}
    for ns, sel in (("artemis", "artemis"), ("artemis-hub", "tempo|loki")):
        top = subprocess.run(["kubectl", "-n", ns, "top", "pod", "--no-headers"], capture_output=True, text=True)
        for line in top.stdout.splitlines():
            name, _, mem = line.split()[:3]
            if any(s in name for s in sel.split("|")):
                out[name] = mem
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--window-min", type=int, default=30)
    ap.add_argument("--lag-min", type=int, default=3, help="end the window this far back so both sides have ingested")
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    token = os.environ["ARTEMIS_READ_TOKEN"]
    art_headers = {"Authorization": f"Bearer {token}"}
    corpora = {}
    for name in ("traceql", "logql"):
        with open(os.path.join(HERE, "..", "hub-corpus", f"{name}.json")) as f:
            corpora[name] = json.load(f)
    procs, urls = [], {}
    try:
        for key, (ns, target, port) in SERVICES.items():
            p, u = forward(ns, target, port)
            procs.append(p)
            urls[key] = u
        end_s = (int(time.time()) // 60 - args.lag_min) * 60
        start_s = end_s - args.window_min * 60
        traces = run(corpora["traceql"], tc.evaluate, tc.canonical, tc.compare,
                     (urls["tempo"], {"X-Scope-OrgID": "single-tenant"}), (urls["artemis-traces"], art_headers),
                     start_s, end_s, shift=True)
        logs = run(corpora["logql"], lc.evaluate, lc.canonical, lc.compare,
                   (urls["loki"], {"X-Scope-OrgID": "fake"}), (urls["artemis-logs"], art_headers),
                   start_s, end_s)
    finally:
        for p in procs:
            p.kill()
    summary = {"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "window": [start_s, end_s],
               "memory": memory(), "traces": traces, "logs": logs}
    os.makedirs(args.out, exist_ok=True)
    path = os.path.join(args.out, f"live-{time.strftime('%Y%m%dT%H%M', time.gmtime())}.json")
    with open(path, "w") as f:
        json.dump(summary, f, indent=1)
    for sig in ("traces", "logs"):
        s = summary[sig]
        print(sig, s["verdicts"], "good", s["good_of_answered"], "served", s["served_weighted_good"],
              "p95 ref/artemis", s["p95_ref_s"], s["p95_artemis_s"])
    print("memory", summary["memory"])
    print(path)


if __name__ == "__main__":
    main()
