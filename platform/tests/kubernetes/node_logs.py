#!/usr/bin/env python3
"""Validate node log discovery on the disposable artemis-node-logs Kind cluster."""

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import ipaddress
import json
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.parse import urlencode, urlsplit
from urllib.request import Request, urlopen


NODE = "artemis-node-logs-control-plane"
COLLECTOR = "artemis-node-logs"
LONG = "long-start-" + "x" * 17000 + "-end"
EMITTER = """from pathlib import Path
import sys
import time

started = Path('/state/started')
if not started.exists():
    print('first-start', flush=True)
    print('first-stderr', file=sys.stderr, flush=True)
    print('long-start-' + 'x' * 17000 + '-end', flush=True)
    started.touch()
    raise SystemExit(17)

print('second-start', flush=True)
trigger = Path('/state/emit')
while True:
    if trigger.exists():
        print('during-gateway-outage', flush=True)
        trigger.unlink()
    time.sleep(0.1)
"""


def wait(check, message, timeout=90):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.2)
    raise AssertionError(message)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def forward(kube, namespace, pod, remote):
    port = free_port()
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen(
            [*kube, "-n", namespace, "port-forward", "--address", "127.0.0.1",
             f"pod/{pod}", f"{port}:{remote}"], stdout=log, stderr=log,
        )
        try:
            def connected():
                assert process.poll() is None, "port-forward exited"
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                        return True
                except OSError:
                    return False
            wait(connected, "port-forward did not open", timeout=10)
            yield port
        except Exception:
            log.seek(0)
            print(log.read().decode(), end="")
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)


def fixture(namespace, name, command, restart=False):
    container = {
        "name": "emitter", "image": "artemis-operations-test:phase8", "imagePullPolicy": "Never",
        "command": ["python3", "-u", "-c", command],
        "securityContext": {"allowPrivilegeEscalation": False, "readOnlyRootFilesystem": True,
                            "capabilities": {"drop": ["ALL"]}},
        "resources": {"limits": {"cpu": "100m", "memory": "64Mi"}},
    }
    spec = {
        "automountServiceAccountToken": False,
        "restartPolicy": "OnFailure" if restart else "Never",
        "securityContext": {"runAsNonRoot": True, "runAsUser": 65532, "runAsGroup": 65532,
                            "fsGroup": 65532, "seccompProfile": {"type": "RuntimeDefault"}},
        "containers": [container],
    }
    if restart:
        spec["volumes"] = [{"name": "state", "emptyDir": {}}]
        spec["initContainers"] = [{**container, "name": "initializer",
                                   "command": ["python3", "-u", "-c", "print('init-message')"]}]
        container["volumeMounts"] = [{"name": "state", "mountPath": "/state"}]
    return {"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": namespace},
            "spec": spec}


def timestamp_ns(value):
    base, dot, digits = value.rstrip("Z").partition(".")
    seconds = int(datetime.fromisoformat(base).replace(tzinfo=timezone.utc).timestamp())
    return seconds * 10**9 + int(digits.ljust(9, "0") if dot else "0")


def verify_profile(cmd, collector_pod, gateway_ip, backend_ip):
    gateway = (str(ipaddress.ip_address(gateway_ip)), 4318)
    backend = (str(ipaddress.ip_address(backend_ip)), 9013)
    denied = """def denied(address):
    try:
        with socket.create_connection(address, timeout=2):
            raise AssertionError('unexpected direct connection')
    except TimeoutError:
        pass
"""
    outsider = fixture("node-logs-decoy", "gateway-denial",
                       f"import socket\n{denied}\ndenied({gateway!r})")
    cmd("create", "-f", "-", input=json.dumps(outsider))
    cmd("-n", "node-logs-decoy", "wait", "--for=jsonpath={.status.phase}=Succeeded",
        "pod/gateway-denial", "--timeout=30s")

    egress = fixture(COLLECTOR, "collector-egress",
                     f"import socket\n{denied}\nsocket.create_connection({gateway!r}, timeout=3).close()\n"
                     f"denied({backend!r})")
    job = {"apiVersion": "batch/v1", "kind": "Job", "metadata": egress["metadata"],
           "spec": {"backoffLimit": 0, "activeDeadlineSeconds": 30,
                    "template": {"metadata": {"labels": {"app.kubernetes.io/name": COLLECTOR}},
                                 "spec": egress["spec"]}}}
    cmd("create", "-f", "-", input=json.dumps(job))
    cmd("-n", COLLECTOR, "wait", "--for=condition=complete", "job/collector-egress", "--timeout=40s")

    node = ["docker", "--context", "colima", "exec", NODE]
    identifier = collector_pod["status"]["containerStatuses"][0]["containerID"].removeprefix("containerd://")
    state = json.loads(subprocess.check_output([*node, "crictl", "inspect", identifier]))
    proc = f"/proc/{int(state['info']['pid'])}"
    status = dict(row.split(":", 1) for row in
                  subprocess.check_output([*node, "cat", f"{proc}/status"], text=True).splitlines())
    assert status["Uid"].split() == ["65532"] * 4
    assert int(status["CapEff"].strip(), 16) == 0
    assert status["NoNewPrivs"].strip() == "1" and status["Seccomp"].strip() == "2"
    mounts = {fields[4]: fields[5].split(",") for fields in (
        line.split() for line in subprocess.check_output(
            [*node, "cat", f"{proc}/mountinfo"], text=True
        ).splitlines()
    )}
    assert "ro" in mounts["/var/log/pods"] and "rw" in mounts["/var/lib/artemis"]
    assert subprocess.check_output(
        [*node, "stat", "-c", "%a %u:%g", "/var/lib/artemis-node-logs/log-spool"], text=True
    ).strip() == "700 65532:65532"
    subprocess.run(
        [*node, "test", "!", "-e", f"{proc}/root/var/run/secrets/kubernetes.io/serviceaccount/token"],
        check=True,
    )


