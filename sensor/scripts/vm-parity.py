#!/usr/bin/env python3
"""VM parity: today's VM package (baseline cluster) against the Rust agent in
VM mode (candidate cluster) on the same host.

- metrics: every metric name either side sends for the host, with series
  counts; artemis-compare checks the contract's node metrics;
- logs: lines in Loki per source and service, over the window.

Usage: vm-parity.py --node HOST [--window 10m] [--json]
  [--baseline lab-vm] [--candidate lab-vm-next]
"""
import argparse, json, sys, time, urllib.parse, urllib.request

ap = argparse.ArgumentParser()
ap.add_argument("--node", required=True)
ap.add_argument("--window", default="10m")
ap.add_argument("--baseline", default="lab-vm")
ap.add_argument("--candidate", default="lab-vm-next")
ap.add_argument("--loki", default="http://127.0.0.1:13100")
ap.add_argument("--prometheus", default="http://127.0.0.1:19190")
ap.add_argument("--json", action="store_true")
a = ap.parse_args()
end = int(time.time())

def get(base, path, params):
    with urllib.request.urlopen(f"{base}{path}?{urllib.parse.urlencode(params)}", timeout=60) as r:
        return json.load(r)["data"]["result"]

def names(cluster):
    rows = get(a.prometheus, "/api/v1/query", {
        "query": f'count by (__name__) ({{cluster="{cluster}",node="{a.node}"}})', "time": end})
    return {r["metric"]["__name__"]: int(r["value"][1]) for r in rows}

def logs(cluster):
    q = (f'sum by (source, service_name) (count_over_time({{cluster="{cluster}",'
         f'node="{a.node}"}}[{a.window}]))')
    rows = get(a.loki, "/loki/api/v1/query", {"query": q, "time": end})
    return {f'{r["metric"].get("source","")} {r["metric"].get("service_name","")}': float(r["value"][1])
            for r in rows}

mb, mc = names(a.baseline), names(a.candidate)
lb, lc = logs(a.baseline), logs(a.candidate)
report = {
    "node": a.node, "window": a.window,
    "metrics": {
        "baseline_names": len(mb), "candidate_names": len(mc),
        "baseline_series": sum(mb.values()), "candidate_series": sum(mc.values()),
        "missing": {n: mb[n] for n in sorted(set(mb) - set(mc))},
        "extra": {n: mc[n] for n in sorted(set(mc) - set(mb))},
        "series_differ": {n: [mb[n], mc[n]] for n in sorted(set(mb) & set(mc)) if mb[n] != mc[n]},
    },
    "logs": {k: [lb.get(k, 0), lc.get(k, 0)] for k in sorted(set(lb) | set(lc))},
}
if a.json:
    json.dump(report, sys.stdout, indent=1)
    sys.exit(0)
m = report["metrics"]
print(f"metrics: baseline {m['baseline_names']} names / {m['baseline_series']} series, "
      f"candidate {m['candidate_names']} / {m['candidate_series']}")
print(f"   missing ({len(m['missing'])}):", ", ".join(f"{k} {v}" for k, v in m["missing"].items()))
print(f"   extra ({len(m['extra'])}):", ", ".join(f"{k} {v}" for k, v in list(m["extra"].items())[:40]))
print(f"   series differ ({len(m['series_differ'])}):",
      ", ".join(f"{k} {v[0]}/{v[1]}" for k, v in m["series_differ"].items()))
print("logs (baseline / candidate):")
for k, (b, c) in report["logs"].items():
    print(f"   {k or '-'}: {b:.0f} / {c:.0f}")
