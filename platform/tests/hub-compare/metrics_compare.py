#!/usr/bin/env python3
"""Compare Artemis metrics with the hub's VictoriaMetrics on the hub corpus.

Starts VictoriaMetrics v1.154.1 (the hub's version; single-node, which runs
the same query engine as the hub's vmselect) in Docker and artemis-metrics on
loopback, writes the same hub-shaped remote-write bodies to both, runs every
PromQL corpus query against both at the same evaluation time, and classifies
each query:

  match        same series and values (relative tolerance 1e-6)
  close        same series, values within 5 % (extrapolation differences)
  mismatch     both answered, results differ
  empty_both   both answered with no series (the data does not reach it)
  rejected     Artemis refused, the reference answered
  ref_error    the reference refused (not counted against Artemis)

  python3 -I tests/hub-compare/metrics_compare.py [--scale small] [--bin target/debug]
"""
import argparse
import collections
import hashlib
import json
import math
import os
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
sys.path.insert(0, HERE)
import hubgen  # noqa: E402

VM_IMAGE = "victoriametrics/victoria-metrics:v1.154.1"
TOKEN = "hub-compare-" + os.urandom(16).hex()  # Artemis wants 32+ chars
TENANT = "hub"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def request(url, data=None, headers=None, timeout=60):
    req = urllib.request.Request(url, data=data, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()
    except Exception as e:  # noqa: BLE001 - a timeout is a result too
        return 0, f"{type(e).__name__}: {e}".encode()


def wait(url, what, proc=None, headers=None):
    deadline = time.time() + 60
    while time.time() < deadline:
        if proc is not None and proc.poll() is not None:
            raise SystemExit(f"{what} exited with {proc.returncode}")
        status, _ = request(url, headers=headers, timeout=2)
        if status == 200:
            return
        time.sleep(0.3)
    raise SystemExit(f"{what} not ready")


def start_artemis(binary, root, storage="journal"):
    data = os.path.join(root, "metrics")
    os.makedirs(data, mode=0o700)
    bind, admin = free_port(), free_port()
    cfg = os.path.join(root, "metrics.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'admin_bind = "127.0.0.1:{admin}"', f'data_dir = "{data}"',
            "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8",
            # The hub runs VictoriaMetrics: MetricsQL rate/increase, NaN dropped.
            'dialect = "victoriametrics"',
            "[limits]", f'storage = "{storage}"', "max_tenant_series = 100000", "max_total_series = 100000",
            "max_tenant_points = 1000000", "max_total_points = 1000000",
            "max_tenant_state_bytes = 134217728", "max_total_state_bytes = 268435456",
            "max_batch_bytes = 8388608", "max_batch_series = 100000", "max_batch_points = 100000",
            "max_wal_bytes = 268435456",
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "metrics.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-metrics"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-metrics", proc)
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def start_vm():
    port = free_port()
    name = f"hub-compare-vm-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-p", f"127.0.0.1:{port}:8428", VM_IMAGE,
                    "-retentionPeriod=30d", "-search.latencyOffset=0s", "-search.disableCache",
                    "-search.maxPointsPerTimeseries=100000"],
                   check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{port}/health", "victoria-metrics")
    return name, f"http://127.0.0.1:{port}"


def ingest(scale, end_s, targets):
    sent = 0
    for body, samples in hubgen.remote_write_batches(scale, end_s):
        for base, headers in targets:
            h = {"Content-Type": "application/x-protobuf", "Content-Encoding": "snappy",
                 "X-Prometheus-Remote-Write-Version": "0.1.0", **headers}
            status, resp = request(base + "/api/v1/write", data=body, headers=h)
            if status not in (200, 204):
                raise SystemExit(f"write to {base} failed: {status} {resp[:300]!r}")
        sent += samples
    return sent


def evaluate(base, headers, entry, end_s, window_s):
    if entry.get("kind") == "range":
        rng = min(max(entry.get("range_seconds") or [3600]), window_s)
        step = max(rng // 60, 30)
        params = {"query": entry["query"], "start": end_s - rng, "end": end_s, "step": step}
        path = "/api/v1/query_range"
    else:
        params = {"query": entry["query"], "time": end_s}
        path = "/api/v1/query"
    status, body = request(f"{base}{path}?{urllib.parse.urlencode(params)}", headers=headers)
    try:
        doc = json.loads(body)
    except ValueError:
        doc = {"error": body[:300].decode(errors="replace")}
    return status, doc


def canonical(doc):
    """{labels: [(t, v), ...]} with labels as a sorted tuple."""
    data = doc.get("data") or {}
    rtype, result = data.get("resultType"), data.get("result")
    if rtype == "scalar" or rtype == "string":
        return {(): [(float(result[0]), float(result[1]))]}
    out = {}
    for s in result or []:
        key = tuple(sorted((s.get("metric") or {}).items()))
        values = s.get("values") or ([s["value"]] if "value" in s else [])
        out[key] = [(float(t), float(v)) for t, v in values]
    return out


def sample(doc):
    """The first two series of an answer, trimmed, to show what differs."""
    return [[dict(k), v[:3]] for k, v in list(canonical(doc).items())[:2]]


def close(a, b, tol):
    if math.isnan(a) and math.isnan(b):
        return True
    if math.isinf(a) or math.isinf(b):
        return a == b
    return abs(a - b) <= tol * max(1.0, abs(a), abs(b))


def compare(ref, art):
    if set(ref) != set(art):
        return "mismatch"
    if not ref:
        return "empty_both"
    exact = True
    for key in ref:
        rv, av = dict(ref[key]), dict(art[key])
        if set(rv) != set(av):
            return "mismatch"
        for t in rv:
            if not close(rv[t], av[t], 1e-6):
                exact = False
                if not close(rv[t], av[t], 0.05):
                    return "mismatch"
    return "match" if exact else "close"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scale", default="small", choices=sorted(hubgen.SCALES))
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--storage", default="journal", choices=["journal", "tsdb"])
    args = ap.parse_args()
    with open(os.path.join(HERE, "..", "hub-corpus", "promql.json")) as f:
        corpus = json.load(f)
    _, interval, hours = hubgen.SCALES[args.scale]
    end_s = (int(time.time()) - 600) // interval * interval

    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    proc = vm = None
    try:
        vm, vm_url = start_vm()
        proc, art_url, art_headers = start_artemis(args.bin, root, args.storage)
        t0 = time.time()
        samples = ingest(args.scale, end_s, [(vm_url, {}), (art_url, art_headers)])
        ingest_s = time.time() - t0
        request(vm_url + "/internal/force_flush")
        time.sleep(2)
        results = []
        for e in corpus:
            rs, rdoc = evaluate(vm_url, {}, e, end_s, hours * 3600)
            as_, adoc = evaluate(art_url, art_headers, e, end_s, hours * 3600)
            if rs != 200:
                verdict = "ref_error"
            elif as_ != 200:
                verdict = "rejected"
            else:
                verdict = compare(canonical(rdoc), canonical(adoc))
            results.append({"query": e["query"], "source": e.get("source", "hub"), "served": e.get("served", 0),
                            "kind": e.get("kind"), "verdict": verdict,
                            "artemis_error": None if as_ == 200 else str(adoc.get("error", ""))[:200],
                            "ref_series": len(canonical(rdoc)) if rs == 200 else None,
                            "artemis_series": len(canonical(adoc)) if as_ == 200 else None,
                            **({"ref_sample": sample(rdoc), "artemis_sample": sample(adoc)}
                               if verdict == "mismatch" else {})})
        alive = proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
        if vm is not None:
            subprocess.run(["docker", "rm", "-f", vm], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)

    counts = collections.Counter(r["verdict"] for r in results)
    by_source = {src: dict(collections.Counter(r["verdict"] for r in results if r["source"] == src))
                 for src in sorted({r["source"] for r in results})}
    served = sum(r["served"] for r in results) or 1
    good = sum(r["served"] for r in results if r["verdict"] in ("match", "close"))
    answered = [r for r in results if r["verdict"] not in ("ref_error", "empty_both")]
    summary = {"scale": args.scale, "data": hubgen.summary(args.scale), "samples_written": samples,
               "ingest_seconds": round(ingest_s, 1), "artemis_alive": alive, "verdicts": dict(counts),
               "by_source": by_source,
               "match_or_close_of_answered": f'{sum(r["verdict"] in ("match", "close") for r in answered)}/{len(answered)}',
               "served_weighted_match_or_close_pct": round(100 * good / served, 1)}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, f"metrics-{args.scale}{'' if args.storage == 'journal' else '-' + args.storage}.json"), "w") as f:
        json.dump({"summary": summary, "results": results}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    sys.exit(main())
