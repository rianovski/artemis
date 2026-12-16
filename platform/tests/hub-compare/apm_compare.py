#!/usr/bin/env python3
"""R3: the hub's APM pipeline (alloy-apm) next to Artemis'.

Alloy 1.20.1 runs the hub's alloy.apm (alloy-apm.alloy): spans are sanitised,
stored in Tempo 2.8.3, and turned into span metrics (traces_span_metrics_*),
error span metrics (traces_errors_*) and service graph metrics
(traces_service_graph_*), remote-written to VictoriaMetrics 1.154.1. The same
OTLP requests go to artemis-traces; the series it produces in artemis-metrics
and the spans it stores are compared with the reference.

The spans have the shapes the hub receives: SDK and Beyla server spans with
HTTP attributes, client calls between services, database clients (virtual
nodes), messaging producer/consumer pairs, errors with long status messages,
and attributes and messages carrying canary secrets that must not be stored.

  python3 -I tests/hub-compare/apm_compare.py [--reference-only] [--bin target/debug]
"""
import argparse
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
import hashlib  # noqa: E402

import hubgen  # noqa: E402
import agent_lab  # noqa: E402
import traces_compare  # noqa: E402
from metrics_compare import free_port, request, wait  # noqa: E402

ALLOY_IMAGE = "grafana/alloy:v1.20.1"
VM_IMAGE = "victoriametrics/victoria-metrics:v1.154.1"
TEMPO_IMAGE = "grafana/tempo:2.8.3"
POD_NAME = "artemis-alloy-apm-0"
CANARY = "canary-" + os.urandom(6).hex()

RESOURCE = {"k8s.cluster.name": "demo-shop-dev", "k8s.namespace.name": "shop", "artemis.project": "demo-shop-dev",
            "deployment.environment.name": "default"}


def resource(service, **extra):
    return {"service.name": service, **RESOURCE, **extra}


def trace(round_, start):
    """One request through four services, with errors and secrets on some rounds."""
    t = os.urandom(16)
    ids = [os.urandom(8) for _ in range(8)]
    fail = round_ % 4 == 0
    long_message = "upstream failed: " + "x" * 250 if round_ % 8 == 0 else "upstream timeout"
    ms = 1_000_000
    groups = []
    groups.append((resource("frontend", **{"service.version": "1.4.0", "telemetry.sdk.language": "nodejs"}), [
        hubgen._span(t, ids[0], None, "GET /checkout", "server", start, start + (120 + round_) * ms,
                     {"http.request.method": "GET", "http.route": "/checkout",
                      "http.response.status_code": 500 if fail else 200,
                      "url.full": f"https://shop.example/checkout?session={CANARY}&page=2",
                      "http.request.header.authorization": f"Bearer {CANARY}"},
                     error=f"checkout failed token={CANARY}" if fail else None),
        hubgen._span(t, ids[1], ids[0], "POST /api/orders", "client", start + 5 * ms, start + 100 * ms,
                     {"http.request.method": "POST", "server.address": "orders", "http.response.status_code":
                      500 if fail else 201}, error=long_message if fail else None),
    ]))
    groups.append((resource("orders", **{"service.version": "2.0.1",
                                         "process.command_line": f"orders --db-password={CANARY}"}), [
        hubgen._span(t, ids[2], ids[1], "POST /api/orders", "server", start + 8 * ms, start + 95 * ms,
                     {"http.request.method": "POST", "http.route": "/api/orders",
                      "http.status_code": 500 if fail else 201},
                     error=long_message if fail else None),
        hubgen._span(t, ids[3], ids[2], "SELECT orders", "client", start + 10 * ms, start + (40 + round_ % 7) * ms,
                     {"db.system": "postgresql", "db.namespace": "shop", "server.address": "pg.shop",
                      "db.query.text": f"SELECT * FROM orders WHERE id = 42 AND note = '{CANARY}'"}),
        hubgen._span(t, ids[4], ids[2], "orders publish", "producer", start + 50 * ms, start + 55 * ms,
                     {"messaging.system": "kafka", "messaging.destination.name": "orders"}),
        hubgen._span(t, ids[5], ids[2], "GET", "client", start + 60 * ms, start + 70 * ms,
                     {"peer.service": "inventory-legacy", "http.request.method": "GET"}),
    ]))
    groups.append((resource("billing"), [
        hubgen._span(t, ids[6], ids[4], "orders process", "consumer", start + 60 * ms, start + 90 * ms,
                     {"messaging.system": "kafka", "messaging.destination.name": "orders",
                      "password": CANARY}),
        hubgen._span(t, ids[7], ids[6], "redis GET", "client", start + 61 * ms, start + 62 * ms,
                     {"db.system": "redis", "db.statement": f"GET session:{CANARY} 1234"}),
    ]))
    return b"".join(hubgen._resource_spans(r, s) for r, s in groups), t.hex()


