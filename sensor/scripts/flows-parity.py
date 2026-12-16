#!/usr/bin/env python3
"""Flows parity on the shadow node: Pixie's series against the agent's own
eBPF series, restricted to pods running on that node and grouped by the
labels the Network page reads (src_pod, remote_pod, remote_service, role).

Usage: flows-parity.py [--prometheus URL] [--node NAME] [--window 10m]
"""
import argparse, json, sys, urllib.parse, urllib.request

ap = argparse.ArgumentParser()
ap.add_argument("--prometheus", default="http://127.0.0.1:19190")
ap.add_argument("--node", default="node-drsmoke01")
ap.add_argument("--window", default="10m")
ap.add_argument("--json", action="store_true")
a = ap.parse_args()

def q(expr):
    url = a.prometheus + "/api/v1/query?" + urllib.parse.urlencode({"query": expr})
    with urllib.request.urlopen(url, timeout=30) as r:
        return json.load(r)["data"]["result"]

pods = {f'{r["metric"]["namespace"]}/{r["metric"]["pod"]}' for r in q(
    f'kube_pod_info{{cluster="lab-k3s",node="{a.node}"}}')}
KEYS = ("src_pod", "remote_pod", "remote_service", "role")
BASE = 'cluster="lab-k3s"'
CAND = 'cluster="lab-k3s-next",artemis_collector="ebpf-flows"'
report = {}
for name, kind in [
    ("unified_pixie_conn_bytes_sent_30s", "sum"),
    ("unified_pixie_conn_bytes_recv_30s", "sum"),
    ("unified_pixie_conn_active", "sum"),
    ("unified_pixie_conn_requests_30s", "sum"),
    ("unified_pixie_conn_latency_mean_seconds_30s", "mean"),
]:
    by = ",".join(KEYS)
    side = {}
    for label, sel in (("pixie", BASE), ("artemis", CAND)):
        rows = q(f"sum by ({by}) (avg_over_time({name}{{{sel}}}[{a.window}]))")
        side[label] = {tuple(r["metric"].get(k, "") for k in KEYS): float(r["value"][1])
                       for r in rows if r["metric"].get("src_pod") in pods}
    b, c = side["pixie"], side["artemis"]
    common = set(b) & set(c)
    missing = sorted(set(b) - set(c), key=lambda k: -b[k])
    extra = sorted(set(c) - set(b), key=lambda k: -c[k])
    tb, tc = sum(b.values()), sum(c.values())
    tcommon_b = sum(b[k] for k in common)
    tcommon_c = sum(c[k] for k in common)
    report[name] = {
        "pixie_groups": len(b), "artemis_groups": len(c), "common": len(common),
        "pixie_total": tb, "artemis_total": tc,
        "common_ratio": (tcommon_c / tcommon_b) if tcommon_b else None,
        "missing_share": (sum(b[k] for k in missing) / tb) if tb else 0.0,
        "missing": [dict(zip(KEYS, k), value=b[k]) for k in missing[:8]],
        "extra": [dict(zip(KEYS, k), value=c[k]) for k in extra[:8]],
    }
if a.json:
    json.dump({"node": a.node, "window": a.window, "metrics": report}, sys.stdout, indent=1)
    sys.exit(0)
for name, r in report.items():
    ratio = "-" if r["common_ratio"] is None else f'{r["common_ratio"]:.2f}'
    print(f'{name}: groups pixie {r["pixie_groups"]} artemis {r["artemis_groups"]} common {r["common"]}; '
          f'common-value ratio {ratio}; pixie value in groups we miss {r["missing_share"]:.0%}')
    for m in r["missing"][:5]:
        print("   missing", {k: v for k, v in m.items() if v}, )
    for m in r["extra"][:3]:
        print("   extra  ", {k: v for k, v in m.items() if v})
