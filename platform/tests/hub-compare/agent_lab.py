#!/usr/bin/env python3
"""R1's done check: the real Artemis Sensor sends to Artemis and to the hub's stack.

The agent (`artemis-sensor`, the linux/amd64 musl build) runs in a container as a
VM install (`ARTEMIS_PLATFORM=vm`) with remote-write metrics, the way the hub's
agents send. Its three endpoints point at a small edge here, which passes every
request on unchanged to both sides, as the hub's edge would to its backends:

  /agent/prom/write          → artemis-rw-bridge (built from its git HEAD)
                               → VictoriaMetrics 1.154.1; artemis-metrics
  /agent/logs/otlp/v1/logs   → Loki 3.6.2 (the hub's otlp_config); artemis-logs
                               with the Loki OTLP mapping
  /agent/otlp/v1/traces      → Tempo 2.8.3; artemis-traces

The agent answers to the reference's status, so its retries follow the hub.
Inside the container a log file gets lines and an SDK-shaped app sends spans to
the agent's intake (127.0.0.1:4318), which enriches and forwards them.

Profiles are not covered: the agent's profiler samples with perf_event_open
and unwinds x86-64 stacks, which does not run under emulation on an arm64
host. profiles_compare.py covers agent-shaped pushes.

Then series (names, labels and last values), log streams (labels, metadata,
lines) and traces (every span of every trace) are compared.

  python3 -I tests/hub-compare/agent_lab.py [--agent PATH] [--bridge-src DIR] [--seconds 60]
"""
import argparse
import base64
import http.server
import json
import os
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import hubgen  # noqa: E402
import logs_otlp_compare  # noqa: E402
import metrics_compare  # noqa: E402
import traces_compare  # noqa: E402
from logs_compare import canonical as log_canonical, compare as log_compare, start_loki  # noqa: E402
from metrics_compare import free_port, request, wait  # noqa: E402

HOME = os.path.expanduser("~")
AGENT = os.path.join(HOME, "Research/artemis-sensor/target/x86_64-unknown-linux-musl/release/artemis-sensor")
BRIDGE_SRC = os.path.join(HOME, "Research/artemis-rw-bridge")
CONTAINER_IMAGE = "python:3.12-alpine"
CLUSTER = "agent-lab"
HOP = {"host", "content-length", "connection", "transfer-encoding"}