def start_reference(root):
    net = f"hub-compare-apm-{os.getpid()}"
    subprocess.run(["docker", "network", "create", net], check=True, stdout=subprocess.DEVNULL)
    vm, tempo, alloy = f"{net}-vm", f"{net}-tempo", f"{net}-alloy"
    vm_port, tempo_port, otlp_port = free_port(), free_port(), free_port()
    subprocess.run(["docker", "run", "-d", "--rm", "--name", vm, "--network", net, "-p", f"127.0.0.1:{vm_port}:8428",
                    VM_IMAGE, "-retentionPeriod=30d", "-search.latencyOffset=0s", "-search.disableCache"],
                   check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["docker", "run", "-d", "--rm", "--name", tempo, "--network", net,
                    "-p", f"127.0.0.1:{tempo_port}:3200",
                    "-v", f"{os.path.join(HERE, 'tempo.yaml')}:/etc/tempo/hub.yaml:ro", TEMPO_IMAGE,
                    "-config.file=/etc/tempo/hub.yaml"], check=True, stdout=subprocess.DEVNULL)
    cfg = os.path.join(root, "apm.alloy")
    with open(os.path.join(HERE, "alloy-apm.alloy")) as f:
        text = f.read().replace("TEMPO_HOST", tempo).replace("VM_HOST", vm)
    with open(cfg, "w") as f:
        f.write(text)
    # Copied in rather than bind-mounted: the Docker VM may not share temp dirs.
    subprocess.run(["docker", "create", "--rm", "--name", alloy, "--network", net, "-e", f"POD_NAME={POD_NAME}",
                    "-p", f"127.0.0.1:{otlp_port}:14318", ALLOY_IMAGE,
                    "run", "/etc/alloy/config.alloy", "--storage.path=/tmp/alloy",
                    "--stability.level=public-preview"], check=True, stdout=subprocess.DEVNULL)  # as on the hub
    subprocess.run(["docker", "cp", cfg, f"{alloy}:/etc/alloy/config.alloy"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["docker", "start", alloy], check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{vm_port}/health", "victoriametrics")
    wait(f"http://127.0.0.1:{tempo_port}/ready", "tempo")
    deadline = time.time() + 90
    while time.time() < deadline:  # Alloy has no readiness route on the OTLP port
        status, _ = request(f"http://127.0.0.1:{otlp_port}/v1/traces", data=b"",
                            headers={"Content-Type": "application/x-protobuf"}, timeout=2)
        if status == 200:
            break
        time.sleep(0.5)
    else:
        logs = subprocess.run(["docker", "logs", alloy], capture_output=True, text=True)
        raise SystemExit("alloy not ready\n" + (logs.stdout + logs.stderr)[-3000:])
    return [alloy, tempo, vm], net, f"http://127.0.0.1:{vm_port}", f"http://127.0.0.1:{tempo_port}", \
        f"http://127.0.0.1:{otlp_port}"


TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"
# The hub's two spanmetrics connectors (alloy-apm.alloy), as artemis-traces settings.
SPAN_METRICS = """
[[apm.span_metrics]]
namespace = "traces.span.metrics"
dimensions = ["k8s.cluster.name", "k8s.namespace.name", "artemis.project", "deployment.environment.name",
  "service.version", "http.response.status_code", "http.status_code"]
histogram_buckets_secs = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2, 5, 10]
cardinality_limit = 10000
expiration_secs = 600
[[apm.span_metrics]]
namespace = "traces.errors"
dimensions = ["k8s.cluster.name", "artemis.project", "artemis.error.message", "http.status_code"]
histogram_buckets_secs = []
cardinality_limit = 3000
expiration_secs = 600
errors_only = true
error_message_attribute = "artemis.error.message"
error_message_max_bytes = 200
"""
# The hub's servicegraph connector "apm" (alloy-apm.alloy).
SERVICE_GRAPH = """
[apm.service_graph]
dimensions = ["k8s.cluster.name", "k8s.namespace.name", "artemis.project", "deployment.environment.name"]
virtual_node_peer_attributes = ["peer.service", "db.namespace", "db.name", "service.peer.name", "server.address",
  "net.peer.name", "db.system.name", "db.system"]
store_ttl_secs = 10
store_max_items = 10000
"""
# The hub's sanitize transform (alloy-apm.alloy), as artemis-traces settings.
SECRET = r"""(?i)(bearer\s+|password[=: ]+|passwd[=: ]+|token[=: ]+|secret[=: ]+|api[_-]?key[=: ]+)[^\s,;"']+"""
SANITIZE = "\n".join([
    "[redact]",
    'drop_resource_attributes = ["process.command_args", "process.command_line"]',
    'drop_span_attributes_matching = "(?i).*(authorization|cookie|password|passwd|secret|token|api[_.-]?key).*"',
] + [
    f'[[redact.replace]]\ntarget = "{target}"\n' + (f'attribute = "{attr}"\n' if attr else "")
    + f'pattern = {json.dumps(pattern)}\nreplacement = {json.dumps(repl)}'
    for target, attr, pattern, repl in [
        ("span_attribute", "db.query.text", "'[^']*'", "'?'"),
        ("span_attribute", "db.query.text", r"\b[0-9]+\b", "?"),
        ("span_attribute", "db.statement", "'[^']*'", "'?'"),
        ("span_attribute", "db.statement", r"\b[0-9]+\b", "?"),
        ("span_attribute", "url.query", "=([^&]*)", "=?"),
        ("span_attribute", "url.full", "=([^&#]*)", "=?"),
        ("status_message", None, SECRET, "${1}[REDACTED]"),
        ("event_attribute", "exception.message", SECRET, "${1}[REDACTED]"),
        ("event_attribute", "exception.stacktrace", SECRET, "${1}[REDACTED]"),
    ]
])


def start_artemis(binary, root):
    """artemis-metrics with the hub's relabel (collector_hub = the APM pod's
    name), and artemis-traces sending span metrics to it."""
    data = os.path.join(root, "metrics")
    os.makedirs(data, mode=0o700)
    bind, admin = free_port(), free_port()
    cfg = os.path.join(root, "metrics.toml")
    verifier = hashlib.sha256(TOKEN.encode()).hexdigest()
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'admin_bind = "127.0.0.1:{admin}"', f'data_dir = "{data}"',
            "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8", 'dialect = "victoriametrics"',
            "[otlp]", 'projection = "alloy"', "scope_name_label = true", 'le_format = "prometheus3"',
            "exported_job_instance = true", "drop_target_info_without_job = true",
            "[otlp.static_labels]", 'job = "unified-agent"', 'instance = "127.0.0.1:19091"',
            f'collector_hub = "{POD_NAME}"',
            "[[credentials]]", f'tenant = "{TENANT}"', f'token_sha256 = "{verifier}"', 'access = "read_write"', ""]))
    metrics = subprocess.Popen([os.path.join(binary, "artemis-metrics"), "--config", cfg],
                               stdout=open(os.path.join(root, "metrics.log"), "w"), stderr=subprocess.STDOUT)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-metrics", metrics)
    data = os.path.join(root, "traces")
    os.makedirs(data, mode=0o700)
    tbind, grpc, tadmin = free_port(), free_port(), free_port()
    cfg = os.path.join(root, "traces.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{tbind}"', f'grpc_bind = "127.0.0.1:{grpc}"', f'admin_bind = "127.0.0.1:{tadmin}"',
            f'data_dir = "{data}"', "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8",
            "[limits]", "max_tenant_spans = 100000", "max_total_spans = 200000", "max_query_spans = 200000",
            "max_tenant_bytes = 134217728", "max_total_bytes = 268435456",
            "[indexes]", f"resource_attributes = {traces_compare.toml_list(traces_compare.RESOURCE_INDEX)}",
            f"span_attributes = {traces_compare.toml_list(traces_compare.SPAN_INDEX)}",
            "[apm]", f'tenant = "{TENANT}"', f'metrics_endpoint = "http://127.0.0.1:{bind}/v1/metrics"',
            'token_env = "ARTEMIS_APM_TOKEN"', "flush_interval_secs = 5",
            SPAN_METRICS, SERVICE_GRAPH, SANITIZE,
            "[[credentials]]", f'tenant = "{TENANT}"', f'token_sha256 = "{verifier}"', 'access = "read_write"', ""]))
    traces = subprocess.Popen([os.path.join(binary, "artemis-traces"), "--config", cfg],
                              stdout=open(os.path.join(root, "traces.log"), "w"), stderr=subprocess.STDOUT,
                              env={**os.environ, "ARTEMIS_APM_TOKEN": TOKEN})
    wait(f"http://127.0.0.1:{tadmin}/readyz", "artemis-traces", traces)
    headers = {"Authorization": f"Bearer {TOKEN}"}
    return [metrics, traces], f"http://127.0.0.1:{bind}", f"http://127.0.0.1:{tbind}", headers, \
        f"http://127.0.0.1:{tadmin}/metrics"


