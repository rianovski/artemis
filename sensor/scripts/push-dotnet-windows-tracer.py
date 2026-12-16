#!/usr/bin/env python3
"""Mirrors the OpenTelemetry .NET auto-instrumentation for Windows (phase 18.10)
into the registry, for `artemis-sensor host-apm enable --pool` on IIS hosts that
cannot reach GitHub. The release zip is checked against the digest GitHub lists,
then pushed as one windows/amd64 image whose single layer holds its files under
`autoinstrumentation/` (the layout the agent's tracer pull reads).

  push-dotnet-windows-tracer.py VERSION [--config registry-config.json]
                                [--repo registry.example.com/artemis/autoinstrumentation-dotnet-windows]
"""
import argparse, hashlib, importlib.util, io, json, os, shutil, sys, tempfile, urllib.request, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("hostrelease", os.path.join(HERE, "push-host-release.py"))
hostrelease = importlib.util.module_from_spec(spec)
spec.loader.exec_module(hostrelease)

ASSET = "opentelemetry-dotnet-instrumentation-windows.zip"


def release_zip(version):
    api = f"https://api.github.com/repos/open-telemetry/opentelemetry-dotnet-instrumentation/releases/tags/v{version}"
    release = json.load(urllib.request.urlopen(api, timeout=60))
    asset = next((a for a in release["assets"] if a["name"] == ASSET), None)
    if not asset:
        raise SystemExit(f"v{version} has no {ASSET}")
    data = urllib.request.urlopen(asset["browser_download_url"], timeout=600).read()
    want = (asset.get("digest") or "").removeprefix("sha256:")
    got = hashlib.sha256(data).hexdigest()
    if want and want != got:
        raise SystemExit(f"{ASSET}: sha256 {got} is not the {want} GitHub lists")
    print(f"{ASSET} v{version}: {len(data)} bytes, sha256 {got}" + ("" if want else " (GitHub lists no digest)"))
    return data


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("version")
    ap.add_argument("--repo", default="registry.example.com/artemis/autoinstrumentation-dotnet-windows")
    ap.add_argument("--config", default=os.path.expanduser("~/Documents/Codex/2026-10-08/bro/work/registry-config.json"))
    a = ap.parse_args()
    reg = hostrelease.Registry(a.repo, a.config)
    if reg.call("HEAD", f"/manifests/{a.version}", headers={"Accept": "application/vnd.oci.image.manifest.v1+json"})[0] == 200:
        raise SystemExit(f"{a.repo}:{a.version} already exists")
    data = release_zip(a.version)
    work = tempfile.mkdtemp()
    try:
        root = os.path.join(work, "autoinstrumentation")
        with zipfile.ZipFile(io.BytesIO(data)) as z:
            for name in z.namelist():
                target = os.path.realpath(os.path.join(root, name))
                if not target.startswith(os.path.realpath(root) + os.sep):
                    raise SystemExit(f"{ASSET}: {name} points outside the archive")
            z.extractall(root)
        layer, diff_id = hostrelease.layer(work)
    finally:
        shutil.rmtree(work)
    layer_digest = reg.blob(layer)
    config = json.dumps({"architecture": "amd64", "os": "windows",
                         "config": {"Labels": {"org.opencontainers.image.version": a.version,
                                               "org.opencontainers.image.source": "https://github.com/open-telemetry/opentelemetry-dotnet-instrumentation"}},
                         "rootfs": {"type": "layers", "diff_ids": ["sha256:" + diff_id]}}, separators=(",", ":")).encode()
    config_digest = reg.blob(config)
    digest, _ = reg.manifest(a.version, {
        "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": len(config)},
        "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer_digest, "size": len(layer)}],
    }, "application/vnd.oci.image.manifest.v1+json")
    print(f"{a.repo}:{a.version}@{digest}")


if __name__ == "__main__":
    main()
