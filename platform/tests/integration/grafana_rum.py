#!/usr/bin/env python3
"""Real Grafana/RUM backend fixture, not a packaged frontend or pilot.

Docker, Go and OpenSSL are required. Only Grafana is published (random loopback
HTTP port); RUM uses verified TLS on an internal network. Cleanup touches only
this invocation's generated containers, network and three private state volumes.
"""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "artifacts/rum-grafana"
GRAFANA = "grafana/grafana:13.3.0@sha256:488984b716c0862639f91a698adbe2862677a5a07bad42da5f03f3030883b205"
PYTHON = "python:3.11-slim-bookworm@sha256:a83ba18aef0f865b1a4a611c2cf460fe446f2795673bbb9fe43be570439e3b39"
RUM = "artemis-rum:grafana-test"
PLUGIN = "artemis-rum-app"
RESOURCE = f"/api/plugins/{PLUGIN}/resources"
SOURCES = ["https://grafana.com/developers/plugin-tools/reference/plugin-json",
           "https://grafana.com/developers/plugin-tools/how-to-guides/app-plugins/add-authentication-for-app-plugins",
           "https://grafana.com/developers/plugin-tools/how-to-guides/app-plugins/add-resource-handler",
           "https://grafana.com/docs/grafana/latest/developer-resources/api-reference/http-api/api-legacy/admin/"]


def command(args, *, log=None, input_text=None, env=None, cwd=ROOT, timeout=120):
    if log:
        with log.open("w") as output:
            result = subprocess.run(args, input=input_text, text=True, stdout=output,
                                    stderr=subprocess.STDOUT, cwd=cwd, env=env, timeout=timeout)
        if result.returncode:
            raise RuntimeError(f"command failed; inspect {log.relative_to(ROOT)}")
        return ""
    result = subprocess.run(args, input=input_text, text=True, capture_output=True,
                            cwd=cwd, env=env, timeout=timeout)
    if result.returncode:
        # Do not echo arguments/stdin: either may contain ephemeral credentials.
        raise RuntimeError(f"{args[0]} command failed: {result.stderr[:1000]}")
    return result.stdout.strip()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args):
        return None


def request(base, path, *, user=None, method="GET", value=None, headers=None):
    outgoing = {"Accept": "application/json", **(headers or {})}
    if user:
        outgoing["Authorization"] = "Basic " + base64.b64encode(f"{user[0]}:{user[1]}".encode()).decode()
    body = None if value is None else json.dumps(value).encode()
    if body is not None:
        outgoing["Content-Type"] = "application/json"
    req = urllib.request.Request(base + path, data=body, headers=outgoing, method=method)
    try:
        response = urllib.request.build_opener(NoRedirect).open(req, timeout=15)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        raw = response.read(5 << 20)
        try:
            data = json.loads(raw)
        except (ValueError, UnicodeDecodeError):
            data = raw.decode(errors="replace")
        return response.status, dict(response.headers), data


def expect(base, path, status=200, **kwargs):
    actual, headers, data = request(base, path, **kwargs)
    if actual != status:
        raise AssertionError(f"{kwargs.get('method', 'GET')} {path}: expected {status}, got {actual}; {str(data)[:300]}")
    return headers, data


def wait_ready(check, description):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(0.5)
    raise RuntimeError(description + " readiness timed out")


def certificates(directory):
    spec = importlib.util.spec_from_file_location("artemis_tls_fixture", ROOT / "tests/kubernetes/fixtures.py")
    fixture = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fixture)
    fixture.certs(directory, "rum")
    # Individual read-only mounts are readable by nonroot containers; the host
    # temporary parent remains private and is removed after this fixture.
    for name in ["tls.crt", "tls.key", "ca.crt"]:
        (directory / name).chmod(0o644)


