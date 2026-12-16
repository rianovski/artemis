#!/usr/bin/env python3
"""R5 X3: Artemis' health rules evaluated on Artemis, from Artemis' own metrics.

The four stores run as built. vmagent 1.154.1 scrapes their admin /metrics
(jobs artemis-<store> with a `store` label, as deploy/rules/README.md says)
and remote-writes into artemis-metrics; vmalert 1.154.1 evaluates
deploy/rules/artemis-hub-health.yml against artemis-metrics. Durations are
shortened (`for` 0s, groups every 10 s) so states change within minutes;
the rules' logic is tested at full length by vmalert-tool unittest, which
this also runs.

Phase 1, as started: logs get one push, the metric store gets vmagent's
samples, traces and profiles get nothing, so exactly the ingest alerts for
traces and profiles fire (and the volume alerts if this disk is that full).
Phase 2: one span reaches traces, the traces disk guard is set below the
disk's use, profiles is stopped and logs refuse a push with a bad token;
the trace ingest alert clears and the guard, store-down and log-discard
alerts fire for the right store.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import metrics_compare as mc  # noqa: E402
import vmalert_compare as vc  # noqa: E402

ROOT = os.path.realpath(os.path.join(HERE, "..", ".."))
VMAGENT_IMAGE = "victoriametrics/vmagent:v1.154.1"
VMALERT_TOOL_IMAGE = "victoriametrics/vmalert-tool:v1.154.1"
STORES = ("metrics", "logs", "traces", "profiles")
TOKEN = "health-rules-" + os.urandom(16).hex()
ADMIN = "health-admin-" + os.urandom(16).hex()


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def start_store(store, bin_dir, root):
    data, bind, admin = os.path.join(root, store), mc.free_port(), mc.free_port()
    os.makedirs(data, mode=0o700)
    text = open(os.path.join(ROOT, "configs", f"{store}.example.toml")).read()
    text = re.sub(r'(?m)^bind = .*', f'bind = "127.0.0.1:{bind}"', text)
    text = re.sub(r'(?m)^admin_bind = .*', f'admin_bind = "127.0.0.1:{admin}"\n'
                  f'admin_token_sha256 = "{sha(ADMIN)}"', text)
    text = re.sub(r'(?m)^grpc_bind = .*', f'grpc_bind = "127.0.0.1:{mc.free_port()}"', text)
    text = re.sub(r'(?m)^data_dir = .*', f'data_dir = "{data}"', text)
    text = re.sub(r'(?m)^maintenance_interval_secs = .*', "maintenance_interval_secs = 5", text)
    text = text.replace("0" * 64, sha(TOKEN))
    config = os.path.join(root, f"{store}.toml")
    with open(config, "w") as f:
        f.write(text)
    log = open(os.path.join(root, f"{store}.log"), "w")
    proc = subprocess.Popen([os.path.join(bin_dir, f"artemis-{store}"), "--config", config],
                            stdout=subprocess.DEVNULL, stderr=log)
    mc.wait(f"http://127.0.0.1:{admin}/healthz", f"artemis-{store}", proc)
    return {"proc": proc, "data": f"http://127.0.0.1:{bind}", "admin": admin, "bind": bind}


def http(method, url, body=b"", headers=None):
    request = urllib.request.Request(url, data=body if method != "GET" else None,
                                     method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()
    except urllib.error.URLError:
        return 0, b""


def varint(value):
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def field(number, payload):
    return varint(number << 3 | 2) + varint(len(payload)) + payload


def fixed64(number, value):
    return varint(number << 3 | 1) + value.to_bytes(8, "little")


def one_span():
    """An OTLP ExportTraceServiceRequest with one span, encoded by hand."""
    now = time.time_ns()
    span = (field(1, os.urandom(16)) + field(2, os.urandom(8)) + field(5, b"health-check")
            + fixed64(7, now - 1_000_000) + fixed64(8, now))
    attribute = field(1, b"service.name") + field(2, field(1, b"health-rules"))
    resource = field(1, attribute)
    return field(1, field(1, resource) + field(2, field(2, span)))


def firing(vmalert):
    out = set()
    for alert in vc.get_json(vmalert + "/api/v1/alerts")["data"]["alerts"]:
        if alert["state"] == "firing":
            out.add((alert["name"], alert["labels"].get("store", "")))
    return out


def scraped(stores):
    """What each store reports now, read the way vmagent reads it."""
    out = {}
    for store, s in stores.items():
        status, body = http("GET", f"http://127.0.0.1:{s['admin']}/metrics")
        out[store] = body.decode() if status == 200 else ""
    return out


def value(text, name):
    match = re.search(rf"(?m)^{re.escape(name)} (\S+)$", text)
    return float(match.group(1)) if match else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(ROOT, "target", "release"))
    ap.add_argument("--settle-secs", type=int, default=150)
    ap.add_argument("--out", default=os.path.join(HERE, "results", "artemis-health-rules.json"))
    args = ap.parse_args()

    unit = subprocess.run(["docker", "run", "--rm", "-v", f"{ROOT}/deploy/rules:/t", "-w", "/t",
                           VMALERT_TOOL_IMAGE, "unittest", "--files=/t/artemis-hub-health.test.yml"],
                          capture_output=True, text=True)
    unit_ok = unit.returncode == 0 and "SUCCESS" in unit.stdout + unit.stderr

    root = tempfile.mkdtemp(prefix="artemis-health-")
    work = os.path.join(ROOT, "target", f"health-rules-{os.getpid()}")
    os.makedirs(work)
    rules = open(os.path.join(ROOT, "deploy", "rules", "artemis-hub-health.yml")).read()
    rules = re.sub(r"(?m)^(\s+)for: .*$", r"\1for: 0s", rules)
    rules = rules.replace("interval: 1m", "interval: 10s")
    rules_dir = os.path.join(work, "rules")
    os.makedirs(rules_dir)
    with open(os.path.join(rules_dir, "artemis-hub-health.yml"), "w") as f:
        f.write(rules)
    network = f"health-rules-{os.getpid()}"
    agent, alert = f"{network}-vmagent", f"{network}-vmalert"
    stores = {}
    report = {}
    try:
        for store in STORES:
            stores[store] = start_store(store, args.bin, root)
        scrape = {"global": {"scrape_interval": "5s"}, "scrape_configs": [
            {"job_name": f"artemis-{store}", "static_configs": [{
                "targets": [f"host.docker.internal:{stores[store]['admin']}"],
                "labels": {"store": store}}]} for store in STORES]}
        with open(os.path.join(work, "scrape.yml"), "w") as f:
            json.dump(scrape, f)
        os.chmod(work, 0o755)
        os.chmod(rules_dir, 0o755)
        vc.docker("network", "create", network)
        metrics = f"http://host.docker.internal:{stores['metrics']['bind']}"
        vc.docker("run", "-d", "--rm", "--name", agent, "--network", network,
                  "--add-host", "host.docker.internal:host-gateway",
                  "-v", f"{work}:/etc/agent:ro", VMAGENT_IMAGE,
                  "-promscrape.config=/etc/agent/scrape.yml",
                  f"-remoteWrite.url={metrics}/api/v1/write",
                  f"-remoteWrite.bearerToken={TOKEN}", "-remoteWrite.flushInterval=1s")
        # The push comes after vmagent's first scrapes: a counter first seen
        # at 1 has no increase, and the log store would read as stalled.
        time.sleep(20)
        status, _ = http("POST", stores["logs"]["data"] + "/loki/api/v1/push",
                         json.dumps({"streams": [{"stream": {"job": "health"},
                                                  "values": [[str(time.time_ns()), "one line"]]}]}).encode(),
                         {"Authorization": f"Bearer {TOKEN}", "Content-Type": "application/json"})
        assert status == 204, status
        port = mc.free_port()
        vc.docker("run", "-d", "--rm", "--name", alert, "--network", network,
                  "--add-host", "host.docker.internal:host-gateway",
                  "-p", f"127.0.0.1:{port}:8880", "-v", f"{rules_dir}:/etc/vmalert:ro",
                  vc.VMALERT_IMAGE, "-rule=/etc/vmalert/*.yml", "-evaluationInterval=10s",
                  f"-datasource.url={metrics}", f"-remoteRead.url={metrics}",
                  f"-remoteWrite.url={metrics}", "-notifier.blackhole", "-httpListenAddr=:8880",
                  f"-datasource.bearerToken={TOKEN}", f"-remoteRead.bearerToken={TOKEN}",
                  f"-remoteWrite.bearerToken={TOKEN}")
        vmalert = f"http://127.0.0.1:{port}"
        mc.wait(vmalert + "/health", "vmalert")
        time.sleep(args.settle_secs)

        now = scraped(stores)
        volume = {store: value(now[store], f"artemis_{store}_disk_used_percent") for store in STORES}
        expected_volume = set()
        for store, used in volume.items():
            if used is not None and used > 80:
                expected_volume.add(("ArtemisVolumeFilling", store))
            if used is not None and used > 90:
                expected_volume.add(("ArtemisVolumeFull", store))
        expected1 = {("ArtemisTracesNotStored", ""), ("ArtemisProfileIngestionStalled", "")} | expected_volume
        got1 = firing(vmalert)
        rules_health = {r: v["health"] for r, v in vc.rules(vmalert).items()}
        families = {store: sorted(set(re.findall(r"(?m)^# TYPE (\S+)", now[store]))) for store in STORES}

        # Phase 2.
        status, body = http("POST", stores["traces"]["data"] + "/v1/traces", one_span(),
                            {"Authorization": f"Bearer {TOKEN}", "Content-Type": "application/x-protobuf"})
        assert status == 200, (status, body[:200])
        used = volume["traces"]
        high = max(2, min(99, int(used)))
        status, body = http("PUT", f"http://127.0.0.1:{stores['traces']['admin']}/settings",
                            json.dumps({"retention_secs": 604800,
                                        "disk_guard": {"high_pct": high, "low_pct": 1}}).encode(),
                            {"Authorization": f"Bearer {ADMIN}", "Content-Type": "application/json"})
        assert status == 200, (status, body[:200])
        stores["profiles"]["proc"].terminate()
        stores["profiles"]["proc"].wait(timeout=30)
        status, _ = http("POST", stores["logs"]["data"] + "/loki/api/v1/push", b"{}",
                         {"Authorization": "Bearer wrong-" + "x" * 40, "Content-Type": "application/json"})
        assert status in (401, 403), status
        time.sleep(args.settle_secs)
        got2 = firing(vmalert)
        expected2_present = {("ArtemisDiskGuardPruning", "traces"), ("ArtemisDiskGuardStuck", "traces"),
                             ("ArtemisStoreDown", "profiles"), ("ArtemisLogIngestionDiscards", "")}
        expected2_absent = {("ArtemisTracesNotStored", "")}
        after = scraped(stores)
        report = {
            "unit_tests": "pass" if unit_ok else (unit.stdout + unit.stderr)[-2000:],
            "rules_unhealthy": sorted(f"{g}/{r}" for (g, r), h in rules_health.items() if h != "ok"),
            "families": families,
            "disk_used_percent": volume,
            "phase1": {"expected": sorted(map(list, expected1)), "firing": sorted(map(list, got1)),
                       "pass": got1 == expected1},
            "phase2": {"must_fire": sorted(map(list, expected2_present)),
                       "must_clear": sorted(map(list, expected2_absent)),
                       "firing": sorted(map(list, got2)),
                       "traces_guard_stuck": value(after["traces"], "artemis_traces_disk_guard_stuck"),
                       "traces_guard_raises": value(after["traces"], "artemis_traces_disk_guard_raises_total"),
                       "pass": expected2_present <= got2 and not (expected2_absent & got2)},
        }
    finally:
        for name in (agent, alert):
            vc.docker("rm", "-f", name, check=False)
        vc.docker("network", "rm", network, check=False)
        for s in stores.values():
            if s["proc"].poll() is None:
                s["proc"].terminate()
                try:
                    s["proc"].wait(timeout=30)
                except subprocess.TimeoutExpired:
                    s["proc"].kill()
        shutil.rmtree(root, ignore_errors=True)
        shutil.rmtree(work, ignore_errors=True)
    report["pass"] = (report["unit_tests"] == "pass" and not report["rules_unhealthy"]
                      and report["phase1"]["pass"] and report["phase2"]["pass"])
    os.makedirs(os.path.dirname(args.out), exist_ok=True)
    with open(args.out, "w") as f:
        json.dump(report, f, indent=1)
    print(json.dumps({k: v for k, v in report.items() if k != "families"}, indent=1))
    sys.exit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()