def run(kube, token):
    def cmd(*args, **kwargs):
        return subprocess.check_output([*kube, *args], text=True, **kwargs)

    def pod(namespace, name):
        return json.loads(cmd("-n", namespace, "get", f"pod/{name}", "-o", "json"))

    def collector(previous=None):
        output = cmd("-n", COLLECTOR, "get", "pods",
                     "-l", f"app.kubernetes.io/name={COLLECTOR}", "-o", "json")
        for item in json.loads(output)["items"]:
            if (item["status"]["phase"] == "Running"
                    and not item["metadata"].get("deletionTimestamp")
                    and item["metadata"]["uid"] != previous):
                return item
        return None

    def scale(replicas):
        cmd("-n", "artemis", "scale", "deployment/artemis-gateway", f"--replicas={replicas}")

    def matches(port, selector):
        parameters = urlencode({"query": selector, "start": start, "end": time.time_ns() + 10**9,
                                "limit": 100, "direction": "forward"})
        request = Request(f"http://127.0.0.1:{port}/loki/api/v1/query_range?{parameters}",
                          headers={"Authorization": f"Bearer {token}",
                                   "X-Loki-Response-Encoding-Flags": "categorize-labels"})
        with urlopen(request, timeout=3) as response:
            rows = json.load(response)["data"]["result"]
        return [(stream["stream"], value) for stream in rows for value in stream["values"]]

    def metric(port, name):
        with urlopen(f"http://127.0.0.1:{port}/logs/metrics", timeout=2) as response:
            return int(dict(line.split() for line in response.read().decode().splitlines())[
                "artemis_log_" + name
            ])

    old = wait(collector, "node log DaemonSet did not start")
    for namespace in ("applications", "node-logs-decoy"):
        assert not cmd("get", "namespace", namespace, "--ignore-not-found", "-o", "name")
        cmd("create", "namespace", namespace)
        cmd("label", "namespace", namespace, "pod-security.kubernetes.io/enforce=restricted")
    start = time.time_ns() - 60 * 10**9
    cmd("create", "-f", "-", input=json.dumps(fixture("applications", "node-logs-fixture", EMITTER, True)))
    cmd("create", "-f", "-", input=json.dumps(
        fixture("node-logs-decoy", "decoy", "print('excluded-namespace', flush=True)")
    ))
    cmd("-n", "node-logs-decoy", "wait", "--for=jsonpath={.status.phase}=Succeeded",
        "pod/decoy", "--timeout=60s")

    def scheduled():
        workload = pod("applications", "node-logs-fixture")
        return workload if workload["spec"].get("nodeName") else None
    workload = wait(scheduled, "fixture pod was not scheduled")
    uid = workload["metadata"]["uid"]
    assert workload["spec"]["nodeName"] == NODE
    expected = {"init-message": ("initializer", "0", "stdout"),
                "first-start": ("emitter", "0", "stdout"),
                "first-stderr": ("emitter", "0", "stderr"),
                LONG: ("emitter", "0", "stdout"),
                "second-start": ("emitter", "1", "stdout")}
    selector = '{service_namespace="applications"}'

    with forward(kube, "artemis", "artemis-logs-0", 9013) as backend:
        wait(lambda: len(matches(backend, selector)) >= len(expected), "discovered pod records missing")
        assert not matches(backend, '{service_namespace="node-logs-decoy"}')
        scale(0)
        try:
            cmd("-n", "artemis", "wait", "--for=delete", "pod",
                "-l", "app.kubernetes.io/name=artemis-gateway", "--timeout=90s")
            cmd("-n", "applications", "exec", "node-logs-fixture", "--",
                "python3", "-c", "from pathlib import Path; Path('/state/emit').touch()")
            old_name = old["metadata"]["name"]
            with forward(kube, COLLECTOR, old_name, 8080) as agent:
                wait(lambda: metric(agent, "spool_pending_records") == 1, "outage batch was not saved")
                assert len(matches(backend, selector)) == len(expected)
            cmd("-n", COLLECTOR, "delete", f"pod/{old_name}", "--timeout=90s")
            new = wait(lambda: collector(old["metadata"]["uid"]), "collector pod was not replaced")
            with forward(kube, COLLECTOR, new["metadata"]["name"], 8080) as agent:
                assert metric(agent, "spool_recovered_records_total") == 1
        finally:
            scale(1)
        cmd("-n", "artemis", "rollout", "status", "deployment/artemis-gateway", "--timeout=120s")
        expected["during-gateway-outage"] = ("emitter", "1", "stdout")
        wait(lambda: len(matches(backend, selector)) >= len(expected), "outage log did not replay")
        with forward(kube, COLLECTOR, new["metadata"]["name"], 8080) as agent:
            wait(lambda: metric(agent, "spool_pending_records") == 0, "local ACK not synced")
            assert metric(agent, "kubernetes_files") == 3
        rows = matches(backend, selector)
        assert len(rows) == len(expected), [row[1][1][:100] for row in rows]
        assert {value[1] for _, value in rows} == expected.keys()
        timestamps = {}
        for container, restart, _ in set(expected.values()):
            path = f"/var/log/pods/applications_node-logs-fixture_{uid}/{container}/{restart}.log"
            raw = subprocess.check_output(["docker", "--context", "colima", "exec", NODE, "cat", path],
                                          text=True)
            for line in raw.splitlines():
                stamp, _, _, body = line.split(" ", 3)
                key = LONG if body.startswith("long-start-") else body
                if key in expected:
                    timestamps[key] = timestamp_ns(stamp)
        for labels, (timestamp, message, categorized) in rows:
            container, restart, stream = expected[message]
            assert labels["service_name"] == container
            metadata = categorized["structuredMetadata"]
            for key, value in {
                "resource_k8s_namespace_name": "applications", "resource_k8s_pod_name": "node-logs-fixture",
                "resource_k8s_pod_uid": uid, "resource_k8s_node_name": NODE,
                "resource_k8s_container_name": container, "resource_k8s_container_restart_count": restart,
                "log_iostream": stream,
            }.items():
                assert metadata[key] == value, (key, metadata)
            assert int(timestamp) == timestamps[message]
        assert not matches(backend, '{service_namespace="node-logs-decoy"}')

    gateway_ip = cmd("-n", "artemis", "get", "pods", "-l", "app.kubernetes.io/name=artemis-gateway",
                     "-o", "jsonpath={.items[0].status.podIP}")
    backend_ip = pod("artemis", "artemis-logs-0")["status"]["podIP"]
    verify_profile(cmd, pod(COLLECTOR, new["metadata"]["name"]), gateway_ip, backend_ip)
    version = json.loads(cmd("version", "-o", "json"))["serverVersion"]["gitVersion"]
    print(json.dumps({"kubernetes_version": version, "verified_records": len(expected), "init_container": True,
                      "container_restart": True, "namespace_filter": True, "exact_cri_timestamps": True,
                      "partial_reassembly_bytes": len(LONG), "metadata": True,
                      "collector_replaced_during_gateway_outage": True, "tls_gateway_replay": True,
                      "network_policy": True, "restricted_collector_process": True}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kubeconfig", type=Path)
    parser.add_argument("reader_token_file", type=Path)
    args = parser.parse_args()
    context = "kind-artemis-node-logs"
    kube = ["kubectl", "--kubeconfig", str(args.kubeconfig), "--context", context]
    view = json.loads(subprocess.check_output([*kube, "config", "view", "--minify", "-o", "json"]))
    host = urlsplit(view["clusters"][0]["cluster"]["server"]).hostname
    if view["current-context"] != context or host not in ("127.0.0.1", "localhost", "::1"):
        raise SystemExit("validation requires the loopback Kind context kind-artemis-node-logs")
    label = subprocess.check_output(
        ["docker", "--context", "colima", "inspect", "--format",
         '{{ index .Config.Labels "io.x-k8s.kind.cluster" }}', NODE], text=True,
    )
    if label.strip() != "artemis-node-logs":
        raise SystemExit("the disposable Kind node is unavailable")
    run(kube, args.reader_token_file.read_text().strip())


if __name__ == "__main__":
    main()
