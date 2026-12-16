#!/usr/bin/env python3
"""Query performance at the hub's scale (R4 S7, plan item M4).

Loads the same hub-shaped data into VictoriaMetrics v1.154.1 and
artemis-metrics (TSDB storage) with `artemis-hub-load`: by default 1.6 M
series over two hours of data time, written at the hub's wall-clock rate
(156 k samples/s, data time 4x). Then runs every query of the hub corpus
against both at the same evaluation time, one at a time, and records each
answer's latency and whether the two agree (as in metrics_compare.py).

  python3 -I tests/hub-compare/query_scale.py [--series 1600000]
      [--data-rate 39000] [--speedup 4] [--load-secs 1800] [--bin target/release]
"""
import argparse
import collections
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import metrics_compare as mc  # noqa: E402

TOKEN = "query-scale-" + os.urandom(16).hex()


def start_artemis(binary, root):
    data = os.path.join(root, "metrics")
    os.makedirs(data, mode=0o700)
    bind, admin = mc.free_port(), mc.free_port()
    cfg = os.path.join(root, "metrics.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'admin_bind = "127.0.0.1:{admin}"', f'data_dir = "{data}"',
            "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 32", "max_tenant_requests = 32",
            'dialect = "victoriametrics"',
            "[limits]", 'storage = "tsdb"',
            "max_tenant_series = 4000000", "max_total_series = 4000000",
            "max_tenant_points = 2000000000", "max_total_points = 2000000000",
            "max_tenant_state_bytes = 17179869184", "max_total_state_bytes = 34359738368",
            "max_batch_bytes = 8388608", "max_batch_series = 4000", "max_batch_points = 4000",
            "max_wal_bytes = 268435456",
            # Hub scale: the largest histogram has 447 k series.
            "[query]", "max_series = 2000000", "max_input_points = 200000000",
            "max_input_bytes = 8589934592", "max_output_points = 10000000", "max_work = 2000000000",
            "[[credentials]]", f'tenant = "{mc.TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "metrics.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-metrics"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    mc.wait(f"http://127.0.0.1:{admin}/readyz", "artemis-metrics", proc)
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def rss_mib(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) // 1024 if out else None


def timed(base, headers, entry, end_s, window_s):
    began = time.monotonic()
    status, doc = mc.evaluate(base, headers, entry, end_s, window_s)
    return status, doc, time.monotonic() - began


def first_diff(ref, art):
    """Where two canonical answers first part: series only one side has, or a point."""
    only_ref, only_art = sorted(set(ref) - set(art)), sorted(set(art) - set(ref))
    if only_ref or only_art:
        return {"only_ref": [dict(k) for k in only_ref[:2]], "only_artemis": [dict(k) for k in only_art[:2]],
                "counts": [len(only_ref), len(only_art)]}
    for key in ref:
        rv, av = dict(ref[key]), dict(art[key])
        for t in sorted(set(rv) | set(av)):
            if t not in rv or t not in av or not mc.close(rv[t], av[t], 0.05):
                return {"series": dict(key), "t": t, "ref": rv.get(t), "artemis": av.get(t),
                        "ref_points": len(rv), "artemis_points": len(av),
                        "ref_first": min(rv, default=None), "artemis_first": min(av, default=None)}
    return None


def pct(values, p):
    if not values:
        return None
    values = sorted(values)
    return round(values[min(len(values) - 1, int(p / 100 * len(values)))], 3)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--series", type=int, default=1_600_000)
    ap.add_argument("--data-rate", type=int, default=39_000)
    ap.add_argument("--speedup", type=float, default=4)
    ap.add_argument("--load-secs", type=int, default=1800)
    ap.add_argument("--churn", type=int, default=150_000)
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "release"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    with open(os.path.join(HERE, "..", "hub-corpus", "promql.json")) as f:
        corpus = json.load(f)
    profile = os.path.join(HERE, "results", "hub-profile.json")
    if not os.path.exists(profile):
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "hub_profile.py")], check=True)

    root = tempfile.mkdtemp(prefix="artemis-query-scale-")
    os.chmod(root, 0o700)
    proc = vm = None
    try:
        vm, vm_url = mc.start_vm()
        proc, art_url, art_headers = start_artemis(args.bin, root)
        load_report = os.path.join(root, "load.json")
        t0 = time.time()
        subprocess.run([
            os.path.join(args.bin, "artemis-hub-load"), "--profile", profile,
            "--target", vm_url + "/api/v1/write",
            "--target", art_url + "/api/v1/write", "--header", f"Authorization: Bearer {TOKEN}",
            "--series", str(args.series), "--rate", str(args.data_rate),
            "--churn-per-hour", str(args.churn), "--duration-secs", str(args.load_secs),
            "--speedup", str(args.speedup), "--workers", "16", "--batch-samples", "4000",
            "--report", load_report], check=True, stdout=subprocess.DEVNULL)
        load_s = time.time() - t0
        with open(load_report) as f:
            load = json.load(f)
        mc.request(vm_url + "/internal/force_flush")
        time.sleep(5)
        end_s = int(time.time()) - 30
        # Leave out the first minutes of data: a dashboard's window never
        # starts where the data does, and both stores disagree right at that edge.
        span_s = int(args.load_secs * args.speedup)
        window_s = span_s - min(600, span_s // 2)
        rss_before = rss_mib(proc.pid)
        results = []
        peak = rss_before or 0
        for e in corpus:
            rs, rdoc, rt = timed(vm_url, {}, e, end_s, window_s)
            as_, adoc, at = timed(art_url, art_headers, e, end_s, window_s)
            peak = max(peak, rss_mib(proc.pid) or 0)
            if rs != 200:
                verdict = "ref_error"
            elif as_ != 200:
                verdict = "rejected"
            else:
                verdict = mc.compare(mc.canonical(rdoc), mc.canonical(adoc))
            results.append({"query": e["query"], "kind": e.get("kind"), "served": e.get("served", 0),
                            "verdict": verdict, "vm_s": round(rt, 4), "artemis_s": round(at, 4),
                            "artemis_error": None if as_ == 200 else str(adoc.get("error", ""))[:200],
                            "series": len(mc.canonical(rdoc)) if rs == 200 else None,
                            **({"diff": first_diff(mc.canonical(rdoc), mc.canonical(adoc))}
                               if verdict == "mismatch" else {})})
        alive = proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
        if vm is not None:
            subprocess.run(["docker", "rm", "-f", vm], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)

    answered = [r for r in results if r["verdict"] not in ("ref_error",)]
    both = [r for r in answered if r["verdict"] != "rejected"]
    summary = {
        "series": args.series, "data_hours": round(span_s / 3600, 2), "window_hours": round(window_s / 3600, 2), "load_seconds": round(load_s),
        "load": {k: load["targets"][i][k] for i in range(len(load["targets"]))
                 for k in ("samples_accepted",)} | {"failures": [t["failures"] for t in load["targets"]]},
        "artemis_alive": alive, "artemis_rss_mib_before_queries": rss_before, "artemis_rss_mib_peak": peak,
        "verdicts": dict(collections.Counter(r["verdict"] for r in results)),
        "latency_s": {
            who: {"p50": pct([r[key] for r in both], 50), "p95": pct([r[key] for r in both], 95),
                  "p99": pct([r[key] for r in both], 99), "max": pct([r[key] for r in both], 100),
                  "total": round(sum(r[key] for r in both), 1)}
            for who, key in (("victoriametrics", "vm_s"), ("artemis", "artemis_s"))},
        "artemis_over_60s": sum(r["artemis_s"] > 60 for r in results),
        "slowest_artemis": sorted(({"query": r["query"][:160], "artemis_s": r["artemis_s"], "vm_s": r["vm_s"],
                                    "series": r["series"]} for r in both), key=lambda r: -r["artemis_s"])[:10],
        "rejected": [{"query": r["query"][:160], "error": r["artemis_error"]}
                     for r in results if r["verdict"] == "rejected"][:20],
        "median_ratio": round(statistics.median(r["artemis_s"] / max(r["vm_s"], 1e-4) for r in both), 2) if both else None,
    }
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "query-scale.json"), "w") as f:
        json.dump({"summary": summary, "results": results}, f, indent=1)
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
