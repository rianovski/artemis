#!/usr/bin/env python3
"""R5 X5: Artemis stores restart under the real Artemis Sensor's load, and no
data the agent sent is lost.

The agent (`artemis-sensor`, the linux/amd64 musl build) runs in a container as
a VM install, as in agent_lab.py, but sends to Artemis only, through a small
edge that answers 503 while a store is down (what the hub's edge answers for a
backend it cannot reach). Inside the container a log file gets a numbered line
every second and an SDK-shaped app sends a trace every two seconds to the
agent's intake.

While it runs, each store is restarted the way a pod is (SIGTERM, then a new
process on the same data directory):

  - metrics, once down for 4 s (under one agent interval, so a batch fails
    and is retried) and once at once (a Recreate rollout);
  - logs and traces, each down for 30 s, then once more at once.

The agent's own retry differs per signal (read from its source, 0.19.x):
logs and traces that fail are kept in a spool on disk (256 MiB each) and sent
oldest first once the backend answers; a failed remote-write batch is kept for
one retry at the next cycle and dropped if that fails too. So metrics survive
a restart that ends within one agent interval, and logs and traces survive any
outage their spool holds.

Then:
  - logs: every numbered line is stored (and how many twice);
  - traces: every trace the app sent has both spans;
  - metrics: no gap longer than 1.5 intervals in any agent series, and how
    long each restart kept the store from answering.

  python3 -I tests/hub-compare/agent_restart.py [--agent PATH] [--seconds 200]
"""
import argparse
import http.server
import json
import os
import re
import shutil
import signal
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import agent_lab  # noqa: E402
import logs_otlp_compare  # noqa: E402
import metrics_compare  # noqa: E402
import traces_compare  # noqa: E402
from metrics_compare import free_port, request  # noqa: E402

INTERVAL = 5


class Store:
    """One Artemis store process that can be restarted on its data directory."""

    def __init__(self, name, start):
        self.name = name
        self.proc, self.url, self.headers = start()
        self.config = self.proc.args[-1]
        text = open(self.config).read()
        self.admin = "http://" + re.search(r'admin_bind = "([^"]+)"', text).group(1)
        self.binary = self.proc.args[0]
        self.stderr = os.path.join(os.path.dirname(self.config), f"{name}.log")
        self.down = False
        self.restarts = []

    def stop(self):
        self.down = True
        began = time.time()
        self.proc.send_signal(signal.SIGTERM)
        code = self.proc.wait(timeout=60)
        return began, code

    def start(self):
        log = open(self.stderr, "a")
        self.proc = subprocess.Popen([self.binary, "--config", self.config], stdout=subprocess.DEVNULL,
                                     stderr=log)
        metrics_compare.wait(f"{self.admin}/readyz", f"artemis-{self.name}", self.proc)
        self.down = False

    def restart(self, pause=0.0):
        began, code = self.stop()
        stopped = time.time()
        time.sleep(pause)
        self.start()
        ready = time.time()
        self.restarts.append({"exit_code": code, "stop_seconds": round(stopped - began, 3),
                              "pause_seconds": pause, "unavailable_seconds": round(ready - began, 3)})


