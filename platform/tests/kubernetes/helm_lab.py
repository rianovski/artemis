#!/usr/bin/env python3
"""X1: the Helm chart (deploy/helm/artemis) installed on a throwaway k3s.

k3s runs in a Docker container with its own kubeconfig under target/ (never
the default context). The store images are the release images the chart
names by default (`sh scripts/build-images.sh --local` builds them), imported
into its containerd. Then, in a namespace that enforces the restricted Pod
Security standard:

  1. install: four StatefulSets become ready; one record is written to and
     read back from each store (through kubectl port-forward);
  2. upgrade: retention and resources change, every pod restarts on its
     volume, the records are still there;
  3. rollback to revision 1: the same, and the config is the first one again;
  4. snapshots: a run of the CronJob snapshots every store and prunes;
  5. NetworkPolicy: a pod with the client label reaches a store's data port,
     a pod without it does not, and nothing reaches the admin port but the
     snapshot job and the configured scrapers;
  6. uninstall: the volumes stay (PVC retention).

  python3 tests/kubernetes/helm_lab.py [--keep]
"""
import argparse
import base64
import hashlib
import json
import os
import secrets
import socket
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(ROOT, "tests", "integration"))
from logs_smoke import call  # noqa: E402
from metrics_smoke import request as metrics_request  # noqa: E402
from profiles_smoke import cpu_profile, list_profiles, upload  # noqa: E402
from traces_smoke import make_trace, request as traces_request  # noqa: E402

K3S = "rancher/k3s:v1.31.4-k3s1"
IMAGES = [f"registry.example.com/artemis/artemis-{s}:v0.2.0" for s in ("metrics", "logs", "traces", "profiles")]
CURL = "curlimages/curl:8.11.1"
NAMESPACE = "artemis-lab"
RELEASE = "lab"
CHART = os.path.join(ROOT, "deploy", "helm", "artemis")
STORES = {"metrics": (9009, 9010), "logs": (9013, 9014), "traces": (9011, 9012), "profiles": (9015, 9016)}


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Lab:
    def __init__(self, work):
        self.work = work
        self.kubeconfig = os.path.join(work, "kubeconfig")
        self.container = f"artemis-helm-lab-{os.getpid()}"
        self.forwards = []

    def run(self, *args, check=True, input=None, timeout=600):
        result = subprocess.run(list(args), capture_output=True, text=True, input=input, timeout=timeout)
        if check and result.returncode != 0:
            raise SystemExit(f"{' '.join(args[:4])}…: {result.stderr.strip()[-2000:]}")
        return result

    def kubectl(self, *args, **kw):
        return self.run("kubectl", "--kubeconfig", self.kubeconfig, "-n", NAMESPACE, *args, **kw)

    def helm(self, *args, **kw):
        return self.run("helm", "--kubeconfig", self.kubeconfig, "-n", NAMESPACE, *args, **kw)

    def start(self):
        api = free_port()
        self.run("docker", "run", "-d", "--privileged", "--name", self.container, "-p", f"127.0.0.1:{api}:6443",
                 K3S, "server", "--disable=traefik,metrics-server", "--tls-san=127.0.0.1")
        deadline = time.time() + 180
        while time.time() < deadline:
            got = self.run("docker", "exec", self.container, "cat", "/etc/rancher/k3s/k3s.yaml", check=False)
            if got.returncode == 0 and "server:" in got.stdout:
                with open(self.kubeconfig, "w") as f:
                    f.write(got.stdout.replace("https://127.0.0.1:6443", f"https://127.0.0.1:{api}"))
                os.chmod(self.kubeconfig, 0o600)
                ready = self.run("kubectl", "--kubeconfig", self.kubeconfig, "get", "nodes", check=False)
                if " Ready" in ready.stdout:
                    break
            time.sleep(2)
        else:
            raise SystemExit("k3s did not become ready")
        for name in ("coredns", "local-path-provisioner"):
            # k3s applies its add-ons a little after the node is ready.
            deadline = time.time() + 180
            while self.run("kubectl", "--kubeconfig", self.kubeconfig, "-n", "kube-system", "get",
                           f"deployment/{name}", check=False).returncode != 0:
                if time.time() > deadline:
                    raise SystemExit(f"{name} never appeared")
                time.sleep(2)
            self.run("kubectl", "--kubeconfig", self.kubeconfig, "-n", "kube-system", "rollout", "status",
                     f"deployment/{name}", "--timeout=180s")
        for image in IMAGES + [CURL]:
            if self.run("docker", "image", "inspect", image, check=False).returncode != 0:
                self.run("docker", "pull", image)
            # The release images are linux/amd64, like the hub's nodes; on an
            # arm64 machine they run under the Docker VM's emulation.
            platform = ["--platform", "linux/amd64"] if image in IMAGES else []
            save = subprocess.Popen(["docker", "save", *platform, image], stdout=subprocess.PIPE)
            subprocess.run(["docker", "exec", "-i", self.container, "ctr", "-n", "k8s.io", "images", "import",
                            *platform, "-"],
                           stdin=save.stdout, check=True, capture_output=True)
            save.wait()

    def forward(self, service, port):
        local = free_port()
        proc = subprocess.Popen(["kubectl", "--kubeconfig", self.kubeconfig, "-n", NAMESPACE, "port-forward",
                                 f"svc/{service}", f"{local}:{port}"], stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, text=True)
        proc.stdout.readline()  # "Forwarding from …"
        self.forwards.append(proc)
        return local

    def close_forwards(self):
        for proc in self.forwards:
            proc.terminate()
            proc.wait(timeout=10)
        self.forwards = []

    def stop(self):
        self.close_forwards()
        self.run("docker", "rm", "-fv", self.container, check=False)


