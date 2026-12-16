#!/usr/bin/env python3
"""Compare Artemis profiles with the hub's Pyroscope (1.18.1).

Both receive the same `push.v1.PusherService/Push` requests (Connect unary
`application/proto`, gzip body, gzipped pprof inside), shaped like
artemis-sensor's: `__name__`, `__delta__="false"`, `otel_scope_*`, cluster,
node and a `service_name` per target. Every profile type Artemis Insight queries is
pushed: process_cpu, memory (alloc/inuse objects and bytes), wall, offcpu,
goroutine, block and mutex.

Alloy's `pyroscope.ebpf` pushes are sent too, as the hub's gateway saw them
(uncompressed `application/proto`): OTel-style dotted label names
(`service.name`, `k8s.pod.name`), a 1500-byte value, and stacks of 290 and
1200 frames (Pyroscope cuts samples deeper than 1000). Pushes Pyroscope
refuses (a dotted name that clashes after sanitizing, 31 labels, a 2049-byte
value, a name starting with a digit) must be refused by both.

Artemis runs with small seal limits, so most answers come from sealed blocks
rather than its in-memory head; the summary records its block count.

Then the querier RPCs Artemis Insight calls run on both through Connect JSON:
ProfileTypes, LabelNames, LabelValues, Series, SelectMergeStacktraces and
SelectSeries. Each check is `match` or `mismatch` with a diff.

  python3 -I tests/hub-compare/profiles_compare.py [--bin target/debug]
"""
import argparse
import collections
import gzip
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from metrics_compare import free_port, request, wait  # noqa: E402

PYROSCOPE_IMAGE = "grafana/pyroscope:1.18.1"
TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"
SERVICES = ["checkout", "chat-gateway", "ebpf/vm/postgres"]
FUNCTIONS = ["main", "serve", "handle", "query", "encode", "decode", "alloc", "lock", "read", "write", "gc"]
# __name__, [(sample type, unit)], (period type, unit), period
TYPES = [
    ("process_cpu", [("cpu", "nanoseconds")], ("cpu", "nanoseconds"), 10_000_000),
    ("memory", [("alloc_objects", "count"), ("alloc_space", "bytes"), ("inuse_objects", "count"),
                ("inuse_space", "bytes")], ("space", "bytes"), 524_288),
    ("wall", [("wall", "nanoseconds")], ("wall", "nanoseconds"), 10_000_000),
    ("offcpu", [("offcpu", "nanoseconds")], ("", ""), 0),
    ("goroutine", [("goroutine", "count")], ("goroutine", "count"), 1),
    ("block", [("contentions", "count"), ("delay", "nanoseconds")], ("contentions", "count"), 1),
    ("mutex", [("contentions", "count"), ("delay", "nanoseconds")], ("contentions", "count"), 1),
]


# --- protobuf ----------------------------------------------------------------

def varint(n):
    n &= (1 << 64) - 1
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def tag(field, wire):
    return varint(field << 3 | wire)


def uint(field, n):
    return tag(field, 0) + varint(n) if n else b""


def blob(field, data):
    if isinstance(data, str):
        data = data.encode()
    return tag(field, 2) + varint(len(data)) + data


def packed(field, values):
    return blob(field, b"".join(varint(v) for v in values)) if values else b""


def pprof(types, period_type, period, stacks, time_ns, duration_ns):
    """stacks: [([function names, leaf first], [value per sample type])]"""
    strings = [""]
    index = {"": 0}

    def s(text):
        if text not in index:
            index[text] = len(strings)
            strings.append(text)
        return index[text]

    out = b""
    for kind, unit in types:
        out += blob(1, uint(1, s(kind)) + uint(2, s(unit)))
    functions, locations = {}, {}
    for names, values in stacks:
        refs = []
        for name in names:
            if name not in functions:
                functions[name] = len(functions) + 1
                locations[name] = len(locations) + 1
            refs.append(locations[name])
        out += blob(2, packed(1, refs) + packed(2, values))
    out += blob(3, uint(1, 1) + uint(2, 0x400000) + uint(3, 0x800000) + uint(5, s("/app/bin")))
    for name, fid in functions.items():
        out += blob(4, uint(1, locations[name]) + uint(2, 1) + uint(3, 0x400000 + fid * 16)
                    + blob(4, uint(1, fid) + uint(2, 10 + fid)))
    for name, fid in functions.items():
        out += blob(5, uint(1, fid) + uint(2, s(name)) + uint(3, s(name)) + uint(4, s(f"{name}.go")))
    if period_type[0]:
        out += blob(11, uint(1, s(period_type[0])) + uint(2, s(period_type[1])))
    # Every string is interned by now: the table must hold each index used.
    for text in strings:
        out += blob(6, text)
    out += uint(9, time_ns) + uint(10, duration_ns) + uint(12, period)
    return out