def compare(ref, art, names):
    """Series of the given metric names: labels and last value."""
    pick = lambda d: {k: v for k, v in d.items() if dict(k)["__name__"] in names}  # noqa: E731
    r, a = pick(ref), pick(art)
    differ = [[dict(k), r[k], a[k]] for k in set(r) & set(a) if abs(r[k] - a[k]) > 1e-9 * max(abs(r[k]), 1)]
    return {"reference": len(r), "artemis": len(a), "agree": bool(r) and set(r) == set(a) and not differ,
            "only_reference": [dict(k) for k in sorted(set(r) - set(a))][:5],
            "only_artemis": [dict(k) for k in sorted(set(a) - set(r))][:5], "values_differ": differ[:5]}


def stored(base, headers, trace_id):
    """A stored trace as comparable spans, and how often the canary is in it."""
    status, body = request(f"{base}/api/v2/traces/{trace_id}", headers=headers)
    if status != 200:
        return status, set(), 0
    doc = json.loads(body)
    doc = doc.get("trace", doc)
    out = set()
    for rs in doc.get("resourceSpans") or doc.get("batches") or []:
        res = tuple(sorted((a["key"], agent_lab.any_value(a.get("value")))
                           for a in (rs.get("resource") or {}).get("attributes", [])))
        for ss in rs.get("scopeSpans") or []:
            for sp in ss.get("spans") or []:
                out.add((sp["spanId"], sp.get("name"),
                         tuple(sorted((a["key"], agent_lab.any_value(a.get("value")))
                                      for a in sp.get("attributes", []))),
                         json.dumps(sp.get("status") or {}, sort_keys=True), res))
    return status, out, body.decode().count(CANARY)