class Edge(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


def edge(routes, log):
    """An HTTP server passing each POST to every target of its route; the first
    target's answer goes back."""

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            targets = routes.get(self.path)
            if not targets:
                log.append({"path": self.path, "status": "unrouted"})
                self.send_response(404)
                self.end_headers()
                return
            headers = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
            answers = []
            for url, extra in targets:
                status, resp = request(url, data=body, headers={**headers, **extra})
                answers.append((status, resp))
            log.append({"path": self.path, "bytes": len(body), "status": [a[0] for a in answers],
                        **({"refusal": [a[1][:300].decode(errors="replace") for a in answers if a[0] >= 300]}
                           if any(a[0] >= 300 for a in answers) else {})})
            status, resp = answers[0]
            self.send_response(status)
            self.send_header("Content-Length", str(len(resp)))
            self.end_headers()
            self.wfile.write(resp)

        def log_message(self, *_):
            pass

    server = Edge(("127.0.0.1", free_port()), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def certificates(root):
    """A throwaway CA and client pair: the agent reads them even over plain HTTP."""
    certs = os.path.join(root, "certs")
    os.makedirs(certs)
    run = lambda *a: subprocess.run(["openssl", *a], check=True, capture_output=True, cwd=certs)  # noqa: E731
    p256 = ("-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256")  # the agent's renewal wants P-256
    run("req", "-x509", *p256, "-nodes", "-days", "1", "-subj", "/CN=lab-ca",
        "-keyout", "ca.key", "-out", "trust-bundle.crt")
    run("req", *p256, "-nodes", "-subj", "/CN=lab-agent", "-keyout", "collector.key",
        "-out", "collector.csr")
    run("x509", "-req", "-in", "collector.csr", "-CA", "trust-bundle.crt", "-CAkey", "ca.key",
        "-CAcreateserial", "-days", "1", "-out", "collector.crt")
    for name in os.listdir(certs):
        os.chmod(os.path.join(certs, name), 0o644)
    return certs


def build_bridge(src):
    # The source outside this workspace (cargo would take it for a member);
    # the build cached under target/.
    tree = tempfile.mkdtemp(prefix="artemis-rw-bridge-")
    target = os.path.join(HERE, "..", "..", "target", "agent-lab-bridge")
    archive = subprocess.run(["git", "-C", src, "archive", "HEAD"], check=True, capture_output=True).stdout
    subprocess.run(["tar", "-x", "-C", tree], input=archive, check=True)
    subprocess.run(["cargo", "build", "--release", "--locked", "-q"], cwd=tree, check=True,
                   env={**os.environ, "CARGO_TARGET_DIR": target})
    head = subprocess.run(["git", "-C", src, "log", "-1", "--format=%h %s"], check=True,
                          capture_output=True, text=True).stdout.strip()
    shutil.rmtree(tree, ignore_errors=True)
    return os.path.join(target, "release", "artemis-rw-bridge"), head


def start_bridge(binary, vm_url, root):
    port = free_port()
    proc = subprocess.Popen([binary], stdout=subprocess.DEVNULL, stderr=open(os.path.join(root, "bridge.log"), "w"),
                            env={**os.environ, "ARTEMIS_BRIDGE_LISTEN": f"127.0.0.1:{port}",
                                 "ARTEMIS_BRIDGE_UPSTREAM": f"{vm_url}/api/v1/write"})
    wait(f"http://127.0.0.1:{port}/health", "artemis-rw-bridge", proc)
    return proc, f"http://127.0.0.1:{port}"


def start_agent(agent, certs, lab, edge_port):
    name = f"hub-compare-agent-{os.getpid()}"
    base = f"http://host.docker.internal:{edge_port}"
    env = {"ARTEMIS_CLUSTER": CLUSTER, "ARTEMIS_PLATFORM": "vm", "NODE_NAME": "lab-vm",
           "ARTEMIS_PROJECT": "lab-project", "ARTEMIS_ENV": "lab", "ARTEMIS_METRICS_WRITE": "remote",
           "ARTEMIS_ENDPOINT": f"{base}/agent/otlp", "ARTEMIS_LOGS_ENDPOINT": f"{base}/agent/logs/otlp",
           "ARTEMIS_LOG_FILES": "/var/log/lab/*.log", "ARTEMIS_STATE_DIR": "/tmp/artemis-state",
           "ARTEMIS_INTERVAL_SECONDS": "5", "ARTEMIS_CERTS": "/certs"}
    cmd = ["docker", "run", "-d", "--rm", "--name", name, "-v", f"{agent}:/artemis-sensor:ro",
           "-v", f"{certs}:/certs:ro", "-v", f"{lab}:/var/log/lab"]
    for k, v in env.items():
        cmd += ["-e", f"{k}={v}"]
    subprocess.run(cmd + [CONTAINER_IMAGE, "/artemis-sensor", "run"], check=True, stdout=subprocess.DEVNULL)
    return name


SENDER = ("import sys,urllib.request;"
          "r=urllib.request.Request('http://127.0.0.1:4318/v1/traces',data=sys.stdin.buffer.read(),"
          "headers={'Content-Type':'application/x-protobuf'});print(urllib.request.urlopen(r,timeout=10).status)")


def spans(n, now_ns):
    """One two-span trace from an SDK-shaped app: a server span and its client call."""
    trace = os.urandom(16)
    root, child = os.urandom(8), os.urandom(8)
    start = now_ns - 50_000_000
    resource = {"service.name": "lab-app", "service.namespace": "lab", "deployment.environment.name": "lab",
                "telemetry.sdk.language": "go", "service.version": "1.2.3"}
    body = hubgen._resource_spans(resource, [
        hubgen._span(trace, root, None, "GET /orders", "server", start, start + 40_000_000,
                     {"http.request.method": "GET", "http.route": "/orders", "http.response.status_code": 200,
                      "round": n}),
        hubgen._span(trace, child, root, "SELECT orders", "client", start + 5_000_000, start + 30_000_000,
                     {"db.system": "postgresql", "db.namespace": "shop", "server.address": "db.lab"},
                     error="timeout" if n % 3 == 0 else None),
    ])
    return body, trace.hex()


def series(base, headers, start_s, end_s):
    q = urllib.parse.urlencode({"match[]": '{__name__=~".+"}', "start": start_s, "end": end_s})
    status, body = request(f"{base}/api/v1/series?{q}", headers=headers)
    if status != 200:
        return status, set()
    return status, {tuple(sorted(s.items())) for s in json.loads(body)["data"]}


def last_values(base, headers, at_s):
    q = urllib.parse.urlencode({"query": 'last_over_time({__name__=~".+"}[10m])', "time": at_s})
    status, body = request(f"{base}/api/v1/query?{q}", headers=headers)
    if status != 200:
        return {}
    out = {}
    for s in json.loads(body)["data"]["result"]:
        out[tuple(sorted(s["metric"].items()))] = s["value"][1]
    return out


def any_value(v):
    if not isinstance(v, dict):
        return v
    for key in ("stringValue", "boolValue", "doubleValue"):
        if key in v:
            return v[key]
    if "intValue" in v:
        return int(v["intValue"])
    return json.dumps(v, sort_keys=True)


def trace_spans(base, headers, trace_id):
    status, body = request(f"{base}/api/v2/traces/{trace_id}", headers=headers)
    if status != 200:
        return status, set()
    doc = json.loads(body)
    doc = doc.get("trace", doc)
    out = set()
    for rs in doc.get("resourceSpans") or doc.get("batches") or []:
        resource = tuple(sorted((a["key"], any_value(a.get("value"))) for a in (rs.get("resource") or {})
                                .get("attributes", [])))
        for ss in rs.get("scopeSpans") or []:
            for s in ss.get("spans") or []:
                out.add((base64.b64decode(s["spanId"]).hex() if len(s["spanId"]) != 16 else s["spanId"],
                         s.get("parentSpanId") or "",
                         s.get("name"), s.get("kind"), str(s.get("startTimeUnixNano")),
                         str(s.get("endTimeUnixNano")),
                         tuple(sorted((a["key"], any_value(a.get("value"))) for a in s.get("attributes", []))),
                         json.dumps(s.get("status") or {}, sort_keys=True), resource))
    return status, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--agent", default=AGENT)
    ap.add_argument("--bridge-src", default=BRIDGE_SRC)
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--seconds", type=int, default=60)
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    # Under target/: Docker Desktop shares the home directory with its VM, not
    # the system temp directory.
    os.makedirs(os.path.join(HERE, "..", "..", "target"), exist_ok=True)
    root = tempfile.mkdtemp(prefix="agent-lab-", dir=os.path.join(HERE, "..", "..", "target"))
    os.chmod(root, 0o755)
    procs, containers, edge_log, traces = [], [], [], []
    server = None
    try:
        certs = certificates(root)
        bridge_bin, bridge_head = build_bridge(args.bridge_src)
        version = subprocess.run(["docker", "run", "--rm", "-v", f"{args.agent}:/a:ro", CONTAINER_IMAGE, "/a",
                                  "--version"], check=True, capture_output=True, text=True).stdout.strip()
        vm, vm_url = metrics_compare.start_vm()
        containers.append(vm)
        loki, loki_url = start_loki()
        containers.append(loki)
        tempo, tempo_url, tempo_otlp = traces_compare.start_tempo()
        containers.append(tempo)
        bridge, bridge_url = start_bridge(bridge_bin, vm_url, root)
        procs.append(bridge)
        am, am_url, am_h = metrics_compare.start_artemis(args.bin, root)
        al, al_url, al_h = logs_otlp_compare.start_artemis(args.bin, root)
        at, at_url, at_h = traces_compare.start_artemis(args.bin, root)
        procs += [am, al, at]
        server = edge({
            "/agent/prom/write": [(f"{bridge_url}/api/v1/write", {}), (f"{am_url}/api/v1/write", am_h)],
            "/agent/logs/otlp/v1/logs": [(f"{loki_url}/otlp/v1/logs", {}), (f"{al_url}/otlp/v1/logs", al_h)],
            "/agent/otlp/v1/traces": [(f"{tempo_otlp}/v1/traces", {}), (f"{at_url}/v1/traces", at_h)],
        }, edge_log)
        lab = os.path.join(root, "lab")
        os.makedirs(lab)
        os.chmod(lab, 0o777)
        app_log = os.path.join(lab, "app.log")
        open(app_log, "w").close()
        os.chmod(app_log, 0o666)
        start_s = int(time.time()) - 60
        agent = start_agent(args.agent, certs, lab, server.server_address[1])
        containers.append(agent)
        time.sleep(5)
        n, deadline = 0, time.time() + args.seconds
        while time.time() < deadline:
            with open(app_log, "a") as f:
                f.write(f"level=info msg=\"order placed\" round={n} order_id={1000 + n}\n")
                if n % 3 == 0:
                    f.write(f'{{"level":"error","msg":"db timeout","round":{n}}}\n')
            body, trace_id = spans(n, time.time_ns())
            sent = subprocess.run(["docker", "exec", "-i", agent, "python3", "-c", SENDER], input=body,
                                  capture_output=True)
            traces.append({"trace_id": trace_id, "intake": sent.stdout.decode().strip() or sent.stderr.decode()[-200:]})
            n += 1
            time.sleep(5)
        time.sleep(15)  # the agent's last interval, logs and the trace spool flush
        agent_log = subprocess.run(["docker", "logs", agent], capture_output=True, text=True)
        agent_tail = (agent_log.stdout + agent_log.stderr).splitlines()[-15:]
        subprocess.run(["docker", "stop", "-t", "10", agent], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        containers.remove(agent)
        time.sleep(5)
        end_s = int(time.time())

        # Metrics: the same series, with the same last values.
        rs, ref_series = series(vm_url, {}, start_s, end_s)
        as_, art_series = series(am_url, am_h, start_s, end_s)
        rv, av = last_values(vm_url, {}, end_s), last_values(am_url, am_h, end_s)
        # VictoriaMetrics keeps about 15 significant digits (its decimal
        # encoding), so values are equal to a relative 1e-12.
        value_diff = [[dict(k), rv[k], av[k]] for k in rv if k in av
                      and abs(float(rv[k]) - float(av[k])) > 1e-12 * max(abs(float(rv[k])), 1.0)]
        metrics = {"series_reference": len(ref_series), "series_artemis": len(art_series),
                   "only_reference": [dict(k) for k in sorted(ref_series - art_series)][:10],
                   "only_artemis": [dict(k) for k in sorted(art_series - ref_series)][:10],
                   "names": len({dict(k)["__name__"] for k in ref_series}),
                   "values_compared": len(set(rv) & set(av)), "values_differ": value_diff[:10]}
        metrics["agree"] = bool(ref_series) and ref_series == art_series and not value_diff

        # Logs: every stream of the cluster, with structured metadata.
        logs = {}
        for q in [f'{{cluster="{CLUSTER}"}}', f'{{cluster="{CLUSTER}"}} | detected_level="error"',
                  f'sum by (service_name, detected_level) (count_over_time({{cluster="{CLUSTER}"}}[5m]))']:
            docs = []
            for base, h in ((loki_url, {}), (al_url, al_h)):
                params = {"query": q, "start": start_s * 10**9, "end": end_s * 10**9, "limit": 1000,
                          "direction": "forward"}
                if q.startswith("sum"):
                    params["step"] = 60
                status, body = request(f"{base}/loki/api/v1/query_range?{urllib.parse.urlencode(params)}",
                                       headers=h)
                docs.append(json.loads(body) if status == 200 else {"status": status})
            ref, art = log_canonical(docs[0]), log_canonical(docs[1])
            verdict = log_compare(ref, art)
            logs[q] = {"verdict": verdict, "entries_reference": sum(ref[1].values()) if ref[0] == "streams"
                       else len(ref[1]),
                       **({"difference": logs_otlp_compare.difference(ref, art)} if verdict == "mismatch" else {})}

        # Traces: every span of every trace the app sent.
        trace_results = []
        for t in traces:
            rstatus, rspans = trace_spans(tempo_url, {}, t["trace_id"])
            astatus, aspans = trace_spans(at_url, at_h, t["trace_id"])
            trace_results.append({**t, "spans_reference": len(rspans), "spans_artemis": len(aspans),
                                  "agree": rstatus == 200 and rspans == aspans,
                                  **({"only_reference": [list(map(str, s)) for s in rspans - aspans][:2],
                                      "only_artemis": [list(map(str, s)) for s in aspans - rspans][:2]}
                                     if rspans != aspans else {})})
        alive = all(p.poll() is None for p in procs)
    finally:
        if server is not None:
            server.shutdown()
        for p in procs:
            p.terminate()
            try:
                p.wait(timeout=15)
            except subprocess.TimeoutExpired:
                p.kill()
        for c in containers:
            subprocess.run(["docker", "rm", "-f", c], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)
    paths = {}
    for e in edge_log:
        p = paths.setdefault(e["path"], {"requests": 0, "statuses": {}})
        p["requests"] += 1
        key = str(e["status"])
        p["statuses"][key] = p["statuses"].get(key, 0) + 1
    refusals = [e for e in edge_log if "refusal" in e][:5]
    summary = {
        "agent": version, "bridge": bridge_head, "seconds": args.seconds, "artemis_alive": alive,
        "edge": paths, "refusals": refusals,
        "metrics_agree": metrics["agree"],
        "logs": {q: v["verdict"] for q, v in logs.items()},
        "traces_agree": f'{sum(t["agree"] for t in trace_results)}/{len(trace_results)}',
    }
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "agent-lab.json"), "w") as f:
        json.dump({"summary": summary, "metrics": metrics, "logs": logs, "traces": trace_results,
                   "agent_log_tail": agent_tail}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))
    ok = (metrics["agree"] and all(v["verdict"] in ("match", "close") for v in logs.values())
          and trace_results and all(t["agree"] for t in trace_results) and not refusals)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