ALLOY_SERVICES = ["alloy/ebpf-api", "alloy/ebpf-worker"]
LONG_VALUE = "c" * 1500


def deep_stack(depth, tag):
    """Leaf first: `{tag}_1` is the leaf, `{tag}_{depth}` the root."""
    return [f"{tag}_{level}" for level in range(1, depth + 1)]


def alloy_labels(service, extra=()):
    labels = [("__name__", "process_cpu"), ("service_name", service), ("service.name", service),
              ("k8s.pod.name", service.split("/")[1] + "-7d9c"), ("k8s.namespace.name", "artemis"),
              ("process.command_line", LONG_VALUE), ("cluster", "lab")]
    return labels + list(extra)


def series_message(labels, raw):
    return blob(1, b"".join(blob(1, blob(1, k) + blob(2, v)) for k, v in labels) + blob(2, blob(1, raw)))


def alloy_bodies(end_ns, minutes=10, every_s=15):
    """pyroscope.ebpf pushes: one series per target, plain (not gzipped)."""
    rng = random.Random(11)
    for step in range(minutes * 60 // every_s):
        time_ns = end_ns - (minutes * 60 - step * every_s) * 1_000_000_000
        series = b""
        for service in ALLOY_SERVICES:
            stacks = [(rng.sample(FUNCTIONS, rng.randint(2, 5)), [rng.randint(1, 50) * 10_000_000])
                      for _ in range(4)]
            stacks.append((deep_stack(290, "hub"), [rng.randint(1, 9) * 10_000_000]))
            stacks.append((deep_stack(1200, "deep"), [rng.randint(1, 9) * 10_000_000]))
            raw = pprof([("cpu", "nanoseconds")], ("cpu", "nanoseconds"), 10_000_000, stacks, time_ns,
                        every_s * 1_000_000_000)
            series += series_message(alloy_labels(service), raw)
        yield series


def refused_bodies(end_ns):
    """Pushes Pyroscope 1.18.1 refuses (pkg/validation ValidateLabels)."""
    raw = pprof([("cpu", "nanoseconds")], ("cpu", "nanoseconds"), 10_000_000, [(["main"], [10_000_000])],
                end_ns - 120_000_000_000, 15_000_000_000)
    service = ALLOY_SERVICES[0]
    cases = {
        "sanitized duplicate with another value": [("service.name", "other")],
        "31 label names": [(f"extra_{i}", "1") for i in range(24)],
        "2049-byte value": [("big", "v" * 2049)],
        "name starting with a digit": [("1st", "x")],
        "name with a dash": [("pod-name", "x")],
    }
    for why, extra in cases.items():
        # Seven labels of their own: with 24 more, 31 (Pyroscope counts
        # before sanitized names merge).
        yield why, series_message(alloy_labels(service, extra), raw)


def push_bodies(end_ns, minutes=10, every_s=15):
    rng = random.Random(7)
    for step in range(minutes * 60 // every_s):
        time_ns = end_ns - (minutes * 60 - step * every_s) * 1_000_000_000
        series = b""
        for name, types, period_type, period in TYPES:
            for service in SERVICES:
                stacks = []
                for _ in range(6):
                    depth = rng.randint(2, 5)
                    names = rng.sample(FUNCTIONS, depth)
                    stacks.append((names, [rng.randint(1, 50) * max(period, 1) for _ in types]))
                labels = [("__name__", name), ("__delta__", "false"), ("otel_scope_name", "artemis-sensor"),
                          ("otel_scope_version", "0.0.0"), ("cluster", "lab"), ("node", "node-0"),
                          ("service_name", service)]
                raw = gzip.compress(pprof(types, period_type, period, stacks, time_ns, every_s * 1_000_000_000))
                series += blob(1, b"".join(blob(1, blob(1, k) + blob(2, v)) for k, v in labels)
                               + blob(2, blob(1, raw)))
        yield gzip.compress(series)


# --- services ----------------------------------------------------------------

def start_artemis(binary, root):
    data = os.path.join(root, "profiles")
    os.makedirs(data, mode=0o700)
    bind, admin = free_port(), free_port()
    cfg = os.path.join(root, "profiles.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'admin_bind = "127.0.0.1:{admin}"', f'data_dir = "{data}"',
            "retention_secs = 1296000", "maintenance_interval_secs = 60",
            # Seal often, so answers come from blocks rather than the head.
            "seal_bytes = 1048576", "seal_age_secs = 60", "seal_grace_secs = 10",
            "max_inflight_requests = 8", "max_tenant_requests = 8",
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "profiles.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-profiles"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-profiles", proc)
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}, f"http://127.0.0.1:{admin}"


def start_pyroscope():
    port = free_port()
    name = f"hub-compare-pyroscope-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--rm", "--name", name, "-p", f"127.0.0.1:{port}:4040",
                    # Its own profiles would land in every unscoped answer.
                    PYROSCOPE_IMAGE, "-self-profiling.disable-push=true"], check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{port}/ready", "pyroscope")
    return name, f"http://127.0.0.1:{port}"


def rpc(base, headers, method, body):
    status, raw = request(f"{base}/{method}", data=json.dumps(body).encode(),
                          headers={"Content-Type": "application/json", **headers})
    try:
        return status, json.loads(raw or b"{}")
    except ValueError:
        return status, {"error": raw[:300].decode(errors="replace")}


# --- canonical answers ---------------------------------------------------------

def labels_of(entry):
    return tuple(sorted((label["name"], label["value"]) for label in entry.get("labels") or []))


def flame(doc):
    """Total and value per stack (root to leaf) from a flamegraph's levels."""
    graph = doc.get("flamegraph") or {}
    names = graph.get("names") or []
    stacks = collections.Counter()
    parents = []  # per level: [(start, end, path)]
    for depth, level in enumerate(graph.get("levels") or []):
        values = [int(v) for v in level.get("values") or []]
        offset, current = 0, []
        for i in range(0, len(values), 4):
            offset += values[i]
            total, self_, name = values[i + 1], values[i + 2], names[values[i + 3]]
            path = (name,)
            for start, end, parent in parents:
                if start <= offset < end or (start == offset == end):
                    path = parent + (name,)
                    break
            current.append((offset, offset + total, path))
            if self_:
                stacks[path] += self_
            offset += total
        parents = current
    return int(graph.get("total") or 0), dict(stacks)


def series_points(doc):
    out = {}
    for s in doc.get("series") or []:
        out[labels_of(s)] = sorted((int(p["timestamp"]), float(p["value"])) for p in s.get("points") or [])
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    end_ns = (int(time.time()) - 60) * 1_000_000_000
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    proc = pyro = None
    checks = []
    try:
        pyro, pyro_url = start_pyroscope()
        proc, art_url, art_headers, art_admin = start_artemis(args.bin, root)
        pushes = 0
        alloy = alloy_bodies(end_ns)
        for body in push_bodies(end_ns):
            for base, headers in [(pyro_url, {}), (art_url, art_headers)]:
                status, resp = request(f"{base}/push.v1.PusherService/Push", data=body,
                                       headers={"Content-Type": "application/proto", "Content-Encoding": "gzip",
                                                **headers})
                if status != 200:
                    raise SystemExit(f"push to {base} failed: {status} {resp[:300]!r}")
            # Alloy's push of the same moment, uncompressed.
            body = next(alloy)
            for base, headers in [(pyro_url, {}), (art_url, art_headers)]:
                status, resp = request(f"{base}/push.v1.PusherService/Push", data=body,
                                       headers={"Content-Type": "application/proto", **headers})
                if status != 200:
                    raise SystemExit(f"Alloy-shaped push to {base} failed: {status} {resp[:300]!r}")
            pushes += 1
        for why, body in refused_bodies(end_ns):
            statuses = []
            for base, headers in [(pyro_url, {}), (art_url, art_headers)]:
                status, _ = request(f"{base}/push.v1.PusherService/Push", data=body,
                                    headers={"Content-Type": "application/proto", **headers})
                statuses.append(status)
            checks.append({"method": "Push (refused)", "request": why, "statuses": statuses,
                           "verdict": "match" if statuses[0] // 100 == statuses[1] // 100 == 4 else "mismatch"})
        time.sleep(15)  # Pyroscope's ingester makes pushes queryable
        start_ms = end_ns // 1_000_000 - 3_600_000
        end_ms = end_ns // 1_000_000 + 120_000
        window = {"start": start_ms, "end": end_ms}

        def both(method, body, canon):
            rs, rdoc = rpc(pyro_url, {}, f"querier.v1.QuerierService/{method}", body)
            as_, adoc = rpc(art_url, art_headers, f"querier.v1.QuerierService/{method}", body)
            entry = {"method": method, "request": body}
            if rs != 200:
                entry.update(verdict="ref_error", ref_error=str(rdoc)[:200])
            elif as_ != 200:
                entry.update(verdict="rejected", artemis_error=str(adoc)[:300])
            else:
                ref, art = canon(rdoc), canon(adoc)
                if ref == art:
                    entry["verdict"] = "match" if ref else "empty_both"
                else:
                    entry["verdict"] = "mismatch"
                    if isinstance(ref, (set, frozenset)):
                        entry["only_ref"] = sorted(map(str, ref - art))[:10]
                        entry["only_artemis"] = sorted(map(str, art - ref))[:10]
                    else:
                        entry["ref"] = str(ref)[:600]
                        entry["artemis"] = str(art)[:600]
            checks.append(entry)

        both("ProfileTypes", window, lambda d: {t["ID"] for t in d.get("profileTypes") or []})
        both("LabelNames", {**window, "matchers": []}, lambda d: set(d.get("names") or []))
        cpu = '{__profile_type__="process_cpu:cpu:nanoseconds:cpu:nanoseconds"}'
        # Grafana's query editor scopes discovery to the chosen profile type.
        both("LabelNames", {**window, "matchers": [cpu]}, lambda d: set(d.get("names") or []))
        both("Series", {**window, "matchers": [cpu]}, lambda d: {labels_of(s) for s in d.get("labelsSet") or []})
        for label in ("service_name", "__name__", "cluster", "otel_scope_name", "__profile_type__",
                      "__service_name__", "__type__"):
            both("LabelValues", {**window, "name": label, "matchers": []}, lambda d: set(d.get("names") or []))
        both("Series", {**window, "matchers": ['{service_name="checkout"}'],
                        "labelNames": ["service_name", "__name__", "__profile_type__"]},
             lambda d: {labels_of(s) for s in d.get("labelsSet") or []})
        # Alloy's series: sanitized names, the long value, deep stacks.
        for label in ("k8s_pod_name", "k8s_namespace_name", "process_command_line"):
            both("LabelValues", {**window, "name": label, "matchers": []}, lambda d: set(d.get("names") or []))
        alloy_matcher = f'{{service_name="{ALLOY_SERVICES[0]}"}}'
        both("Series", {**window, "matchers": [alloy_matcher]},
             lambda d: {labels_of(s) for s in d.get("labelsSet") or []})
        both("LabelNames", {**window, "matchers": [alloy_matcher]}, lambda d: set(d.get("names") or []))
        alloy_cpu = "process_cpu:cpu:nanoseconds:cpu:nanoseconds"
        for selector in (alloy_matcher, '{k8s_namespace_name="artemis"}'):
            both("SelectMergeStacktraces", {**window, "profileTypeID": alloy_cpu, "labelSelector": selector,
                                            "maxNodes": 16384}, flame)
        for name, types, period_type, _ in TYPES:
            for kind, unit in types:
                tid = f"{name}:{kind}:{unit}:{period_type[0]}:{period_type[1]}"
                for selector in ("{}", '{service_name="checkout"}'):
                    both("SelectMergeStacktraces", {**window, "profileTypeID": tid, "labelSelector": selector,
                                                    "maxNodes": 16384}, flame)
                both("SelectSeries", {**window, "profileTypeID": tid, "labelSelector": "{}",
                                      "groupBy": ["service_name"], "step": 60}, series_points)
        alive = proc.poll() is None
        _, metrics = request(f"{art_admin}/metrics")
        blocks = next((int(line.split()[-1]) for line in metrics.decode().splitlines()
                       if line.startswith("artemis_profiles_blocks ")), None)
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
        if pyro is not None:
            subprocess.run(["docker", "rm", "-f", pyro], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)

    counts = collections.Counter(c["verdict"] for c in checks)
    by_method = {m: dict(collections.Counter(c["verdict"] for c in checks if c["method"] == m))
                 for m in sorted({c["method"] for c in checks})}
    summary = {"pushes": pushes, "series_per_push": len(TYPES) * len(SERVICES),
               "alloy_series_per_push": len(ALLOY_SERVICES), "artemis_blocks": blocks, "artemis_alive": alive,
               "verdicts": dict(counts), "by_method": by_method}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "profiles.json"), "w") as f:
        json.dump({"summary": summary, "checks": checks}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    sys.exit(main())
