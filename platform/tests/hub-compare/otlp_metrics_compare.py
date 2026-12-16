#!/usr/bin/env python3
"""Compare Artemis' Alloy-compatible OTLP metrics projection with the hub's Alloy.

The hub turns OTLP metrics into series with Alloy 1.20.1 (`unified-hub-config`
alloy.lb: scope labels transform, otelcol.exporter.prometheus with
resource_to_telemetry_conversion, prometheus.relabel) and writes them to
VictoriaMetrics. Here Alloy runs that metrics block in Docker and writes to a
VictoriaMetrics container; artemis-metrics receives the same OTLP requests
directly, with `[otlp] projection = "alloy"`. Series (label sets) and their
values are then compared.

The requests have the artemis-sensor's shape (crates/agent/src/otlp.rs): one
resource with service.name and service.instance.id, scope artemis-sensor,
cluster/node on every point, Prometheus-style names, gauges by default,
cumulative monotonic sums when typed counters are on, explicit histograms and
summaries. A few SDK-style shapes (dotted names, units, extra resource
attributes, a resource without service.name) check the naming rules too.

  python3 -I tests/hub-compare/otlp_metrics_compare.py [--bin target/debug]
"""
import argparse
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from metrics_compare import close, free_port, request, wait  # noqa: E402

ALLOY_IMAGE = "grafana/alloy:v1.20.1"
ROUNDS, EVERY_S = 4, 5
VM_IMAGE = "victoriametrics/victoria-metrics:v1.154.1"
TOKEN = "hub-compare-" + os.urandom(16).hex()
TENANT = "hub"

# The metrics half of the hub's alloy.lb, read from unified-hub-config, less
# one statement: the hub also copies the scope version into
# `otel_scope_version`, and with it Alloy 1.20.1 passes nothing but target_info
# (reproduced here, and the hub's OTLP path holds only target_info; the agent's
# data comes over remote write 2.0 without otel_scope_version). Artemis'
# projection never writes otel_scope_version, so the reference leaves it out.
ALLOY_CONFIG = """
otelcol.receiver.otlp "agents" {
  http { endpoint = "0.0.0.0:4318" }
  output { metrics = [otelcol.processor.transform.scope_labels.input] }
}
otelcol.processor.transform "scope_labels" {
  error_mode = "ignore"
  metric_statements {
    context = "datapoint"
    statements = [
      "set(datapoint.attributes[\\"otel_scope_name\\"], instrumentation_scope.name) where instrumentation_scope.name != \\"\\"",
    ]
  }
  output { metrics = [otelcol.exporter.prometheus.hub.input] }
}
otelcol.exporter.prometheus "hub" {
  resource_to_telemetry_conversion = true
  forward_to = [prometheus.relabel.hub.receiver]
}
prometheus.relabel "hub" {
  rule {
    source_labels = ["job"]
    regex = "(.+)"
    target_label = "exported_job"
  }
  rule {
    source_labels = ["instance"]
    regex = "(.+)"
    target_label = "exported_instance"
  }
  rule {
    source_labels = ["__name__", "exported_job"]
    regex = "target_info;"
    action = "drop"
  }
  rule {
    source_labels = ["le"]
    regex = "([0-9]+)"
    target_label = "le"
    replacement = "$1.0"
  }
  rule {
    target_label = "job"
    replacement = "unified-agent"
  }
  rule {
    target_label = "instance"
    replacement = "127.0.0.1:19091"
  }
  rule {
    target_label = "collector_hub"
    replacement = "artemis-hub"
  }
  forward_to = [prometheus.remote_write.hub.receiver]
}
prometheus.remote_write "hub" {
  endpoint {
    url = "http://VM_HOST:8428/api/v1/write"
    queue_config { batch_send_deadline = "1s" }
  }
}
"""


# --- protobuf, by hand (no dependency) ---------------------------------------
def varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def ld(tag, payload):
    return varint(tag << 3 | 2) + varint(len(payload)) + payload