def values(token_sha, admin_sha, retention_scale=1, memory="256Mi"):
    stores = {}
    for name in STORES:
        stores[name] = {
            "persistence": {"size": "1Gi"},
            "resources": {"requests": {"cpu": "50m", "memory": "64Mi"}, "limits": {"cpu": "1", "memory": memory}},
            "retentionSecs": 86400 * retention_scale,
        }
    return {
        "credentials": [{"tenant": "lab", "tokenSha256": token_sha, "access": "read_write"}],
        "admin": {"tokenSha256": admin_sha, "existingSecret": "artemis-admin"},
        "snapshots": {"enabled": True, "keep": 1},
        "stores": stores,
        "networkPolicy": {
            "dataFrom": [{"podSelector": {"matchLabels": {"artemis.io/client": "true"}}}],
            "adminFrom": [{"podSelector": {"matchLabels": {"artemis.io/scraper": "true"}}}],
        },
    }


def write_values(work, name, data):
    path = os.path.join(work, f"{name}.json")
    with open(path, "w") as f:
        json.dump(data, f)
    return path


def records(lab, token, now):
    """Writes one record to each store (once) or reads them back."""
    ports = {name: lab.forward(f"{RELEASE}-{name}", data) for name, (data, _) in STORES.items()}
    start = now // 1_000_000
    trace_id, trace = make_trace(7, now)

    def write():
        status, body = metrics_request(ports["metrics"], "/api/v1/write", token, [(start, 42.0)])
        assert (status, body) == (204, b""), (status, body)
        push = json.dumps({"streams": [{"stream": {"app": "helm-lab"}, "values": [[str(now), "chart line"]]}]})
        status, body = call(ports["logs"], "/loki/api/v1/push", token, push.encode(),
                            {"Content-Type": "application/json"})
        assert status == 204, (status, body)
        status, body = traces_request(ports["traces"], "/v1/traces", token, trace)
        assert status == 200, (status, body)
        status, body = upload(ports["profiles"], token, cpu_profile(now, 1_000_000))
        assert status == 200, (status, body)

    def read():
        query = f"/api/v1/query?query=crash_probe&time={start / 1000 + 1}"
        status, body = metrics_request(ports["metrics"], query, token)
        assert status == 200, (status, body)
        metric = [r["value"][1] for r in json.loads(body)["data"]["result"]]
        params = f'query=%7Bapp%3D%22helm-lab%22%7D&start={now - 10**9}&end={now + 10**9}'
        status, body = call(ports["logs"], f"/loki/api/v1/query_range?{params}", token)
        assert status == 200, (status, body)
        lines = [v[1] for s in json.loads(body)["data"]["result"] for v in s["values"]]
        status, _ = traces_request(ports["traces"], f"/api/traces/{trace_id}", token)
        profiles = len(list_profiles(ports["profiles"], token, now, now + 1))
        return {"metric": metric, "log_lines": lines, "trace_status": status, "profiles": profiles}

    return write, read