def build_plugin(architecture):
    destination = OUTPUT / "plugin"
    destination.mkdir(parents=True, exist_ok=True)
    target = destination / f"gpx_artemis_rum_linux_{architecture}"
    env = {**os.environ, "CGO_ENABLED": "0", "GOOS": "linux", "GOARCH": architecture}
    command(["go", "build", "-mod=readonly", "-trimpath", "-ldflags=-s -w", "-o", str(target), "./pkg"],
            env=env, cwd=ROOT / "plugins/grafana-artemis-app", log=OUTPUT / "go-build.log", timeout=600)
    target.chmod(0o755)
    manifest = {"type": "app", "id": PLUGIN, "name": "Artemis RUM internal backend fixture",
                "backend": True, "executable": "gpx_artemis_rum", "preload": False,
                "info": {"description": "Internal resources only; frontend not implemented", "author": {"name": "Artemis"},
                         "keywords": ["internal-fixture"], "logos": {"small": "img/logo.svg", "large": "img/logo.svg"},
                         "version": "0.0.0-internal", "updated": "2026-11-22"},
                "dependencies": {"grafanaDependency": ">=13.3.0", "plugins": []}}
    (destination / "plugin.json").write_text(json.dumps(manifest, indent=2) + "\n")
    (destination / "module.js").write_text("// Internal backend-loading stub; not the application UI.\nSystem.register([], function () { return { execute: function () {} }; });\n")
    (destination / "img").mkdir(exist_ok=True)
    (destination / "img/logo.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 14 8 2l6 12H2Z"/></svg>\n')
    return destination


SEED = r'''
import http.client,json,secrets,ssl,sys
config=json.load(sys.stdin)
trust=ssl.create_default_context(cafile="/trust/ca.crt")
def call(path,body,headers):
    connection=http.client.HTTPSConnection("rum",9020,context=trust,timeout=10)
    connection.request("POST",path,json.dumps(body),{"Content-Type":"application/json",**headers})
    response=connection.getresponse()
    result=json.loads(response.read())
    connection.close()
    return response.status,result
result={}
for alias,public in config.items():
    sessions=[]
    for release in ["1","2"]:
        headers={"x-artemis-project-key":public,"Origin":"https://fixture.invalid"}
        status,session=call("/v1/rum/sessions",{"schema_version":1,"platform":"web","application":"fixture","release":release,"build_id":"fixture-"+release,"consent":{"rum":True,"replay":False}},headers)
        assert status==201, ("bootstrap status",status)
        sid=session["session_id"]
        headers["Authorization"]="Bearer "+session["ingest_token"]
        events=[]
        for kind,name,attributes in [("view","/checkout",{}),("error","Checkout",{"error.type":"StateError"}),("network","HTTP GET",{"duration_ms":12,"failed":True})]:
            events.append({"id":secrets.token_hex(16),"kind":kind,"name":name,"wall_time_ms":1000+len(events),"monotonic_ms":len(events),"attributes":attributes,"trace_id":None,"span_id":None})
        batch={"schema_version":1,"stream_id":secrets.token_hex(16),"epoch":0,"batch_id":secrets.token_hex(16),"first_sequence":0,"events":events}
        path="/v1/rum/sessions/"+sid+"/events"
        status,receipt=call(path,batch,headers)
        assert status==200 and not receipt["duplicate"], ("event status",status)
        status,receipt=call(path,batch,headers)
        assert status==200 and receipt["duplicate"], ("retry status",status)
        sessions.append(sid)
    result[alias]={"sessions":sessions}
print(json.dumps(result))
'''


def verify(base, admin, users, other_org, seeded, credentials, projects, secure, ca):
    checks = []
    settings = {"enabled": True, "pinned": False, "jsonData": {"orgId": 1, "projects": projects}, "secureJsonData": secure}
    expect(base, f"/api/plugins/{PLUGIN}/settings", user=admin, method="POST", value=settings)
    # Enabling a copied config in another org must not bypass configured-org checks.
    expect(base, f"/api/plugins/{PLUGIN}/settings", user=admin, headers={"X-Grafana-Org-Id": str(other_org)}, method="POST", value=settings)
    for login, aliases in [("viewer", ["a-one", "mismatch"]), ("editor", ["a-one", "b-two"]), ("login-reader", ["a-one", "b-one", "mismatch"])]:
        _, result = expect(base, RESOURCE + "/projects", user=users[login])
        assert [item["id"] for item in result["projects"]] == aliases, (login, result)
    expect(base, RESOURCE + "/projects", status=401)
    _, denied = expect(base, RESOURCE + "/projects", user=users["other-viewer"], status=403)
    assert denied == {"error":"Artemis request unavailable"}, "cross-org request did not reach backend scope guard"
    expect(base, RESOURCE + "/projects", user=users["viewer"], headers={"X-Grafana-Org-Id": str(other_org)}, status=403)
    checks.append("real Grafana Viewer/Editor/login grants and anonymous/cross-org denial")
    for alias, user in [("a-one", users["viewer"]), ("a-two", admin), ("b-one", users["login-reader"]), ("b-two", users["editor"])]:
        root = RESOURCE + f"/projects/{alias}/rum"
        _, sessions = expect(base, root + "/explore/sessions?platform=web&has_error=true&limit=1", user=user)
        assert len(sessions["sessions"]) == 1 and not sessions["complete"]
        assert sessions["sessions"][0]["session"]["id"] in seeded[alias]["sessions"]
        cursor = urllib.parse.quote(sessions["next_cursor"], safe="")
        _, tail = expect(base, root + "/explore/sessions?platform=web&has_error=true&limit=1&after=" + cursor, user=user)
        assert tail["complete"] and len(tail["sessions"]) == 1
        sid = seeded[alias]["sessions"][0]
        _, timeline = expect(base, root + f"/sessions/{sid}/timeline", user=user)
        assert len(timeline["events"]) == 3
        group = next(item["error_group_id"] for item in timeline["events"] if item["event"]["kind"] == "error")
        _, summary = expect(base, root + f"/sessions/{sid}/summary", user=user)
        assert summary["error_count"] == 1 and summary["network_count"] == 1
        _, detail = expect(base, root + f"/error-groups/{group}", user=user)
        assert detail["group"]["event_count"] == 2 and detail["group"]["session_count"] == 2
        _, members = expect(base, root + f"/error-groups/{group}/sessions", user=user)
        assert {item["session"]["id"] for item in members["items"]} == set(seeded[alias]["sessions"])
        _, releases = expect(base, root + f"/error-groups/{group}/releases", user=user)
        assert {item["release"] for item in releases["items"]} == {"1", "2"}
        _, groups = expect(base, root + "/explore/error-groups", user=user)
        assert len(groups["items"]) == 1 and groups["items"][0]["id"] == group
        _, memberships = expect(base, root + f"/sessions/{sid}/error-groups", user=user)
        assert memberships["items"][0]["group"]["id"] == group
    checks.append("four real RUM scopes: sessions, continuation, timeline, errors, groups, members and releases")
    viewer = users["viewer"]
    root = RESOURCE + "/projects/a-one/rum"
    for alias in ["a-two", "b-one", "b-two", "unknown"]:
        expect(base, RESOURCE + f"/projects/{alias}/rum/sessions", user=viewer, status=404)
    expect(base, RESOURCE + "/projects/mismatch/rum/sessions", user=viewer, status=502)
    expect(base, root + "/sessions/" + seeded["b-two"]["sessions"][0] + "/timeline", user=viewer, status=404)
    for query in ["tenant=beta", "project=mobile", "queryUrl=https://rum:9021", "token=browser-controlled", "limit=1&limit=2", "limit=101"]:
        expect(base, root + "/sessions?" + query, user=viewer, status=400)
    for method in ["POST", "DELETE", "PUT"]:
        expect(base, root + "/sessions", user=viewer, method=method, status=405)
    expect(base, root + "/sessions", user=viewer, value={"tenant": "beta"}, status=405)
    for suffix in ["privacy/erase", "replay", "http://rum:9021/api/v1/rum/sessions"]:
        expect(base, root + "/" + suffix, user=viewer, status=404)
    _, fixed = expect(base, root + "/sessions", user=viewer, headers={"X-Artemis-Tenant": "beta", "X-Artemis-Project": "mobile", "X-Artemis-Project-Key": credentials["b-two"]["public"], "X-Upstream-URL": "https://rum-other:9021"})
    assert {item["id"] for item in fixed["sessions"]} == set(seeded["a-one"]["sessions"])
    checks.append("browser cannot select upstream scope/token/URL/method; configured wrong token fails scope attestation")
    for user in [admin, *users.values()]:
        status, _, value = request(base, f"/api/plugins/{PLUGIN}/settings", user=user)
        assert status in [200, 403]
        serialized = json.dumps(value)
        assert all(item["reader"] not in serialized for item in credentials.values())
        if status == 200:
            assert not value.get("secureJsonData")
    checks.append("settings responses never return encrypted reader credential values")
    for alias in ["untrusted", "wrong-name"]:
        expect(base, RESOURCE + f"/projects/{alias}/rum/sessions", user=admin, status=502)
    checks.append("real private TLS requires configured CA and matching Docker DNS SAN")
    return checks


def run(skip_build):
    OUTPUT.mkdir(parents=True, exist_ok=True)
    (OUTPUT / "result.json").unlink(missing_ok=True)
    if not skip_build:
        print("Building nonroot RUM runtime from locked workspace", flush=True)
        command(["docker", "build", "--target", "rum-runtime", "-t", RUM, "-f", "deploy/docker/Dockerfile", "."], log=OUTPUT / "docker-build.log", timeout=1800)
    architecture = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "amd64", "amd64": "amd64"}[command(["docker", "info", "--format", "{{.Architecture}}"])]
    print(f"Building Linux/{architecture} plugin with Grafana SDK 0.302.0", flush=True)
    plugin = build_plugin(architecture)
    toolchain = command(["go","version"],cwd=ROOT / "plugins/grafana-artemis-app")
    runtime_image = command(["docker","image","inspect",RUM,"--format","{{.Id}}"])
    run_id = "artemis-rum-grafana-" + secrets.token_hex(5)
    rum_name, grafana_name = run_id + "-rum", run_id + "-grafana"
    volumes = [run_id + suffix for suffix in ["-metadata", "-ledger", "-anchor"]]
    admin = ("fixture-admin", secrets.token_urlsafe(32))
    scopes = {"a-one": ("alpha", "store"), "a-two": ("alpha", "mobile"), "b-one": ("beta", "store"), "b-two": ("beta", "mobile")}
    credentials = {alias: {"public": secrets.token_urlsafe(32), "reader": secrets.token_urlsafe(32)} for alias in scopes}
    created_networks, created_volumes = [], []
    edge = run_id + "-edge"
    try:
        with tempfile.TemporaryDirectory(prefix=run_id + "-", dir=OUTPUT) as scratch:
            directory = Path(scratch)
            certificates(directory)
            ca = (directory / "ca.crt").read_text()
            config = '''ingest_bind = "0.0.0.0:9020"
query_bind = "0.0.0.0:9021"
admin_bind = "127.0.0.1:9022"
data_dir = "/var/lib/artemis/rum"
deletion_ledger_dir = "/var/lib/artemis/rum-ledger"
deletion_anchor_dir = "/var/lib/artemis/rum-anchor"
max_deletion_entries = 1000
[ingest_tls]
cert_file = "/etc/artemis/tls.crt"
key_file = "/etc/artemis/tls.key"
max_connections = 32
[query_tls]
cert_file = "/etc/artemis/tls.crt"
key_file = "/etc/artemis/tls.key"
max_connections = 32
'''
            for alias, (tenant, project) in scopes.items():
                config += f'''\n[[projects]]
tenant = "{tenant}"
id = "{project}"
public_key_sha256 = "{hashlib.sha256(credentials[alias]['public'].encode()).hexdigest()}"
origins = ["https://fixture.invalid"]
platforms = ["web"]
[[credentials]]
tenant = "{tenant}"
project = "{project}"
token_sha256 = "{hashlib.sha256(credentials[alias]['reader'].encode()).hexdigest()}"
permissions = ["rum:read"]
'''
            (directory / "rum.toml").write_text(config)
            (directory / "rum.toml").chmod(0o644)
            command(["docker", "network", "create", "--internal", run_id])
            created_networks.append(run_id)
            # Docker intentionally ignores published ports on internal bridges.
            # Only Grafana joins this separate host-facing bridge; disabling
            # masquerading avoids granting it a general outbound NAT path.
            command(["docker", "network", "create", "--opt", "com.docker.network.bridge.enable_ip_masquerade=false", edge])
            created_networks.append(edge)
            for volume in volumes:
                command(["docker", "volume", "create", volume])
                created_volumes.append(volume)
            mounts = []
            for filename in ["rum.toml", "tls.crt", "tls.key"]:
                mounts += ["--mount", f"type=bind,src={directory / filename},dst=/etc/artemis/{filename},readonly"]
            for volume, target in zip(volumes, ["rum", "rum-ledger", "rum-anchor"]):
                mounts += ["--mount", f"type=volume,src={volume},dst=/var/lib/artemis/{target}"]
            isolation = ["--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true", "--pids-limit=128", "--memory=512m", "--cpus=1"]
            command(["docker", "run", "--rm", "--network", run_id, *isolation, *mounts, RUM, "--config", "/etc/artemis/rum.toml", "--init-storage"])
            command(["docker", "run", "-d", "--name", rum_name, "--network", run_id, "--network-alias", "rum", "--network-alias", "rum-other", *isolation, *mounts, RUM, "--config", "/etc/artemis/rum.toml"])
            wait_ready(lambda: json.loads(command(["docker", "inspect", rum_name]))[0]["State"].get("Health", {}).get("Status") == "healthy", "RUM")
            runtime_state = json.loads(command(["docker","inspect",rum_name]))[0]
            assert runtime_state["Config"]["User"] == "65532:65532"
            assert not runtime_state["HostConfig"].get("PortBindings")
            assert len([m for m in runtime_state["Mounts"] if m["Type"]=="volume"]) == 3
            assert json.loads(command(["docker","network","inspect",run_id]))[0]["Internal"] is True
            seeded = json.loads(command(["docker", "run", "--rm", "-i", "--network", run_id, *isolation, "--mount", f"type=bind,src={directory / 'ca.crt'},dst=/trust/ca.crt,readonly", PYTHON, "python", "-c", SEED], input_text=json.dumps({key: value["public"] for key, value in credentials.items()})))
            print("Seeded real HTTPS RUM ingestion across four scopes", flush=True)
            env_file = directory / "grafana.env"
            env_file.write_text("\n".join([f"GF_SECURITY_ADMIN_USER={admin[0]}", f"GF_SECURITY_ADMIN_PASSWORD={admin[1]}", "GF_AUTH_ANONYMOUS_ENABLED=false", "GF_USERS_ALLOW_SIGN_UP=false", "GF_USERS_AUTO_ASSIGN_ORG_ROLE=Viewer", "GF_ANALYTICS_REPORTING_ENABLED=false", "GF_ANALYTICS_CHECK_FOR_UPDATES=false", "GF_ANALYTICS_CHECK_FOR_PLUGIN_UPDATES=false", "GF_PLUGINS_PREINSTALL_DISABLED=true", f"GF_PLUGINS_ALLOW_LOADING_UNSIGNED_PLUGINS={PLUGIN}", "GF_LOG_LEVEL=info", "GF_SERVER_ENABLE_GZIP=false"]) + "\n")
            command(["docker", "run", "-d", "--name", grafana_name, "--network", edge, *isolation, "--env-file", str(env_file), "-p", "127.0.0.1::3000", "--tmpfs", "/var/lib/grafana:uid=472,gid=0,mode=0700,size=128m", "--tmpfs", "/var/log/grafana:uid=472,gid=0,mode=0700,size=16m", "--tmpfs", "/tmp:mode=1777,size=32m", "--mount", f"type=bind,src={plugin},dst=/var/lib/grafana/plugins/{PLUGIN},readonly", GRAFANA])
            command(["docker", "network", "connect", run_id, grafana_name])
            binding = json.loads(command(["docker", "inspect", grafana_name]))[0]["NetworkSettings"]["Ports"]["3000/tcp"][0]
            assert binding["HostIp"] == "127.0.0.1"
            base = f"http://127.0.0.1:{binding['HostPort']}"
            wait_ready(lambda: request(base, "/api/health")[0] == 200, "Grafana")
            _, health = expect(base, "/api/health")
            assert health["version"] == "13.3.0"
            print("Grafana ready; configuring users and encrypted app settings", flush=True)
            _, org = expect(base, "/api/orgs", user=admin, method="POST", value={"name": run_id + "-other"})
            other_org = org["orgId"]
            users = {}
            for login, role, org_id in [("viewer", "Viewer", 1), ("editor", "Editor", 1), ("login-reader", "Viewer", 1), ("other-viewer", "Viewer", other_org)]:
                users[login] = (login, secrets.token_urlsafe(24))
                _, user = expect(base, "/api/admin/users", user=admin, method="POST", value={"name": login, "email": f"{login}@fixture.invalid", "login": login, "password": users[login][1], "OrgId": org_id})
                expect(base, f"/api/orgs/{org_id}/users/{user['id']}", user=admin, method="PATCH", value={"role": role})
            projects, secure = [], {}
            for alias, (tenant, project) in scopes.items():
                roles = {"a-one": ["Viewer", "Editor", "Admin"], "a-two": ["Admin"], "b-one": [], "b-two": ["Editor"]}[alias]
                projects.append({"id": alias, "label": alias, "tenant": tenant, "project": project, "queryUrl": "https://rum:9021", "roles": roles, "logins": ["login-reader"] if alias == "b-one" else []})
                secure["rum:" + alias], secure["ca:" + alias] = credentials[alias]["reader"], ca
            projects.append({"id": "mismatch", "label": "Deliberately mismatched token", "tenant": "alpha", "project": "store", "queryUrl": "https://rum:9021", "roles": ["Viewer"]})
            secure["rum:mismatch"], secure["ca:mismatch"] = credentials["b-two"]["reader"], ca
            # Keep TLS negative clients in the initial config so this fixture
            # does not depend on immediate settings hot-reload timing.
            for alias, url in [("untrusted","https://rum:9021"),("wrong-name","https://rum-other:9021")]:
                projects.append({"id":alias,"label":alias,"tenant":"alpha","project":"store","queryUrl":url,"roles":["Admin"]})
                secure["rum:"+alias]=credentials["a-one"]["reader"]
                if alias=="wrong-name": secure["ca:"+alias]=ca
            checks = verify(base, admin, users, other_org, seeded, credentials, projects, secure, ca)
            checks.append("reader credentials absent from Grafana/backend/RUM runtime logs")
            report = {"status": "pass", "grafana": "13.3.0", "grafana_image": GRAFANA, "sdk": "0.302.0", "go_toolchain":toolchain, "rum_image":runtime_image, "architecture": architecture, "checks": checks, "frontend": "internal manifest/module loading stub only", "pilot": False, "sources": SOURCES}
            # Log checks below must also pass before this success report is written.
    finally:
        leaked = False
        for name, label in [(grafana_name, "grafana"), (rum_name, "rum")]:
            result = subprocess.run(["docker", "logs", name], text=True, capture_output=True, timeout=30)
            logs = result.stdout + result.stderr
            for value in credentials.values():
                if value["reader"] in logs:
                    leaked = True
                    logs = logs.replace(value["reader"], "[REDACTED]")
            (OUTPUT / f"{label}.log").write_text(logs)
        cleanup_failed = []
        for name in [grafana_name, rum_name]:
            result = subprocess.run(["docker", "rm", "-f", name], capture_output=True, text=True, timeout=30)
            if result.returncode and "No such container" not in result.stderr:
                cleanup_failed.append(name)
        for volume in created_volumes:
            result = subprocess.run(["docker", "volume", "rm", volume], capture_output=True, timeout=30)
            if result.returncode: cleanup_failed.append(volume)
        for network in reversed(created_networks):
            result = subprocess.run(["docker", "network", "rm", network], capture_output=True, timeout=30)
            if result.returncode: cleanup_failed.append(network)
        assert not cleanup_failed, "fixture resource cleanup failed: " + ", ".join(cleanup_failed)
        assert not leaked, "reader credential leaked into runtime logs"
    report["cleanup"] = "removed only this invocation's containers, networks and state volumes"
    (OUTPUT / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-build", action="store_true", help="reuse the previously built RUM test image")
    run(parser.parse_args().skip_build)