def vi(tag, n):
    return varint(tag << 3) + varint(n)


def f64(tag, x):
    return varint(tag << 3 | 1) + struct.pack("<d", x)


def fx64(tag, n):
    return varint(tag << 3 | 1) + struct.pack("<Q", n)


def kv(key, value):
    return ld(1, key.encode()) + ld(2, ld(1, value.encode()))


def attrs(tag, pairs):
    return b"".join(ld(tag, kv(k, v)) for k, v in pairs)


def number_point(labels, t, value, start):
    return attrs(7, labels) + fx64(2, start) + fx64(3, t) + f64(4, value)


def histogram_point(labels, t, start, bounds, counts, total):
    body = attrs(9, labels) + fx64(2, start) + fx64(3, t) + fx64(4, sum(counts)) + f64(5, total)
    body += ld(6, b"".join(struct.pack("<Q", c) for c in counts))
    body += ld(7, b"".join(struct.pack("<d", b) for b in bounds))
    return body


def summary_point(labels, t, start, count, total, quantiles):
    body = attrs(7, labels) + fx64(2, start) + fx64(3, t) + fx64(4, count) + f64(5, total)
    for q, v in quantiles:
        body += ld(6, f64(1, q) + f64(2, v))
    return body


def metric(name, data_tag, data, unit=""):
    return ld(1, name.encode()) + (ld(3, unit.encode()) if unit else b"") + ld(data_tag, data)


def gauge(name, points, unit=""):
    return metric(name, 5, b"".join(ld(1, p) for p in points), unit)


def sum_(name, points, monotonic=True, unit="", temporality=2):
    return metric(name, 7, b"".join(ld(1, p) for p in points) + vi(2, temporality) + vi(3, int(monotonic)), unit)


def histogram(name, points, unit=""):
    return metric(name, 9, b"".join(ld(1, p) for p in points) + vi(2, 2), unit)


def summary(name, points, unit=""):
    return metric(name, 11, b"".join(ld(1, p) for p in points), unit)


def request_body(resource, scope, metrics):
    scope_msg = (ld(1, scope[0].encode()) + (ld(2, scope[1].encode()) if scope[1] else b"")) if scope else b""
    sm = (ld(1, scope_msg) if scope else b"") + b"".join(ld(2, m) for m in metrics)
    rm = ld(1, attrs(1, resource)) + ld(2, sm)
    return ld(1, rm)


