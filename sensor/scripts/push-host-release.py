#!/usr/bin/env python3
"""Pushes a host release: one OCI image index with a linux/amd64 and a
windows/amd64 image, each a single layer holding that platform's package
directory (binary + installer). Artemis Insight offers the newest release tag
to enrolled hosts; the agent downloads its platform's layer, checks the
digest and takes its binary from it. The same layer is the package an
administrator downloads from Manage Observability.

  push-host-release.py TAG LINUX_DIR WINDOWS_DIR [--config registry-config.json]
                       [--repo registry.example.com/artemis/artemis-sensor-host] [--out DIR]
"""
import argparse, base64, gzip, hashlib, io, json, os, sys, tarfile, urllib.error, urllib.parse, urllib.request

def layer(directory):
    """A reproducible tar.gz of a directory's files (mode kept, no owner, no times)."""
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for root, dirs, files in os.walk(directory):
            dirs.sort()
            for name in sorted(files):
                path = os.path.join(root, name)
                rel = os.path.relpath(path, directory).replace(os.sep, "/")
                info = tarfile.TarInfo(rel)
                info.size = os.path.getsize(path)
                info.mode = 0o755 if os.access(path, os.X_OK) or name.endswith((".sh", ".ps1", ".exe")) else 0o644
                info.mtime = 0
                with open(path, "rb") as f:
                    tar.addfile(info, f)
    out = io.BytesIO()
    with gzip.GzipFile(fileobj=out, mode="wb", mtime=0) as gz:
        gz.write(raw.getvalue())
    return out.getvalue(), hashlib.sha256(raw.getvalue()).hexdigest()

class Registry:
    def __init__(self, repo, config):
        self.host, self.path = repo.split("/", 1)
        auth = json.load(open(config))["auths"][self.host]
        self.basic = auth.get("auth") or base64.b64encode(f"{auth['username']}:{auth['password']}".encode()).decode()
        self.token = None

    def _token(self, challenge):
        params = dict(p.split("=", 1) for p in challenge[len("Bearer "):].replace('"', "").split(","))
        realm = params.pop("realm")
        params["scope"] = f"repository:{self.path}:pull,push"
        req = urllib.request.Request(realm + "?" + urllib.parse.urlencode(params),
                                     headers={"Authorization": "Basic " + self.basic})
        body = json.load(urllib.request.urlopen(req, timeout=30))
        self.token = body.get("token") or body.get("access_token")

    def call(self, method, url, data=None, headers=None, ok=(200, 201, 202)):
        if not url.startswith("http"):
            url = f"https://{self.host}/v2/{self.path}{url}"
        for attempt in range(2):
            h = dict(headers or {})
            if self.token:
                h["Authorization"] = "Bearer " + self.token
            req = urllib.request.Request(url, data=data, method=method, headers=h)
            try:
                resp = urllib.request.urlopen(req, timeout=300)
                return resp.status, resp.headers, resp.read()
            except urllib.error.HTTPError as e:
                if e.code == 401 and attempt == 0:
                    self._token(e.headers.get("WWW-Authenticate", ""))
                    continue
                if e.code in ok:
                    return e.code, e.headers, e.read()
                if method == "HEAD" and e.code == 404:
                    return 404, e.headers, b""
                raise SystemExit(f"{method} {url}: {e.code} {e.read()[:300]!r}")

    def blob(self, data):
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        if self.call("HEAD", f"/blobs/{digest}")[0] == 200:
            return digest
        _, headers, _ = self.call("POST", "/blobs/uploads/", data=b"")
        location = headers["Location"]
        if location.startswith("/"):
            location = f"https://{self.host}{location}"
        sep = "&" if "?" in location else "?"
        self.call("PUT", f"{location}{sep}digest={urllib.parse.quote(digest)}", data=data,
                  headers={"Content-Type": "application/octet-stream"})
        return digest

    def manifest(self, ref, body, media):
        """PUT a manifest under ref (a tag), or under its own digest when ref is None."""
        data = json.dumps(body, separators=(",", ":")).encode()
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        self.call("PUT", f"/manifests/{ref or digest}", data=data, headers={"Content-Type": media})
        return digest, len(data)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("tag"); ap.add_argument("linux"); ap.add_argument("windows")
    ap.add_argument("--repo", default="registry.example.com/artemis/artemis-sensor-host")
    ap.add_argument("--config", default=os.path.expanduser("~/Documents/Codex/2026-10-08/bro/work/registry-config.json"))
    ap.add_argument("--out", help="also write each layer here as artemis-sensor-<os>-<tag>.tar.gz")
    a = ap.parse_args()
    reg = Registry(a.repo, a.config)
    if a.tag.count("-") == 0 and reg.call("HEAD", f"/manifests/{a.tag}",
            headers={"Accept": "application/vnd.oci.image.index.v1+json"})[0] == 200:
        raise SystemExit(f"release {a.tag} already exists; bump the version")
    entries = []
    for os_name, directory in (("linux", a.linux), ("windows", a.windows)):
        data, diff_id = layer(directory)
        if a.out:
            with open(os.path.join(a.out, f"artemis-sensor-{os_name}-{a.tag}.tar.gz"), "wb") as f:
                f.write(data)
        layer_digest = reg.blob(data)
        config = json.dumps({"architecture": "amd64", "os": os_name,
                             "config": {"Labels": {"org.opencontainers.image.version": a.tag}},
                             "rootfs": {"type": "layers", "diff_ids": ["sha256:" + diff_id]}},
                            separators=(",", ":")).encode()
        config_digest = reg.blob(config)
        digest, size = reg.manifest(None, {
            "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config_digest, "size": len(config)},
            "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer_digest, "size": len(data)}],
        }, "application/vnd.oci.image.manifest.v1+json")
        entries.append({"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": digest, "size": size,
                        "platform": {"architecture": "amd64", "os": os_name}})
        print(f"{os_name}: layer {layer_digest} ({len(data)} bytes)")
    digest, _ = reg.manifest(a.tag, {"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
                                     "manifests": entries}, "application/vnd.oci.image.index.v1+json")
    print(f"{a.repo}:{a.tag}@{digest}")

if __name__ == "__main__":
    main()
