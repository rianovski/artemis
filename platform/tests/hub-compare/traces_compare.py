#!/usr/bin/env python3
"""Compare Artemis traces with the hub's Tempo (2.8.3) on the TraceQL corpus.

Tempo single-binary (tempo.yaml) and artemis-traces receive the same OTLP
protobuf requests; every TraceQL corpus query runs on both with the
parameters Artemis Insight sends (spss=3 and a limit for search, step in seconds and
exemplars for metrics).

Search answers are compared as sets of trace IDs. When both return exactly
`limit` traces, which ones each picks is not specified, so the verdict is
`match_count` when the counts agree. Metrics answers are compared like
metrics_compare.py.

  python3 -I tests/hub-compare/traces_compare.py [--scale small] [--bin target/debug]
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
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import hubgen  # noqa: E402
from metrics_compare import close, free_port, request, wait  # noqa: E402

TEMPO_IMAGE = "grafana/tempo:2.8.3"
TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"
RESOURCE_INDEX = ["service.name", "k8s.cluster.name", "artemis.project", "deployment.environment.name",
                  "service.version", "telemetry.sdk.language", "k8s.pod.name"]
SPAN_INDEX = ["http.route", "http.response.status_code", "server.address", "server.port", "db.system",
              "db.system.name", "db.operation.name", "network.peer.address", "artemis.http.host", "url.path",
              "client.address", "rpc.system", "messaging.system", "http.method", "http.status_code", "db.namespace"]


def toml_list(items):
    return "[" + ", ".join(f'"{i}"' for i in items) + "]"


def start_artemis(binary, root, seal=False):
    data = os.path.join(root, "traces")
    os.makedirs(data, mode=0o700)
    bind, grpc, admin = free_port(), free_port(), free_port()
    cfg = os.path.join(root, "traces.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{admin}"',
            f'data_dir = "{data}"', "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8", "sampling_ppm = 1000000",
            "service_graph_enabled = true",
            "[limits]", "max_tenant_spans = 100000", "max_total_spans = 200000", "max_query_spans = 200000",
            "max_tenant_bytes = 134217728", "max_total_bytes = 268435456",
            *(["seal_bytes = 1048576", "seal_idle_secs = 30"] if seal else []),
            "[indexes]", f"resource_attributes = {toml_list(RESOURCE_INDEX)}",
            f"span_attributes = {toml_list(SPAN_INDEX)}",
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "traces.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-traces"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-traces", proc)
    proc.admin_url = f"http://127.0.0.1:{admin}"
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def sealed_blocks(admin_url):
    """artemis_traces_sealed_blocks from the admin metrics, or None."""
    with urllib.request.urlopen(admin_url + "/metrics", timeout=10) as r:
        for line in r.read().decode().splitlines():
            if line.startswith("artemis_traces_sealed_blocks "):
                return int(float(line.split()[1]))
    return None


def start_tempo():
    port, otlp = free_port(), free_port()
    name = f"hub-compare-tempo-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-p", f"127.0.0.1:{port}:3200",
                    "-p", f"127.0.0.1:{otlp}:4318",
                    "-v", f"{os.path.join(HERE, 'tempo.yaml')}:/etc/tempo/hub.yaml:ro", TEMPO_IMAGE,
                    "-config.file=/etc/tempo/hub.yaml"], check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{port}/ready", "tempo")
    return name, f"http://127.0.0.1:{port}", f"http://127.0.0.1:{otlp}"


def ingest(scale, end_s, targets):
    spans = 0
    for body, n in hubgen.trace_requests(scale, end_s):
        for url, headers in targets:
            status, resp = request(url, data=body, headers={"Content-Type": "application/x-protobuf", **headers})
            if status not in (200, 204):
                raise SystemExit(f"push to {url} failed: {status} {resp[:300]!r}")
        spans += n
    return spans


def evaluate(base, headers, entry, start_s, end_s):
    ep = entry.get("endpoint") or "/api/search"
    q = entry["query"] or "{}"
    if "metrics" in ep:
        params = {"q": q, "start": start_s, "end": end_s, "step": "60", "exemplars": 5}
    else:
        params = {"q": q, "start": start_s, "end": end_s, "limit": 20, "spss": 3}
    status, body = request(f"{base}{ep}?{urllib.parse.urlencode(params)}", headers=headers)
    try:
        doc = json.loads(body)
    except ValueError:
        doc = {"error": body[:300].decode(errors="replace")}
    return status, doc


def label_value(v):
    for k in ("stringValue", "intValue", "doubleValue", "boolValue"):
        if k in v:
            return str(v[k])
    return json.dumps(v, sort_keys=True)


def canonical(doc):
    if "traces" in doc:
        return "search", {t.get("traceID", "").lstrip("0") for t in doc.get("traces") or []}
    out = {}
    for s in doc.get("series") or []:
        key = tuple(sorted((l["key"], label_value(l.get("value", {}))) for l in s.get("labels") or []))
        out[key] = [(int(p.get("timestampMs", 0)) // 1000, float(p.get("value", 0))) for p in s.get("samples") or []]
    return "metrics", out


def compare(ref, art):
    (rk, rv), (ak, av) = ref, art
    if rk != ak:
        return "mismatch"
    if rk == "search":
        if not rv and not av:
            return "empty_both"
        if rv == av:
            return "match"
        return "match_count" if len(rv) == len(av) == 20 else "mismatch"
    if not rv and not av:
        return "empty_both"
    if set(rv) != set(av):
        return "mismatch"
    exact = True
    for key in rv:
        a, b = dict(rv[key]), dict(av[key])
        # Tempo leaves empty buckets out; Artemis may write zeros.
        for t in set(a) | set(b):
            x, y = a.get(t, 0.0), b.get(t, 0.0)
            if not close(x, y, 1e-6):
                exact = False
                if not close(x, y, 0.05):
                    return "mismatch"
    return "match" if exact else "close"


def shifted(c, seconds):
    """A metrics answer with every timestamp moved, to test bucket labelling."""
    kind, v = c
    if kind != "metrics":
        return c
    return kind, {k: [(t + seconds, x) for t, x in pts] for k, pts in v.items()}


def diff(ref, art):
    """Where two metrics answers part: series on one side only, first point apart."""
    (rk, rv), (ak, av) = ref, art
    if rk != "metrics" or ak != "metrics":
        return None
    out = {"only_ref": [dict(k) for k in set(rv) - set(av)][:3],
           "only_artemis": [dict(k) for k in set(av) - set(rv)][:3]}
    for key in set(rv) & set(av):
        a, b = dict(rv[key]), dict(av[key])
        for t in sorted(set(a) | set(b)):
            if not close(a.get(t, 0.0), b.get(t, 0.0), 0.05):
                out["first_point"] = {"series": dict(key), "t": t, "ref": a.get(t), "artemis": b.get(t),
                                      "ref_total": round(sum(a.values()), 3), "artemis_total": round(sum(b.values()), 3)}
                return out
    return out


def sample(c):
    kind, v = c
    if kind == "search":
        return sorted(v)[:3] + [f"({len(v)} traces)"]
    return [[dict(k), s[:3]] for k, s in list(v.items())[:2]] + [f"({len(v)} series)"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scale", default="small", choices=sorted(hubgen.TRACE_SCALES))
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--seal", action="store_true", help="seal idle traces into block files")
    args = ap.parse_args()
    with open(os.path.join(HERE, "..", "hub-corpus", "traceql.json")) as f:
        corpus = json.load(f)
    every, minutes = hubgen.TRACE_SCALES[args.scale]
    end_s = int(time.time()) - 5
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    proc = tempo = None
    try:
        tempo, tempo_url, tempo_otlp = start_tempo()
        proc, art_url, art_headers = start_artemis(args.bin, root, args.seal)
        t0 = time.time()
        spans = ingest(args.scale, end_s, [(tempo_otlp + "/v1/traces", {}), (art_url + "/v1/traces", art_headers)])
        ingest_s = time.time() - t0
        time.sleep(25)  # Tempo's ingester and metrics generator settle
        q_end = (int(time.time()) // 60 + 1) * 60
        q_start = q_end - (minutes + 15) * 60
        results = []
        for e in corpus:
            rs, rdoc = evaluate(tempo_url, {}, e, q_start, q_end)
            as_, adoc = evaluate(art_url, art_headers, e, q_start, q_end)
            if rs != 200:
                verdict = "ref_error"
            elif as_ != 200:
                verdict = "rejected"
            else:
                verdict = compare(canonical(rdoc), canonical(adoc))
                if verdict == "mismatch":
                    for shift in (60, -60):
                        if compare(canonical(rdoc), shifted(canonical(adoc), shift)) in ("match", "close"):
                            verdict = f"match_shifted_{shift:+d}s"
                            break
            results.append({"query": e["query"], "endpoint": e.get("endpoint"), "source": e.get("source", "hub"),
                            "served": e.get("served", 0), "verdict": verdict,
                            "artemis_error": None if as_ == 200 else str(adoc.get("error", adoc))[:200],
                            "ref_error": None if rs == 200 else str(rdoc.get("error", rdoc))[:200],
                            **({"ref_sample": sample(canonical(rdoc)), "artemis_sample": sample(canonical(adoc)),
                                "diff": diff(canonical(rdoc), canonical(adoc))}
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
        if tempo is not None:
            subprocess.run(["docker", "rm", "-f", tempo], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)

    counts = collections.Counter(r["verdict"] for r in results)
    by_source = {src: dict(collections.Counter(r["verdict"] for r in results if r["source"] == src))
                 for src in sorted({r["source"] for r in results})}
    served = sum(r["served"] for r in results) or 1
    good = sum(r["served"] for r in results if r["verdict"] in ("match", "close", "match_count"))
    answered = [r for r in results if r["verdict"] not in ("ref_error", "empty_both")]
    summary = {"scale": args.scale, "data": hubgen.trace_summary(args.scale), "spans_written": spans,
               "ingest_seconds": round(ingest_s, 1), "artemis_alive": alive, "sealed_blocks": blocks, "verdicts": dict(counts),
               "by_source": by_source,
               "agree_of_answered": f'{sum(r["verdict"] in ("match", "close", "match_count") for r in answered)}/{len(answered)}',
               "served_weighted_agree_pct": round(100 * good / served, 1)}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, f"traces-{args.scale}{'-sealed' if args.seal else ''}.json"), "w") as f:
        json.dump({"summary": summary, "results": results}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    sys.exit(main())