# --- data --------------------------------------------------------------------
def requests(t, n, start):
    """(body, description) for one round's requests, stamped t (ns); n moves the values.

    Rounds are sent live: Alloy 1.20.1 passes on nothing but target_info for
    points stamped a minute in the past, so backfilled data cannot be used.
    """
    out = []
    node = [("cluster", "demo-shop-dev"), ("node", "aks-node-0")]
    agent = [
        gauge("node_cpu_seconds_total", [number_point(node + [("cpu", "0"), ("mode", "idle")], t, 1000.5 * n, start),
                                         number_point(node + [("cpu", "1"), ("mode", "user")], t, 20.0 * n, start)]),
        gauge("kube_pod_status_phase", [number_point(node + [("namespace", "ns"), ("pod", "p-1"), ("phase", "Running"),
                                                              ("component", "kube-state-metrics")], t, 1.0, start)]),
        gauge("artemis_process_cpu_percent", [number_point(node + [("pid", "1"), ("comm", "")], t, 0.25 * n, start)]),
        sum_("artemis_sensor_capture_events_total", [number_point(node, t, 10.0 * n, start)]),
        sum_("tetragon_events", [number_point(node + [("type", "exec")], t, 3.0 * n, start)]),
        sum_("artemis_queue_depth", [number_point(node, t, 5.0 - n, start)], monotonic=False),
        histogram("controller_runtime_reconcile_time_seconds",
                  [histogram_point(node + [("controller", "gw")], t, start,
                                   [0.005, 0.5, 1, 1.75, 10, 60], [1 * n, 2, 3, 0, 1, 0, 0], 4.5 * n)]),
        summary("go_gc_duration_seconds",
                [summary_point(node + [("component", "pyroscope-profiler")], t, start, 10 * n, 0.5 * n,
                               [(0.0, 0.0001), (0.25, 0.0002), (0.5, 0.0003), (1.0, 0.9 * n)])]),
    ]
    out.append((request_body([("service.name", "artemis-sensor"), ("service.instance.id", "aks-node-0")],
                             ("artemis-sensor", "0.19.6"), agent), "agent"))
    cluster = [
        gauge("kube_deployment_status_replicas", [number_point([("cluster", "demo-shop-dev"), ("namespace", "ns"),
                                                                ("deployment", "web")], t, 3.0, start)]),
    ]
    out.append((request_body([("service.name", "artemis-sensor-cluster"), ("service.instance.id", "demo-shop-dev")],
                             ("artemis-sensor", "0.19.6"), cluster), "agent-cluster"))
    sdk = [
        histogram("http.server.request.duration",
                  [histogram_point([("http.request.method", "GET"), ("http.route", "/a")], t, start,
                                   [0.005, 0.1, 1, 2.5], [5 * n, 2, 1, 0, 0], 0.4 * n)], unit="s"),
        sum_("http.server.active_requests", [number_point([("http.request.method", "GET")], t, 2.0, start)],
             monotonic=False, unit="{request}"),
        sum_("process.runtime.jvm.memory.allocated", [number_point([], t, 1024.0 * n, start)], unit="By"),
        gauge("system.cpu.utilization", [number_point([("state", "idle")], t, 0.5, start)], unit="1"),
        gauge("queue.size", [number_point([("1st", "x"), ("_private", "y"), ("__reserved", "z"),
                                           ("a.b-c", "w"), ("Upper", "u")], t, 7.0, start)]),
        # Naming edge cases: collapsed separators, leading underscores,
        # colons, suffixes already present, units of every shape.
        gauge("Foo..bar", [number_point([], t, 1.0, start)]),
        gauge("__lead_name", [number_point([], t, 2.0, start)]),
        gauge("a:b.c", [number_point([], t, 3.0, start)]),
        gauge("9lives", [number_point([], t, 3.5, start)]),
        sum_("requests_total", [number_point([], t, 4.0 * n, start)]),
        sum_("total.hits", [number_point([], t, 5.0 * n, start)]),
        sum_("delta.hits", [number_point([], t, 1.0, start)], temporality=1),
        sum_("hits.gauge_like", [number_point([("x", "1")], t, 1.5, start)], monotonic=False, temporality=1),
        gauge("duration_seconds", [number_point([], t, 6.0, start)], unit="s"),
        gauge("latency", [number_point([], t, 7.0, start)], unit="ms"),
        gauge("throughput", [number_point([], t, 8.0, start)], unit="1/s"),
        gauge("usage", [number_point([], t, 9.0, start)], unit="%"),
        sum_("io", [number_point([], t, 10.0 * n, start)], unit="KiBy"),
        gauge("temp", [number_point([], t, 11.0, start)], unit="Cel"),
        gauge("events.rate", [number_point([], t, 12.0, start)], unit="{event}/min"),
        sum_("ratio.count", [number_point([], t, 13.0 * n, start)], unit="1"),
        gauge("weird", [number_point([], t, 14.0, start)], unit="foo_bar"),
    ]
    out.append((request_body([("service.name", "checkout"), ("service.namespace", "shop"),
                              ("service.instance.id", "pod-1"), ("k8s.pod.name", "checkout-1"),
                              ("telemetry.sdk.language", "java")], ("io.opentelemetry.jvm", ""), sdk), "sdk"))
    bare = [gauge("spanmetrics_like", [number_point([("span.name", "GET")], t, 1.0 * n, start)])]
    out.append((request_body([], None, bare), "no-resource"))
    return out


