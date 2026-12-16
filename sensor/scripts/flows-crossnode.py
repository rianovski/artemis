#!/usr/bin/env python3
"""Flows consistency across nodes, where Pixie has no baseline: a pod-to-pod
connection seen by the agent on both ends must agree with itself. The
client's bytes sent are the server's bytes received (and the other way
round), and both count the same requests. Each side runs on its own node and
kernel, so this checks the probe on every kernel against another one.

Usage: flows-crossnode.py [--prometheus URL] [--window 10m] [--json]
"""
import argparse, json, sys, urllib.parse, urllib.request

ap = argparse.ArgumentParser()
ap.add_argument("--prometheus", default="http://127.0.0.1:19190")
ap.add_argument("--window", default="10m")
ap.add_argument("--json", action="store_true")
a = ap.parse_args()

def q(expr):
    url = a.prometheus + "/api/v1/query?" + urllib.parse.urlencode({"query": expr})
    with urllib.request.urlopen(url, timeout=30) as r:
        return json.load(r)["data"]["result"]

SEL = 'cluster="lab-k3s-next",artemis_collector="ebpf-flows"'
node_of = {f'{r["metric"]["namespace"]}/{r["metric"]["pod"]}': r["metric"].get("node")
           for r in q('kube_pod_info{cluster="lab-k3s"}')}
shadow = {r["metric"]["node"] for r in q(f'count by (node) (unified_pixie_conn_active{{{SEL}}})')}

def series(name):
    out = {}
    for r in q(f"sum by (src_pod,remote_pod,role) (avg_over_time({name}{{{SEL}}}[{a.window}]))"):
        m = r["metric"]
        if m.get("remote_pod"):
            out[(m["src_pod"], m["remote_pod"], m["role"])] = float(r["value"][1])
    return out

sent = series("unified_pixie_conn_bytes_sent_30s")
recv = series("unified_pixie_conn_bytes_recv_30s")
reqs = series("unified_pixie_conn_requests_30s")

def compare(client_side, server_side):
    """Pairs (client pod, server pod) on two different shadow nodes."""
    rows = []
    for (src, dst, role), v in client_side.items():
        if role != "client":
            continue
        cn, sn = node_of.get(src), node_of.get(dst)
        if cn not in shadow or sn not in shadow or cn == sn:
            continue
        w = server_side.get((dst, src, "server"))
        if w is None:
            continue
        rows.append({"client": src, "server": dst, "client_node": cn,
                     "server_node": sn, "client_value": v, "server_value": w})
    return rows

report = {}
for name, cs, ss in [("client sent = server received", sent, recv),
                     ("client received = server sent", recv, sent),
                     ("requests", reqs, reqs)]:
    rows = compare(cs, ss)
    tc = sum(r["client_value"] for r in rows)
    ts = sum(r["server_value"] for r in rows)
    by_nodes = {}
    for r in rows:
        k = f'{r["client_node"]} -> {r["server_node"]}'
        c, s = by_nodes.get(k, (0.0, 0.0))
        by_nodes[k] = (c + r["client_value"], s + r["server_value"])
    report[name] = {
        "pairs": len(rows),
        "ratio": ts / tc if tc else None,
        "by_nodes": {k: {"client": c, "server": s, "ratio": s / c if c else None}
                     for k, (c, s) in sorted(by_nodes.items())},
        "worst": sorted(rows, key=lambda r: -abs(r["server_value"] - r["client_value"]))[:5],
    }

if a.json:
    json.dump({"window": a.window, "nodes": sorted(shadow), "checks": report}, sys.stdout, indent=1)
    sys.exit(0)
print("shadow nodes:", ", ".join(sorted(shadow)))
for name, r in report.items():
    ratio = "-" if r["ratio"] is None else f'{r["ratio"]:.3f}'
    print(f"{name}: {r['pairs']} pairs, server/client {ratio}")
    for k, v in r["by_nodes"].items():
        rr = "-" if v["ratio"] is None else f'{v["ratio"]:.3f}'
        print(f"   {k}: client {v['client']:.1f} server {v['server']:.1f} ratio {rr}")
