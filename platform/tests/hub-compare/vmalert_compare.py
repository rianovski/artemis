#!/usr/bin/env python3
"""R5 M5: vmalert 1.154.1 with the hub's rules over Artemis and over VictoriaMetrics.

Both stores get the same hub-shaped load in real time. One vmalert per store
runs the hub's flags (-evaluationInterval=30s, datasource, remote read and
remote write on the store, -notifier.blackhole) over the rule files the hub
runs (tests/hub-corpus/vmalert, copied from the artemis-vmalert-rules
ConfigMap) plus a lab rule that always fires, so the alert state machine and
its restore are exercised whatever the load. After a while the two are
compared: every rule's health, the recorded series, ALERTS and
ALERTS_FOR_STATE as stored. Then both vmalerts restart and each alert's
activeAt must come back from the store (remote read) as it was.
"""

import argparse
import glob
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
import metrics_compare as mc  # noqa: E402
import query_scale as qs  # noqa: E402

VMALERT_IMAGE = ("victoriametrics/vmalert@sha256:"
                 "aafb962b5a5713c71f0d697d629416f9cccf23aecb74f0ec5e829ddbf3f221f2")
RULES = os.path.join(HERE, "..", "hub-corpus", "vmalert")
# The hub profile carries ALERTS series of its own, so everything vmalert
# writes here is marked and only marked series are compared.
MARK = "artemis_vmalert"
LAB_RULES = """groups:
- name: artemis-lab
  interval: 30s
  rules:
  - alert: ArtemisLabAlwaysFiring
    expr: vector(1) > 0
    for: 1m
    labels: {severity: info}
    annotations: {summary: 'fires from the first evaluation'}
  - alert: ArtemisLabPerJob
    expr: count by (job) (up) > 0
    for: 30s
    labels: {severity: info}
  - record: artemis_lab:up:count
    expr: count by (job) (up)
"""


def docker(*args, check=True):
    return subprocess.run(["docker", *args], check=check, capture_output=True, text=True)


def start_vmalert(name, network, rules_dir, datasource, token):
    port = mc.free_port()
    auth = []
    if token:
        auth = [f"-datasource.bearerToken={token}", f"-remoteRead.bearerToken={token}",
                f"-remoteWrite.bearerToken={token}"]
    docker("run", "-d", "--rm", "--name", name, "--network", network,
           "--add-host", "host.docker.internal:host-gateway",
           "-p", f"127.0.0.1:{port}:8880", "-v", f"{rules_dir}:/etc/vmalert:ro", VMALERT_IMAGE,
           "-rule=/etc/vmalert/*.yml", "-evaluationInterval=30s",
           f"-datasource.url={datasource}", f"-remoteRead.url={datasource}",
           f"-remoteWrite.url={datasource}", "-notifier.blackhole", "-httpListenAddr=:8880",
           f"-external.label={MARK}=1", *auth)
    for _ in range(30):
        status, body = mc.request(f"http://127.0.0.1:{port}/api/v1/rules", headers={})
        if status == 200 and json.loads(body)["data"]["groups"]:
            break
        time.sleep(1)
    else:
        raise SystemExit(f"{name} loaded no rule groups: {docker('logs', name).stderr[-800:]}")
    mc.wait(f"http://127.0.0.1:{port}/health", name)
    return f"http://127.0.0.1:{port}"


def get_json(url, headers=None):
    status, body = mc.request(url, headers=headers or {})
    if status != 200:
        raise SystemExit(f"GET {url} failed: {status} {body[:300]!r}")
    return json.loads(body)


def rules(vmalert):
    out = {}
    for group in get_json(vmalert + "/api/v1/rules")["data"]["groups"]:
        for rule in group["rules"]:
            out[(group["name"], rule["name"])] = {
                "type": rule["type"], "health": rule["health"],
                "error": rule.get("lastError", ""), "samples": rule.get("lastSamples", 0),
                "state": rule.get("state", ""),
            }
    return out