# --- services ----------------------------------------------------------------
def start_artemis(binary, root):
    data = os.path.join(root, "metrics")
    os.makedirs(data, mode=0o700)
    bind, admin = free_port(), free_port()
    cfg = os.path.join(root, "metrics.toml")
    with open(cfg, "w") as f:
        f.write("\n".join([
            f'bind = "127.0.0.1:{bind}"', f'admin_bind = "127.0.0.1:{admin}"', f'data_dir = "{data}"',
            "retention_secs = 2592000", "maintenance_interval_secs = 60",
            "max_inflight_requests = 8", "max_tenant_requests = 8", 'dialect = "victoriametrics"',
            "[otlp]", 'projection = "alloy"', "scope_name_label = true", 'le_format = "prometheus3"', "exported_job_instance = true",
            "drop_target_info_without_job = true",
            "[otlp.static_labels]", 'job = "unified-agent"', 'instance = "127.0.0.1:19091"',
            'collector_hub = "artemis-hub"',
            "[[credentials]]", f'tenant = "{TENANT}"',
            f'token_sha256 = "{hashlib.sha256(TOKEN.encode()).hexdigest()}"', 'access = "read_write"', ""]))
    log = open(os.path.join(root, "metrics.log"), "w")
    proc = subprocess.Popen([os.path.join(binary, "artemis-metrics"), "--config", cfg],
                            stdout=subprocess.DEVNULL, stderr=log)
    wait(f"http://127.0.0.1:{admin}/readyz", "artemis-metrics", proc)
    return proc, f"http://127.0.0.1:{bind}", {"Authorization": f"Bearer {TOKEN}"}