def wait_ready(lab):
    for name in STORES:
        lab.kubectl("rollout", "status", f"statefulset/{RELEASE}-{name}", "--timeout=300s")


def pod_uids(lab):
    out = lab.kubectl("get", "pods", "-l", "app.kubernetes.io/part-of=artemis", "-o", "json").stdout
    return {p["metadata"]["name"]: p["metadata"]["uid"] for p in json.loads(out)["items"]
            if p["metadata"]["name"].startswith(f"{RELEASE}-") and "snapshots" not in p["metadata"]["name"]}


PROBE = """apiVersion: v1
kind: Pod
metadata:
  name: {name}
  labels: {labels}
spec:
  restartPolicy: Never
  automountServiceAccountToken: false
  securityContext: {{runAsNonRoot: true, runAsUser: 65532, seccompProfile: {{type: RuntimeDefault}}}}
  containers:
    - name: probe
      image: {image}
      command: [/bin/sh, -c, "{command}"]
      securityContext: {{allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {{drop: [ALL]}}}}
"""


def probe(lab, name, labels, url):
    """HTTP status a pod gets from `url`, or 'blocked' when it cannot connect.
    The pod waits first: a policy controller such as kube-router adds a new
    pod's address to its allow sets a few seconds after the pod starts."""
    command = f"sleep 10; curl -s -o /dev/null -w %{{http_code}} --connect-timeout 5 --max-time 8 {url} || echo blocked"
    lab.kubectl("apply", "-f", "-", input=PROBE.format(name=name, labels=json.dumps(labels), image=CURL,
                                                        command=command))
    lab.kubectl("wait", f"pod/{name}", "--for=jsonpath={.status.phase}=Succeeded", "--timeout=120s")
    out = lab.kubectl("logs", name).stdout.strip()
    lab.kubectl("delete", "pod", name, "--wait=false")
    return out.replace("000", "")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--keep", action="store_true", help="leave the k3s container running")
    ap.add_argument("--out", default=os.path.join(ROOT, "tests", "kubernetes", "results"))
    args = ap.parse_args()
    work = os.path.join(ROOT, "target", "helm-lab", f"run-{os.getpid()}")
    os.makedirs(work, mode=0o700)
    lab = Lab(work)
    token, admin = secrets.token_urlsafe(32), secrets.token_urlsafe(32)
    token_sha = hashlib.sha256(token.encode()).hexdigest()
    admin_sha = hashlib.sha256(admin.encode()).hexdigest()
    result = {"k3s": K3S, "chart": CHART.replace(ROOT + "/", "")}
    try:
        lab.start()
        lab.run("kubectl", "--kubeconfig", lab.kubeconfig, "create", "namespace", NAMESPACE)
        lab.run("kubectl", "--kubeconfig", lab.kubeconfig, "label", "namespace", NAMESPACE,
                "pod-security.kubernetes.io/enforce=restricted")
        lab.kubectl("create", "secret", "generic", "artemis-admin", f"--from-literal=token={admin}")

        # 1. install
        first = write_values(work, "values-1", values(token_sha, admin_sha))
        lab.helm("install", RELEASE, CHART, "-f", first, "--wait", "--timeout", "5m")
        wait_ready(lab)
        now = time.time_ns()
        write, read = records(lab, token, now)
        write()
        installed = read()
        lab.close_forwards()
        expected = {"metric": ["42"], "log_lines": ["chart line"], "trace_status": 200, "profiles": 1}
        assert installed == expected, installed
        result["install"] = installed

        # 2. upgrade: other retention and memory limit, so every pod restarts.
        before = pod_uids(lab)
        second = write_values(work, "values-2", values(token_sha, admin_sha, retention_scale=2, memory="384Mi"))
        lab.helm("upgrade", RELEASE, CHART, "-f", second, "--wait", "--timeout", "5m")
        wait_ready(lab)
        after = pod_uids(lab)
        assert all(before[n] != after[n] for n in before), (before, after)
        _, read = records(lab, token, now)
        upgraded = read()
        lab.close_forwards()
        assert upgraded == expected, upgraded
        config = lab.kubectl("get", "secret", f"{RELEASE}-logs-config", "-o", "jsonpath={.data.logs\\.toml}").stdout
        assert "retention_secs = 172800" in base64.b64decode(config).decode()
        result["upgrade"] = {"pods_restarted": len(after), "records": upgraded, "retention_secs": 172800}

        # 3. rollback to the first revision.
        lab.helm("rollback", RELEASE, "1", "--wait", "--timeout", "5m")
        wait_ready(lab)
        _, read = records(lab, token, now)
        rolled = read()
        lab.close_forwards()
        assert rolled == expected, rolled
        config = lab.kubectl("get", "secret", f"{RELEASE}-logs-config", "-o", "jsonpath={.data.logs\\.toml}").stdout
        assert "retention_secs = 86400" in base64.b64decode(config).decode()
        history = json.loads(lab.helm("history", RELEASE, "-o", "json").stdout)
        result["rollback"] = {"records": rolled, "retention_secs": 86400,
                              "revisions": [[h["revision"], h["status"], h["description"]] for h in history]}

        # 4. snapshots: two runs of the CronJob; keep = 1 leaves one per store.
        snapshot_runs = []
        for run in ("1", "2"):
            job = f"{RELEASE}-snapshots-manual-{run}"
            lab.kubectl("create", "job", job, f"--from=cronjob/{RELEASE}-snapshots")
            lab.kubectl("wait", f"job/{job}", "--for=condition=complete", "--timeout=300s")
            snapshot_runs.append(lab.kubectl("logs", f"job/{job}").stdout.strip().splitlines())
            time.sleep(1.1)  # snapshot names have one-second resolution
        # Read the admin ports from a scraper pod inside the cluster (the
        # policy admits it), not through kubectl port-forward, which drops
        # connections under amd64 emulation on an arm64 machine.
        lab.kubectl("apply", "-f", "-", input=PROBE.format(
            name="scraper", labels=json.dumps({"artemis.io/scraper": "true"}), image=CURL, command="sleep 600"))
        lab.kubectl("wait", "pod/scraper", "--for=condition=Ready", "--timeout=120s")
        time.sleep(10)  # the policy controller admits a new pod a few seconds late
        kept = {}
        for name, (_, admin_port) in STORES.items():
            base = f"http://{RELEASE}-{name}-admin:{admin_port}"
            listed = lab.kubectl("exec", "scraper", "--", "curl", "-fsS", "--retry", "5", "--retry-all-errors",
                                 f"{base}/snapshots").stdout
            kept[name] = [s["name"] for s in json.loads(listed)["data"]]
            scraped = lab.kubectl("exec", "scraper", "--", "curl", "-fsS", "--retry", "5", "--retry-all-errors",
                                  f"{base}/metrics").stdout
            assert f"artemis_{name}_snapshot_failures_total 0" in scraped, name
        lab.kubectl("delete", "pod", "scraper", "--wait=false")
        assert all(len(v) == 1 for v in kept.values()), kept
        result["snapshots"] = {"runs": snapshot_runs, "kept_per_store": kept}

        # 5. NetworkPolicy, from inside the cluster.
        logs_data = f"http://{RELEASE}-logs:9013/loki/api/v1/labels"
        logs_admin = f"http://{RELEASE}-logs-admin:9014/metrics"
        policy = {
            "client_to_data": probe(lab, "client-data", {"artemis.io/client": "true"}, logs_data),
            "other_to_data": probe(lab, "other-data", {"app": "other"}, logs_data),
            "client_to_admin": probe(lab, "client-admin", {"artemis.io/client": "true"}, logs_admin),
            "scraper_to_admin": probe(lab, "scraper-admin", {"artemis.io/scraper": "true"}, logs_admin),
        }
        assert policy == {"client_to_data": "401", "other_to_data": "blocked", "client_to_admin": "blocked",
                          "scraper_to_admin": "200"}, policy
        result["network_policy"] = policy

        # 6. uninstall keeps the volumes.
        lab.helm("uninstall", RELEASE, "--wait")
        pvcs = json.loads(lab.kubectl("get", "pvc", "-o", "json").stdout)["items"]
        result["uninstall"] = {"pvcs_kept": sorted(p["metadata"]["name"] for p in pvcs)}
        assert len(pvcs) == 4, result["uninstall"]
        result["ok"] = True
    finally:
        if not args.keep:
            lab.stop()
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "helm-lab.json"), "w") as f:
        json.dump(result, f, indent=1)
        f.write("\n")
    print(json.dumps(result, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