def alerts(vmalert):
    out = {}
    for alert in get_json(vmalert + "/api/v1/alerts")["data"]["alerts"]:
        key = (alert["name"], json.dumps(alert["labels"], sort_keys=True))
        out[key] = {"state": alert["state"], "activeAt": alert["activeAt"]}
    return out


def instant(base, headers, query):
    url = base + "/api/v1/query?" + urllib.parse.urlencode({"query": query, "time": int(time.time())})
    status, body = mc.request(url, headers=headers)
    return status, json.loads(body) if status == 200 else body


def stored(base, headers, query):
    status, doc = instant(base, headers, query)
    if status != 200:
        return None
    return sorted(json.dumps({k: v for k, v in row["metric"].items()}, sort_keys=True)
                  for row in doc["data"]["result"])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--series", type=int, default=200_000)
    ap.add_argument("--rate", type=int, default=10_000, help="samples per second")
    ap.add_argument("--warmup-secs", type=int, default=360)
    ap.add_argument("--run-secs", type=int, default=600)
    ap.add_argument("--bin", default=os.path.join(HERE, "..", "..", "target", "release"))
    ap.add_argument("--out", default=os.path.join(HERE, "results", "vmalert-compare.json"))
    args = ap.parse_args()
    profile = os.path.join(HERE, "results", "hub-profile.json")
    if not os.path.exists(profile):
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "hub_profile.py")], check=True)

    root = tempfile.mkdtemp(prefix="artemis-vmalert-")
    os.chmod(root, 0o700)
    # Docker Desktop shares only the user's folders, not the temp directory,
    # so the rules a vmalert container mounts sit under target/.
    rules_dir = os.path.realpath(os.path.join(HERE, "..", "..", "target", f"vmalert-rules-{os.getpid()}"))
    os.makedirs(rules_dir)
    for path in glob.glob(os.path.join(RULES, "*.yml")):
        shutil.copy(path, rules_dir)
    with open(os.path.join(rules_dir, "artemis-lab.yml"), "w") as f:
        f.write(LAB_RULES)
    os.chmod(rules_dir, 0o755)
    network = f"vmalert-compare-{os.getpid()}"
    vm = f"{network}-vm"
    containers = [vm, f"{network}-on-vm", f"{network}-on-artemis"]
    proc = load = None
    try:
        docker("network", "create", network)
        vm_port = mc.free_port()
        docker("run", "-d", "--rm", "--name", vm, "--network", network,
               "-p", f"127.0.0.1:{vm_port}:8428", mc.VM_IMAGE, "-retentionPeriod=30d",
               "-search.latencyOffset=0s", "-search.disableCache")
        vm_url = f"http://127.0.0.1:{vm_port}"
        mc.wait(vm_url + "/health", "victoria-metrics")
        proc, art_url, art_headers = qs.start_artemis(args.bin, root)
        art_port = urllib.parse.urlparse(art_url).port
        total = args.warmup_secs + args.run_secs + 300
        load = subprocess.Popen([
            os.path.join(args.bin, "artemis-hub-load"), "--profile", profile,
            "--target", vm_url + "/api/v1/write",
            "--target", art_url + "/api/v1/write", "--header", f"Authorization: Bearer {qs.TOKEN}",
            "--series", str(args.series), "--rate", str(args.rate), "--churn-per-hour", "0",
            "--duration-secs", str(total), "--speedup", "1", "--workers", "8",
            "--batch-samples", "4000", "--report", os.path.join(root, "load.json")],
            stdout=subprocess.DEVNULL, stderr=open(os.path.join(root, "load.log"), "w"))
        time.sleep(args.warmup_secs)
        on_vm = start_vmalert(containers[1], network, rules_dir, f"http://{vm}:8428", None)
        on_art = start_vmalert(containers[2], network, rules_dir,
                               f"http://host.docker.internal:{art_port}", qs.TOKEN)
        time.sleep(args.run_secs)

        rules_vm, rules_art = rules(on_vm), rules(on_art)
        alerts_vm, alerts_art = alerts(on_vm), alerts(on_art)
        names = sorted(rules_vm)
        rule_rows = []
        for key in names:
            a, b = rules_vm[key], rules_art.get(key, {})
            rule_rows.append({"group": key[0], "rule": key[1], "type": a["type"],
                              "health_vm": a["health"], "health_artemis": b.get("health"),
                              "error_artemis": b.get("error") or None,
                              "samples_vm": a["samples"], "samples_artemis": b.get("samples"),
                              "state_vm": a["state"], "state_artemis": b.get("state")})
        recorded = []
        for key in names:
            if rules_vm[key]["type"] != "recording":
                continue
            sel = f'{{__name__="{key[1]}",{MARK}="1"}}'
            ref, art = stored(vm_url, {}, sel), stored(art_url, art_headers, sel)
            recorded.append({"record": key[1], "series_vm": None if ref is None else len(ref),
                             "series_artemis": None if art is None else len(art),
                             "same_series": ref == art})
        alert_series = {}
        for query in ("ALERTS", "ALERTS_FOR_STATE"):
            sel = f'{query}{{{MARK}="1"}}'
            ref, art = stored(vm_url, {}, sel), stored(art_url, art_headers, sel)
            alert_series[query] = {"vm": len(ref or []), "artemis": len(art or []),
                                   "same": ref == art,
                                   "only_vm": sorted(set(ref or []) - set(art or []))[:5],
                                   "only_artemis": sorted(set(art or []) - set(ref or []))[:5]}

        # Restart both vmalerts: the state of every pending/firing alert with
        # a `for` must come back from the store through remote read.
        docker("rm", "-f", containers[1], containers[2])
        on_vm = start_vmalert(containers[1], network, rules_dir, f"http://{vm}:8428", None)
        on_art = start_vmalert(containers[2], network, rules_dir,
                               f"http://host.docker.internal:{art_port}", qs.TOKEN)
        time.sleep(75)
        restored = {}
        for who, before, url in (("vm", alerts_vm, on_vm), ("artemis", alerts_art, on_art)):
            after = alerts(url)
            kept = [k for k, v in before.items() if k in after and after[k]["activeAt"] == v["activeAt"]]
            restored[who] = {"alerts_before": len(before), "alerts_after": len(after),
                             "active_at_kept": len(kept),
                             "lost": [list(k) for k in before if k not in after][:5],
                             "moved": [list(k) for k in before if k in after
                                       and after[k]["activeAt"] != before[k]["activeAt"]][:5]}
        alive = proc.poll() is None
    finally:
        for name in containers:
            docker("rm", "-f", name, check=False)
        docker("network", "rm", network, check=False)
        if load is not None:
            load.terminate()
            load.wait(timeout=30)
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
        shutil.rmtree(root, ignore_errors=True)
        shutil.rmtree(rules_dir, ignore_errors=True)

    errored = [r for r in rule_rows if r["health_artemis"] != "ok"]
    errored_vm = [r for r in rule_rows if r["health_vm"] != "ok"]
    summary = {
        "series": args.series, "rate": args.rate, "warmup_secs": args.warmup_secs,
        "run_secs": args.run_secs, "artemis_alive": alive,
        "rules": len(rule_rows),
        "alerting": sum(r["type"] == "alerting" for r in rule_rows),
        "recording": sum(r["type"] == "recording" for r in rule_rows),
        "unhealthy_on_artemis": len(errored), "unhealthy_on_vm": len(errored_vm),
        "same_state": sum(r["state_vm"] == r["state_artemis"] for r in rule_rows),
        "same_samples": sum(r["samples_vm"] == r["samples_artemis"] for r in rule_rows),
        "firing_or_pending_vm": len(alerts_vm), "firing_or_pending_artemis": len(alerts_art),
        "same_alerts": sorted(alerts_vm) == sorted(alerts_art),
        "recorded_same_series": sum(r["same_series"] for r in recorded),
        "recorded": len(recorded),
        "alert_series": alert_series, "restored": restored,
    }
    os.makedirs(os.path.dirname(args.out), exist_ok=True)
    with open(args.out, "w") as f:
        json.dump({"summary": summary, "rules": rule_rows, "recorded": recorded,
                   "unhealthy_on_artemis": errored}, f, indent=1)
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