def start_reference(root):
    net = f"hub-compare-otlp-{os.getpid()}"
    subprocess.run(["docker", "network", "create", net], check=True, stdout=subprocess.DEVNULL)
    vm, alloy = f"{net}-vm", f"{net}-alloy"
    vm_port, otlp_port = free_port(), free_port()
    subprocess.run(["docker", "run", "-d", "--rm", "--name", vm, "--network", net, "-p", f"127.0.0.1:{vm_port}:8428",
                    VM_IMAGE, "-retentionPeriod=30d", "-search.latencyOffset=0s", "-search.disableCache"],
                   check=True, stdout=subprocess.DEVNULL)
    cfg = os.path.join(root, "hub.alloy")
    with open(cfg, "w") as f:
        f.write(ALLOY_CONFIG.replace("VM_HOST", vm))
    # Copied in rather than bind-mounted: the Docker VM may not share temp dirs.
    subprocess.run(["docker", "create", "--rm", "--name", alloy, "--network", net,
                    "-p", f"127.0.0.1:{otlp_port}:4318", ALLOY_IMAGE,
                    "run", "/etc/alloy/config.alloy", "--storage.path=/tmp/alloy"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["docker", "cp", cfg, f"{alloy}:/etc/alloy/config.alloy"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["docker", "start", alloy], check=True, stdout=subprocess.DEVNULL)
    wait(f"http://127.0.0.1:{vm_port}/health", "victoriametrics")
    deadline = time.time() + 60
    while time.time() < deadline:  # Alloy has no readiness route on the OTLP port
        status, _ = request(f"http://127.0.0.1:{otlp_port}/v1/metrics", data=request_body([], None, []),
                            headers={"Content-Type": "application/x-protobuf"}, timeout=2)
        if status == 200:
            break
        time.sleep(0.5)
    else:
        logs = subprocess.run(["docker", "logs", alloy], capture_output=True, text=True)
        raise SystemExit(f"alloy not ready: {status}\n{"\n".join(l for l in (logs.stdout + logs.stderr).splitlines() if "level=error" in l or "level=warn" in l or "otlp" in l)[-3000:]}")
    return [net, vm, alloy], f"http://127.0.0.1:{vm_port}", f"http://127.0.0.1:{otlp_port}"


def series_values(base, headers, at_s):
    params = {"query": 'last_over_time({__name__=~".+"}[10m])', "time": at_s}
    status, body = request(f"{base}/api/v1/query?{urllib.parse.urlencode(params)}", headers=headers)
    if status != 200:
        raise SystemExit(f"query on {base} failed: {status} {body[:300]!r}")
    out = {}
    for s in json.loads(body)["data"]["result"]:
        out[tuple(sorted(s["metric"].items()))] = float(s["value"][1])
    names = {}
    params = {"match[]": '{__name__=~".+"}', "start": at_s - 3600, "end": at_s}
    status, body = request(f"{base}/api/v1/series?{urllib.parse.urlencode(params, doseq=True)}", headers=headers)
    for s in json.loads(body)["data"]:
        names[tuple(sorted(s.items()))] = True
    return out, names


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    ap.add_argument("--reference-only", action="store_true", help="print Alloy's series and stop")
    args = ap.parse_args()
    root = tempfile.mkdtemp(prefix="artemis-hub-compare-")
    containers, proc = [], None
    try:
        containers, vm_url, alloy_url = start_reference(root)
        if not args.reference_only:
            proc, art_url, art_headers = start_artemis(args.bin, root)
        refused = []

        def send(body, what):
            status, resp = request(alloy_url + "/v1/metrics", data=body,
                                   headers={"Content-Type": "application/x-protobuf"})
            if status != 200:
                raise SystemExit(f"alloy refused {what}: {status} {resp[:300]!r}")
            if proc is not None:
                status, resp = request(art_url + "/v1/metrics", data=body,
                                       headers={"Content-Type": "application/x-protobuf", **art_headers})
                if status != 200:
                    refused.append({"request": what, "status": status, "body": resp[:300].decode(errors="replace")})

        start_ns = time.time_ns() - 3600 * 10**9
        for n in range(1, ROUNDS + 1):
            if n > 1:
                time.sleep(EVERY_S)
            for body, what in requests(time.time_ns() // 10**6 * 10**6, n, start_ns):
                send(body, what)
        end_ns = time.time_ns()
        time.sleep(6)  # Alloy's remote write batch deadline, then VM's ingest
        request(vm_url + "/internal/force_flush")
        at_s = end_ns // 10**9 + 1
        ref, ref_series = series_values(vm_url, {}, at_s)
        if not ref:
            logs = subprocess.run(["docker", "logs", containers[2]], capture_output=True, text=True)
            print("\n".join(l for l in (logs.stdout + logs.stderr).splitlines()
                            if "level=error" in l or "level=warn" in l)[-3000:])
        if args.reference_only:
            for k, v in sorted(ref.items()):
                print(dict(k), v)
            return 0
        art, art_series = series_values(art_url, art_headers, at_s)
        alive = proc.poll() is None
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
        for c in containers[1:]:
            subprocess.run(["docker", "rm", "-f", c], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if containers:
            subprocess.run(["docker", "network", "rm", containers[0]], stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)

    only_ref = sorted(set(ref) - set(art))
    only_art = sorted(set(art) - set(ref))
    differ = [k for k in set(ref) & set(art) if not close(ref[k], art[k], 1e-9)]
    summary = {"alloy": ALLOY_IMAGE, "artemis_alive": alive, "requests_refused_by_artemis": refused,
               "reference_series": len(ref), "artemis_series": len(art),
               "same_series_and_value": len(set(ref) & set(art)) - len(differ),
               "only_reference": [dict(k) for k in only_ref], "only_artemis": [dict(k) for k in only_art],
               "value_differs": [{"series": dict(k), "reference": ref[k], "artemis": art[k]} for k in differ],
               "series_api_agrees": set(ref_series) == set(art_series)}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "otlp-metrics.json"), "w") as f:
        json.dump(summary, f, indent=1)
        f.write("\n")
    print(json.dumps({k: v for k, v in summary.items() if k not in ("only_reference", "only_artemis")}
                     | {"only_reference": len(only_ref), "only_artemis": len(only_art)}, indent=1))
    return 0 if not (only_ref or only_art or differ or refused) else 1


if __name__ == "__main__":
    sys.exit(main())