def series_values(base, headers, at_s):
    params = {"query": 'last_over_time({__name__=~"traces_.+"}[10m])', "time": at_s}
    status, body = request(f"{base}/api/v1/query?{urllib.parse.urlencode(params)}", headers=headers)
    if status != 200:
        raise SystemExit(f"query on {base} failed: {status} {body[:300]!r}")
    return {tuple(sorted(s["metric"].items())): float(s["value"][1]) for s in json.loads(body)["data"]["result"]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--rounds", type=int, default=12)
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--reference-only", action="store_true", help="print the reference series and stop")
    args = ap.parse_args()
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    os.chmod(root, 0o700)
    containers, net, procs = [], None, []
    try:
        containers, net, vm_url, tempo_url, alloy_url = start_reference(root)
        if not args.reference_only:
            procs, am_url, at_url, headers, traces_stats = start_artemis(args.bin, root)
        traces = []
        for n in range(args.rounds):
            body, trace_id = trace(n, time.time_ns() - 200_000_000)
            status, resp = request(f"{alloy_url}/v1/traces", data=body,
                                   headers={"Content-Type": "application/x-protobuf"})
            if status != 200:
                raise SystemExit(f"alloy refused round {n}: {status} {resp[:300]!r}")
            if procs:
                status, resp = request(f"{at_url}/v1/traces", data=body,
                                       headers={"Content-Type": "application/x-protobuf", **headers})
                if status != 200:
                    raise SystemExit(f"artemis-traces refused round {n}: {status} {resp[:300]!r}")
            traces.append(trace_id)
            time.sleep(1)
        # Alloy turns half edges into virtual ones only when spans arrive after
        # the store TTL, so one internal span (no edge of its own) follows it.
        time.sleep(12)
        nudge = hubgen._resource_spans(resource("nudge"), [
            hubgen._span(os.urandom(16), os.urandom(8), None, "tick", "internal", time.time_ns() - 1_000_000,
                         time.time_ns(), {})])
        for url, extra in [(alloy_url, {})] + ([(at_url, headers)] if procs else []):
            status, resp = request(f"{url}/v1/traces", data=nudge,
                                   headers={"Content-Type": "application/x-protobuf", **extra})
            if status != 200:
                raise SystemExit(f"{url} refused the nudge: {status} {resp[:300]!r}")
        time.sleep(25)  # batch, two metric flushes and remote write
        at = int(time.time())
        ref = series_values(vm_url, {}, at)
        if args.reference_only:
            for k, v in sorted(ref.items()):
                print(v, dict(k))
            print(len(ref), "series")
            return 0
        art = series_values(am_url, headers, at)
        spans = {"traces": len(traces), "agree": 0, "differ": [], "canary_reference": 0, "canary_artemis": 0}
        for trace_id in traces:
            rs, ref_spans, ref_canary = stored(tempo_url, {}, trace_id)
            as_, art_spans, art_canary = stored(at_url, headers, trace_id)
            spans["canary_reference"] += ref_canary
            spans["canary_artemis"] += art_canary
            if rs == 200 and as_ == 200 and ref_spans and ref_spans == art_spans:
                spans["agree"] += 1
            elif len(spans["differ"]) < 3:
                spans["differ"].append({"trace": trace_id, "status": [rs, as_],
                                        "only_reference": [list(x) for x in sorted(ref_spans - art_spans)][:2],
                                        "only_artemis": [list(x) for x in sorted(art_spans - ref_spans)][:2]})
        stats = request(traces_stats)[1].decode()
        apm_stats = [line for line in stats.splitlines()
                     if ("apm_" in line or "redacted" in line) and not line.startswith("#")]
        logs = {name: open(os.path.join(root, f"{name}.log")).read().splitlines()[-5:] for name in ("traces", "metrics")}
        alive = all(p.poll() is None for p in procs)
    finally:
        for p in procs:
            p.terminate()
            try:
                p.wait(timeout=15)
            except subprocess.TimeoutExpired:
                p.kill()
        for c in containers:
            subprocess.run(["docker", "rm", "-f", c], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if net:
            subprocess.run(["docker", "network", "rm", net], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)
    groups = {
        "span_metrics": {"traces_span_metrics_calls_total", "traces_span_metrics_duration_seconds_bucket",
                         "traces_span_metrics_duration_seconds_sum", "traces_span_metrics_duration_seconds_count"},
        "error_metrics": {"traces_errors_calls_total"},
        "service_graph": {"traces_service_graph_request_total", "traces_service_graph_request_failed_total",
                          *(f"traces_service_graph_request_{side}_seconds_{part}"
                            for side in ("client", "server") for part in ("bucket", "sum", "count"))},
    }
    results = {name: compare(ref, art, names) for name, names in groups.items()}
    summary = {"alloy": ALLOY_IMAGE, "rounds": args.rounds, "artemis_alive": alive, "apm_exports": apm_stats,
               **{name: f'{r["artemis"]}/{r["reference"]} series, {"agree" if r["agree"] else "differ"}'
                  for name, r in results.items()},
               "stored_traces": f'{spans["agree"]}/{spans["traces"]} agree',
               "canary_in_stored_traces": {"reference": spans["canary_reference"],
                                           "artemis": spans["canary_artemis"]}}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "apm.json"), "w") as f:
        json.dump({"summary": summary, "results": results, "stored": spans, "logs": logs}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))
    ok = alive and all(r["agree"] for r in results.values()) and spans["agree"] == spans["traces"] \
        and spans["canary_artemis"] == spans["canary_reference"]
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