class Edge(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


def edge(routes, log):
    """Passes each POST to its store; 503 when the store does not answer."""

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
            store = routes.get(self.path)
            if store is None:
                self.send_response(404)
                self.end_headers()
                return
            headers = {k: v for k, v in self.headers.items() if k.lower() not in agent_lab.HOP}
            path = {"metrics": "/api/v1/write", "logs": "/otlp/v1/logs", "traces": "/v1/traces"}[store.name]
            status, resp = request(store.url + path, data=body, headers={**headers, **store.headers}, timeout=30)
            if status == 0:
                status, resp = 503, b"backend unavailable"
            log.append((time.time(), store.name, status))
            self.send_response(status)
            self.send_header("Content-Length", str(len(resp)))
            self.end_headers()
            self.wfile.write(resp)

        def log_message(self, *_):
            pass

    server = Edge(("127.0.0.1", free_port()), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def stored_rounds(store, start_s, end_s):
    params = {"query": f'{{cluster="{agent_lab.CLUSTER}"}} |= "order placed"', "start": start_s * 10**9,
              "end": end_s * 10**9, "limit": 5000, "direction": "forward"}
    status, body = request(f"{store.url}/loki/api/v1/query_range?{urllib.parse.urlencode(params)}",
                           headers=store.headers)
    assert status == 200, (status, body[:300])
    rounds = []
    for stream in json.loads(body)["data"]["result"]:
        for value in stream["values"]:
            found = re.search(r"round=(\d+) ", value[1])
            if found:
                rounds.append(int(found.group(1)))
    return rounds


def metric_gaps(store, start_s, end_s):
    """The longest gap between two samples of each agent series, in seconds."""
    status, body = request(f"{store.url}/api/v1/label/__name__/values", headers=store.headers)
    assert status == 200, (status, body[:300])
    names = [n for n in json.loads(body)["data"] if n.startswith("artemis_sensor_")][:40]
    gaps = {}
    for name in names:
        query = urllib.parse.urlencode({"query": f'{name}[{end_s - start_s}s]', "time": end_s})
        status, body = request(f"{store.url}/api/v1/query?{query}", headers=store.headers)
        assert status == 200, (status, body[:300])
        for series in json.loads(body)["data"]["result"]:
            stamps = [float(t) for t, _ in series["values"]]
            if len(stamps) < 2:
                continue
            key = json.dumps(series["metric"], sort_keys=True)
            gaps[key] = max(b - a for a, b in zip(stamps, stamps[1:]))
    return names, gaps


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--agent", default=agent_lab.AGENT)
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "debug"))
    ap.add_argument("--seconds", type=int, default=200)
    ap.add_argument("--out", default=os.path.join(HERE, "results"))
    args = ap.parse_args()
    binary = os.path.abspath(args.bin)
    os.makedirs(os.path.join(HERE, "..", "..", "target"), exist_ok=True)
    root = tempfile.mkdtemp(prefix="agent-restart-", dir=os.path.join(HERE, "..", "..", "target"))
    os.chmod(root, 0o755)
    stores, containers, edge_log, traces = {}, [], [], []
    server = None
    events = []
    try:
        certs = agent_lab.certificates(root)
        version = subprocess.run(["docker", "run", "--rm", "-v", f"{args.agent}:/a:ro", agent_lab.CONTAINER_IMAGE,
                                  "/a", "--version"], check=True, capture_output=True, text=True).stdout.strip()
        stores["metrics"] = Store("metrics", lambda: metrics_compare.start_artemis(binary, root, "tsdb"))
        stores["logs"] = Store("logs", lambda: logs_otlp_compare.start_artemis(binary, root))
        stores["traces"] = Store("traces", lambda: traces_compare.start_artemis(binary, root))
        server = edge({"/agent/prom/write": stores["metrics"], "/agent/logs/otlp/v1/logs": stores["logs"],
                       "/agent/otlp/v1/traces": stores["traces"]}, edge_log)
        lab = os.path.join(root, "lab")
        os.makedirs(lab)
        os.chmod(lab, 0o777)
        app_log = os.path.join(lab, "app.log")
        open(app_log, "w").close()
        os.chmod(app_log, 0o666)
        start_s = int(time.time()) - 5
        agent = agent_lab.start_agent(args.agent, certs, lab, server.server_address[1])
        containers.append(agent)
        time.sleep(10)

        began = time.time()
        plan = [(0.15, "metrics", 4), (0.30, "logs", 30), (0.55, "traces", 30), (0.80, "metrics", 0),
                (0.85, "logs", 0), (0.90, "traces", 0)]
        done = set()

        def restarts():
            for index, (at, name, pause) in enumerate(plan):
                time.sleep(max(0.0, began + at * args.seconds - time.time()))
                events.append({"t": round(time.time() - began, 1), "store": name, "pause": pause})
                stores[name].restart(pause)
                done.add(index)

        restarter = threading.Thread(target=restarts, daemon=True)
        restarter.start()
        n = 0
        while time.time() < began + args.seconds:
            with open(app_log, "a") as f:
                f.write(f'level=info msg="order placed" round={n} order_id={1000 + n}\n')
            if n % 2 == 0:
                body, trace_id = agent_lab.spans(n, time.time_ns())
                sent = subprocess.run(["docker", "exec", "-i", agent, "python3", "-c", agent_lab.SENDER],
                                      input=body, capture_output=True)
                traces.append({"trace_id": trace_id, "round": n,
                               "intake": sent.stdout.decode().strip() or sent.stderr.decode()[-200:]})
            n += 1
            time.sleep(1)
        restarter.join(timeout=120)
        lines = n
        time.sleep(30)  # spools drain, the last interval flushes
        agent_log = subprocess.run(["docker", "logs", agent], capture_output=True, text=True)
        warnings = [line for line in (agent_log.stdout + agent_log.stderr).splitlines()
                    if "failed" in line or "spool" in line][-20:]
        subprocess.run(["docker", "stop", "-t", "10", agent], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        containers.remove(agent)
        time.sleep(3)
        end_s = int(time.time())

        rounds = stored_rounds(stores["logs"], start_s, end_s)
        missing_lines = sorted(set(range(lines)) - set(rounds))
        logs = {"written": lines, "stored": len(rounds), "distinct": len(set(rounds)),
                "missing": missing_lines[:20], "duplicated": len(rounds) - len(set(rounds))}

        trace_results = []
        for t in traces:
            status, spans = agent_lab.trace_spans(stores["traces"].url, stores["traces"].headers, t["trace_id"])
            trace_results.append({**t, "status": status, "spans": len(spans)})
        incomplete = [t for t in trace_results if t["spans"] != 2]
        trace_summary = {"sent": len(traces), "complete": len(traces) - len(incomplete),
                         "incomplete": incomplete[:10],
                         "intake_refused": [t for t in traces if t["intake"] != "200"][:5]}

        names, gaps = metric_gaps(stores["metrics"], start_s + 15, end_s - 15)
        worst = sorted(gaps.items(), key=lambda kv: -kv[1])[:5]
        metrics = {"names": len(names), "series": len(gaps),
                   "max_gap_seconds": round(max(gaps.values()), 2) if gaps else None,
                   "series_with_gap": sum(1 for g in gaps.values() if g > 1.5 * INTERVAL),
                   "worst": [[json.loads(k).get("__name__"), round(v, 2)] for k, v in worst]}
        alive = all(s.proc.poll() is None for s in stores.values())
    finally:
        if server is not None:
            server.shutdown()
        for s in stores.values():
            if s.proc.poll() is None:
                s.proc.terminate()
                try:
                    s.proc.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    s.proc.kill()
        for c in containers:
            subprocess.run(["docker", "rm", "-f", c], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(root, ignore_errors=True)
    statuses = {}
    for _, name, status in edge_log:
        statuses.setdefault(name, {}).setdefault(str(status), 0)
        statuses[name][str(status)] += 1
    summary = {
        "agent": version, "seconds": args.seconds, "agent_interval_seconds": INTERVAL, "artemis_alive": alive,
        "restarts": {name: s.restarts for name, s in stores.items()}, "events": events,
        "edge_statuses": statuses,
        "logs_lost": len(logs["missing"]), "logs_duplicated": logs["duplicated"],
        "traces_complete": f'{trace_summary["complete"]}/{trace_summary["sent"]}',
        "metrics_max_gap_seconds": metrics["max_gap_seconds"], "metrics_series_with_gap": metrics["series_with_gap"],
    }
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "agent-restart.json"), "w") as f:
        json.dump({"summary": summary, "logs": logs, "traces": trace_summary, "metrics": metrics,
                   "agent_warnings": warnings}, f, indent=1)
        f.write("\n")
    print(json.dumps(summary, indent=1))
    clean_exits = all(r["exit_code"] == 0 for s in stores.values() for r in s.restarts)
    ok = (alive and clean_exits and not logs["missing"] and not incomplete and not trace_summary["intake_refused"]
          and metrics["series"] > 0 and metrics["series_with_gap"] == 0)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
