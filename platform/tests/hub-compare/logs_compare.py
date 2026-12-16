#!/usr/bin/env python3
"""Compare Artemis logs with the hub's Loki (3.6.2) on the LogQL corpus.

Same shape as metrics_compare.py: Loki in Docker with the hub's query
settings (loki.yaml) and artemis-logs on loopback receive the same Loki JSON
push bodies, then every LogQL corpus query runs on both.

Log (stream) results are compared as multisets of (stream labels, time,
line); metric results like metrics_compare.py. Verdicts are the same.

  python3 -I tests/hub-compare/logs_compare.py [--scale small] [--bin target/debug]
"""
import argparse
import collections
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import hubgen  # noqa: E402
from metrics_compare import close, free_port, request, wait  # noqa: E402

LOKI_IMAGE = "grafana/loki:3.6.2"
TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"
DROP = ("detected_level",)
# Loki 3's default discover_service_name list.
SERVICE_NAME_FIELDS = json.dumps(["service", "app", "application", "app_name", "name", "app_kubernetes_io_name",
                                  "container", "container_name", "k8s_container_name", "component", "workload",
                                  "job", "k8s_job_name"])


def start_artemis(binary, root, seal=False):
    data = os.path.join(root, "logs")
    os.makedirs(data, mode=0o700)
    bind, grpc, admin = free_port(), free_port(), free_port()
    cfg = os.path.join(root, "logs.toml")
    index = '["cluster", "namespace", "pod", "container", "node", "service_name", "source", "platform", "project", "env"]'
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{admin}"',
            f'data_dir = "{data}"', "retention_secs = 1296000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8",
            "[limits]", "max_tenant_events = 200000", "max_total_events = 400000",
            "max_tenant_bytes = 134217728", "max_total_bytes = 268435456",
            "max_tenant_streams = 4096", "max_total_streams = 8192", "max_visited_events = 400000",
            f"index_labels = {index}",
            # Sealing with small thresholds moves most data into block files.
            *(["seal_bytes = 1048576", "seal_age_secs = 600", "seal_grace_secs = 60"] if seal else []),
            # The hub's Loki 3.6.2 defaults: level and service-name discovery,
            # and parsed fields replacing same-named structured metadata.
            "[loki_compat]", "discover_log_levels = true", f"discover_service_name = {SERVICE_NAME_FIELDS}",
            'metadata_collision = "replace"',
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "logs.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-logs"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-logs", proc)
    proc.admin_url = f"http://127.0.0.1:{admin}"
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def sealed_blocks(admin_url):
    """artemis_logs_sealed_blocks from the admin metrics, or None."""
    try:
        with urllib.request.urlopen(admin_url + "/metrics", timeout=10) as r:
            for line in r.read().decode().splitlines():
                if line.startswith("artemis_logs_sealed_blocks "):
                    return int(line.split()[1])
    except OSError:
        pass
    return None


def start_loki():
    port = free_port()
    name = f"hub-compare-loki-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-p", f"127.0.0.1:{port}:3100",
                    "-v", f"{os.path.join(HERE, 'loki.yaml')}:/etc/loki/hub.yaml:ro", LOKI_IMAGE,
                    "-config.file=/etc/loki/hub.yaml"], check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{port}/ready", "loki")
    return name, f"http://127.0.0.1:{port}"


def ingest(scale, end_s, targets):
    sent = 0
    for body, lines in hubgen.log_push_bodies(scale, end_s):
        for base, headers in targets:
            status, resp = request(base + "/loki/api/v1/push", data=body,
                                   headers={"Content-Type": "application/json", **headers})
            if status not in (200, 204):
                raise SystemExit(f"push to {base} failed: {status} {resp[:300]!r}")
        sent += lines
    return sent


def evaluate(base, headers, entry, start_s, end_s):
    if entry.get("instant"):
        params = {"query": entry["query"], "time": f"{end_s}000000000"}
        path = "/loki/api/v1/query"
    else:
        params = {"query": entry["query"], "start": f"{start_s}000000000", "end": f"{end_s}000000000",
                  "step": 60, "limit": 100, "direction": "backward"}
        path = "/loki/api/v1/query_range"
    status, body = request(f"{base}{path}?{urllib.parse.urlencode(params)}", headers=headers)
    try:
        doc = json.loads(body)
    except ValueError:
        doc = {"error": body[:300].decode(errors="replace")}
    return status, doc


