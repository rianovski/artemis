#!/usr/bin/env python3
"""Modules parity on one node: today's agent (baseline cluster) against the
Rust agent with its modules (candidate cluster), for what artemis-compare
does not read from Prometheus:

- runtime events: Tetragon's lines in Loki (source="tetragon"), per
  namespace and event;
- profiles: services in Pyroscope and their CPU, per service_name;
- module memory and CPU, from cAdvisor.

tetragon_events_total itself is checked by artemis-compare
(--producer module:security).

Usage: modules-parity.py --node NODE [--window 10m] [--json]
  [--loki URL] [--pyroscope URL] [--prometheus URL]
"""
import argparse, json, sys, time, urllib.parse, urllib.request

ap = argparse.ArgumentParser()
ap.add_argument("--node", required=True)
ap.add_argument("--window", default="10m")
ap.add_argument("--baseline", default="lab-k3s")
ap.add_argument("--candidate", default="lab-k3s-next")
ap.add_argument("--loki", default="http://127.0.0.1:13100")
ap.add_argument("--pyroscope", default="http://127.0.0.1:14040")
ap.add_argument("--prometheus", default="http://127.0.0.1:19190")
ap.add_argument("--json", action="store_true")
a = ap.parse_args()

seconds = int(a.window[:-1]) * {"s": 1, "m": 60, "h": 3600}[a.window[-1]]
end = int(time.time())
start = end - seconds

def get(base, path, params):
    with urllib.request.urlopen(f"{base}{path}?{urllib.parse.urlencode(params)}", timeout=60) as r:
        return json.load(r)

def post(base, path, body):
    req = urllib.request.Request(base + path, json.dumps(body).encode(), {"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)

def events(cluster):
    q = (f'sum by (namespace, event) (count_over_time({{source="tetragon",cluster="{cluster}",'
         f'node="{a.node}"}} | logfmt [{a.window}]))')
    rows = get(a.loki, "/loki/api/v1/query", {"query": q, "time": end})["data"]["result"]
    return {f'{r["metric"].get("namespace","")} {r["metric"].get("event","")}': float(r["value"][1]) for r in rows}

CPU = "process_cpu:cpu:nanoseconds:cpu:nanoseconds"

def profiles(cluster):
    body = {"profileTypeID": CPU, "labelSelector": f'{{cluster="{cluster}",node="{a.node}"}}',
            "groupBy": ["service_name"], "step": seconds, "start": start * 1000, "end": end * 1000}
    out = {}
    for s in post(a.pyroscope, "/querier.v1.QuerierService/SelectSeries", body).get("series", []):
        name = next((l["value"] for l in s.get("labels", []) if l["name"] == "service_name"), "")
        out[name] = sum(float(p.get("value", 0)) for p in s.get("points", [])) / 1e9
    return out

def compare(base, cand):
    common = set(base) & set(cand)
    tb, tc = sum(base.values()), sum(cand.values())
    cb = sum(base[k] for k in common)
    cc = sum(cand[k] for k in common)
    return {
        "baseline_total": tb, "candidate_total": tc,
        "ratio": tc / tb if tb else None,
        "common": len(common), "baseline_only": sorted(set(base) - common),
        "candidate_only": sorted(set(cand) - common),
        "common_ratio": cc / cb if cb else None,
        "baseline_only_share": (tb - cb) / tb if tb else None,
        "rows": {k: [base.get(k, 0), cand.get(k, 0)] for k in sorted(set(base) | set(cand))},
    }

def resources():
    q = lambda e: get(a.prometheus, "/api/v1/query", {"query": e, "time": end})["data"]["result"]
    sel = f'namespace="unified-agent",node="{a.node}",cluster="{a.baseline}"'
    mem = q(f'max by (pod, container) (max_over_time(container_memory_working_set_bytes{{{sel},container!=""}}[{a.window}]))')
    cpu = q(f'max by (pod, container) (rate(container_cpu_usage_seconds_total{{{sel},container!=""}}[{a.window}]))')
    out = {}
    for r in mem:
        m = r["metric"]
        if not m.get("pod", "").startswith(("unified-agent-", "artemis-sensor-next-modules-")):
            continue
        side = "baseline" if m["pod"].startswith("unified-agent-") else "candidate"
        out.setdefault(side, {})[m["container"]] = {"mem_mib": float(r["value"][1]) / 2**20}
    for r in cpu:
        m = r["metric"]
        side = "baseline" if m.get("pod", "").startswith("unified-agent-") else "candidate"
        if m.get("container") in out.get(side, {}):
            out[side][m["container"]]["cpu"] = float(r["value"][1])
    return out

report = {
    "node": a.node, "window": a.window,
    "runtime_events": compare(events(a.baseline), events(a.candidate)),
    "profiles_cpu_seconds": compare(profiles(a.baseline), profiles(a.candidate)),
    "resources": resources(),
}
if a.json:
    json.dump(report, sys.stdout, indent=1)
    sys.exit(0)
for name in ("runtime_events", "profiles_cpu_seconds"):
    r = report[name]
    f = lambda v: "-" if v is None else f"{v:.3f}"
    print(f"{name}: baseline {r['baseline_total']:.1f} candidate {r['candidate_total']:.1f} "
          f"ratio {f(r['ratio'])}; common {r['common']} (ratio {f(r['common_ratio'])}), "
          f"baseline only {len(r['baseline_only'])} ({f(r['baseline_only_share'])} of baseline), "
          f"candidate only {len(r['candidate_only'])}")
    for k in r["baseline_only"][:8]:
        print("   missing:", k, r["rows"][k][0])
for side, cs in report["resources"].items():
    total = sum(c["mem_mib"] for c in cs.values())
    print(f"{side}: {total:.0f} MiB peak, {sum(c.get('cpu', 0) for c in cs.values()):.3f} cores")
    for c, v in sorted(cs.items()):
        print(f"   {c}: {v['mem_mib']:.0f} MiB, {v.get('cpu', 0):.3f} cores")