def canonical(doc, drop=()):
    data = doc.get("data") or {}
    rtype, result = data.get("resultType"), data.get("result") or []
    if rtype == "streams":
        entries = collections.Counter()
        for s in result:
            key = tuple(sorted((k, v) for k, v in (s.get("stream") or {}).items() if k not in drop))
            for v in s.get("values") or []:
                entries[(key, v[0], v[1])] += 1
        return "streams", entries
    out = {}
    if rtype == "scalar":
        return "matrix", {(): [(float(result[0]), float(result[1]))]}
    for s in result:
        key = tuple(sorted((s.get("metric") or {}).items()))
        values = s.get("values") or ([s["value"]] if "value" in s else [])
        out[key] = [(float(t), float(v)) for t, v in values]
    return "matrix", out


def compare(ref, art):
    (rk, rv), (ak, av) = ref, art
    if rk != ak:
        return "mismatch"
    if rk == "streams":
        if not rv and not av:
            return "empty_both"
        return "match" if rv == av else "mismatch"
    if set(rv) != set(av):
        return "mismatch"
    if not rv:
        return "empty_both"
    exact = True
    for key in rv:
        a, b = dict(rv[key]), dict(av[key])
        if set(a) != set(b):
            return "mismatch"
        for t in a:
            if not close(a[t], b[t], 1e-6):
                exact = False
                if not close(a[t], b[t], 0.05):
                    return "mismatch"
    return "match" if exact else "close"


def sample(c):
    kind, v = c
    if kind == "streams":
        return [[dict(k[0]), k[1], k[2]] for k in list(v)[:2]]
    return [[dict(k), s[:3]] for k, s in list(v.items())[:2]]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scale", default="small", choices=sorted(hubgen.LOG_SCALES))
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--seal", action="store_true", help="seal the head into block files as it fills")
    args = ap.parse_args()
    with open(os.path.join(HERE, "..", "hub-corpus", "logql.json")) as f:
        corpus = json.load(f)
    _, every, hours = hubgen.LOG_SCALES[args.scale]
    end_s = (int(time.time()) - 300) // 60 * 60
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    proc = loki = None
    try:
        loki, loki_url = start_loki()
        proc, art_url, art_headers = start_artemis(args.bin, root, args.seal)
        t0 = time.time()
        lines = ingest(args.scale, end_s, [(loki_url, {}), (art_url, art_headers)])
        ingest_s = time.time() - t0
        time.sleep(3)
        q_start = end_s - hours * 3600
        q_end = end_s + 60
        results = []
        for e in corpus:
            rs, rdoc = evaluate(loki_url, {}, e, q_start, q_end)
            as_, adoc = evaluate(art_url, art_headers, e, q_start, q_end)
            if rs != 200:
                verdict = "ref_error"
            elif as_ != 200:
                verdict = "rejected"
            else:
                verdict = compare(canonical(rdoc), canonical(adoc))
                # Loki adds detected_level to every stream (gap L9); say whether
                # the rest of the answer agrees once it is set aside.
                if verdict == "mismatch" and compare(canonical(rdoc, DROP), canonical(adoc, DROP)) in ("match", "close"):
                    verdict = "match_but_detected_level"
            results.append({"query": e["query"], "source": e.get("source", "hub"), "served": e.get("served", 0),
                            "verdict": verdict,
                            "artemis_error": None if as_ == 200 else str(adoc.get("error", adoc))[:200],
                            "ref_error": None if rs == 200 else str(rdoc.get("error", rdoc))[:200],
                            **({"ref_sample": sample(canonical(rdoc)), "artemis_sample": sample(canonical(adoc))}
                               if verdict == "mismatch" else {})})
        alive = proc.poll() is None
        blocks = sealed_blocks(proc.admin_url)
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

    counts = collections.Counter(r["verdict"] for r in results)
    by_source = {src: dict(collections.Counter(r["verdict"] for r in results if r["source"] == src))
                 for src in sorted({r["source"] for r in results})}
    served = sum(r["served"] for r in results) or 1
    good = sum(r["served"] for r in results if r["verdict"] in ("match", "close"))
    answered = [r for r in results if r["verdict"] not in ("ref_error", "empty_both")]
    summary = {"scale": args.scale, "data": hubgen.log_summary(args.scale), "lines_written": lines,
               "ingest_seconds": round(ingest_s, 1), "artemis_alive": alive, "sealed_blocks": blocks,
               "verdicts": dict(counts),
               "by_source": by_source,
               "match_or_close_of_answered": f'{sum(r["verdict"] in ("match", "close") for r in answered)}/{len(answered)}',
               "served_weighted_match_or_close_pct": round(100 * good / served, 1)}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, f"logs-{args.scale}{'-sealed' if args.seal else ''}.json"), "w") as f:
        json.dump({"summary": summary, "results": results}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    sys.exit(main())
