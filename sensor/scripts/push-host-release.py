#!/usr/bin/env python3
"""Pushes a host release: one OCI image index with a linux/amd64 and a
windows/amd64 image, each a single layer holding that platform's package
directory (binary + installer). Artemis Insight offers the newest release tag
to enrolled hosts; the agent downloads its platform's layer, checks the
digest and takes its binary from it. The same layer is the package an
administrator downloads from Manage Observability.

  push-host-release.py TAG LINUX_DIR WINDOWS_DIR [--config registry-config.json]
                       [--repo ghcr.io/rianovski/artemis-sensor-host] [--out DIR]
  push-host-release.py TAG --image DIR --entrypoint JSON [--cmd JSON] [--sign-image]
                       --repo REPOSITORY
  push-host-release.py TAG --sign-image [--repo ghcr.io/rianovski/artemis-sensor]
  push-host-release.py TAG --check-key

Releases are signed once crates/release/keys.txt holds a public key: the
signatures go to the tag TAG.sig, as annotations of an empty image. The private
key is the file $ARTEMIS_RELEASE_KEY, ~/.config/artemis/release-key by
default. --sign-image signs a cluster image already pushed; --check-key only
checks that signing would work, before anything is built or pushed.

--image pushes DIR as a one-layer linux/amd64 image FROM scratch, run as user
65532, without Docker. With --sign-image its signature goes first.

The registry login is --config (a Docker config.json with a plain login), or
for ghcr.io without one, the GitHub login of `gh`, which needs the
write:packages permission: gh auth refresh -h github.com -s write:packages
"""
import argparse, base64, gzip, hashlib, io, json, os, re, subprocess, sys, tarfile, urllib.error, urllib.parse, urllib.request

INDEX = "application/vnd.oci.image.index.v1+json"
IMAGE = "application/vnd.oci.image.manifest.v1+json"
SENSOR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

def signing():
    """Whether this tree's agents ask for signatures."""
    with open(os.path.join(SENSOR, "crates/release/keys.txt")) as f:
        return any(line.split("#")[0].strip() for line in f)

def signature(kind, tag, digest):
    key = os.environ.get("ARTEMIS_RELEASE_KEY") or os.path.expanduser("~/.config/artemis/release-key")
    out = subprocess.run(["cargo", "run", "-q", "-p", "artemis-release", "--", "sign", key, kind, tag, digest],
                         cwd=SENSOR, stdout=subprocess.PIPE, text=True)
    if out.returncode:
        raise SystemExit(f"could not sign {kind} {tag}")
    return out.stdout.strip()

def push_signatures(reg, tag, digests):
    """Signs each kind's digest and publishes them under TAG.sig."""
    if not signing():
        print("not signed: crates/release/keys.txt holds no key")
        return
    signatures = {f"artemis.signature.{kind}": signature(kind, tag, digest) for kind, digest in digests.items()}
    empty = {"mediaType": "application/vnd.oci.empty.v1+json", "digest": reg.blob(b"{}"), "size": 2}
    reg.manifest(tag + ".sig", {"schemaVersion": 2, "mediaType": IMAGE,
                                "artifactType": "application/vnd.artemis.signature.v1",
                                "config": empty, "layers": [empty], "annotations": signatures}, IMAGE)
    print(f"signed {', '.join(digests)}: {tag}.sig")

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
        if config:
            auth = json.load(open(config))["auths"][self.host]
        elif self.host == "ghcr.io":
            out = subprocess.run(["gh", "auth", "token", "-h", "github.com"], stdout=subprocess.PIPE, text=True)
            if out.returncode:
                raise SystemExit("no registry login: pass --config or sign in with gh")
            auth = {"username": self.path.split("/")[0], "password": out.stdout.strip()}
        else:
            raise SystemExit(f"no login for {self.host}: pass --config")
        self.basic = auth.get("auth") or base64.b64encode(f"{auth['username']}:{auth['password']}".encode()).decode()
        self.token = None

    def _token(self, challenge):
        params = dict(re.findall(r'(\w+)="([^"]*)"', challenge))
        realm = params.pop("realm", "")
        if not realm.startswith("https://"):
            raise SystemExit(f"{self.host} asks for an unknown login: {challenge!r}")
        params["scope"] = f"repository:{self.path}:pull,push"
        req = urllib.request.Request(realm + "?" + urllib.parse.urlencode(params),
                                     headers={"Authorization": "Basic " + self.basic})
        try:
            body = json.load(urllib.request.urlopen(req, timeout=30))
        except urllib.error.HTTPError as e:
            raise SystemExit(f"{self.host} refused the login for {self.path}: {e.code} {e.read()[:300]!r}")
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

def push_image(reg, tag, directory, entrypoint, cmd):
    """Uploads one linux/amd64 image FROM scratch; returns its manifest, not pushed yet."""
    data, diff_id = layer(directory)
    config = json.dumps({"architecture": "amd64", "os": "linux",
                         "config": {"User": "65532:65532", "Entrypoint": entrypoint, "Cmd": cmd,
                                    "StopSignal": "SIGTERM",
                                    "Labels": {"org.opencontainers.image.version": tag}},
                         "rootfs": {"type": "layers", "diff_ids": ["sha256:" + diff_id]}},
                        separators=(",", ":")).encode()
    return {"schemaVersion": 2, "mediaType": IMAGE,
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": reg.blob(config), "size": len(config)},
            "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": reg.blob(data), "size": len(data)}]}

def exists(reg, tag):
    """A release tag is never pushed twice; test tags (with a -) are."""
    return "-" not in tag and reg.call("HEAD", f"/manifests/{tag}", headers={"Accept": f"{INDEX}, {IMAGE}"})[0] == 200

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("tag"); ap.add_argument("linux", nargs="?"); ap.add_argument("windows", nargs="?")
    ap.add_argument("--repo")
    ap.add_argument("--sign-image", action="store_true")
    ap.add_argument("--check-key", action="store_true")
    ap.add_argument("--image", metavar="DIR"); ap.add_argument("--entrypoint", type=json.loads)
    ap.add_argument("--cmd", type=json.loads, default=[])
    ap.add_argument("--config", default=os.environ.get("REGISTRY_CONFIG"))
    ap.add_argument("--out", help="also write each layer here as artemis-sensor-<os>-<tag>.tar.gz")
    a = ap.parse_args()
    if a.check_key:
        if signing():
            signature("image", a.tag, "0" * 64)
        return
    a.repo = a.repo or "ghcr.io/rianovski/artemis-sensor" + ("" if a.sign_image else "-host")
    reg = Registry(a.repo, a.config)
    if a.image:
        if exists(reg, a.tag):
            raise SystemExit(f"release {a.repo}:{a.tag} already exists; bump the version")
        body = push_image(reg, a.tag, a.image, a.entrypoint, a.cmd)
        digest, _ = reg.manifest(None, body, IMAGE)
        if a.sign_image:
            push_signatures(reg, a.tag, {"image": digest})
        reg.manifest(a.tag, body, IMAGE)
        print(f"{a.repo}:{a.tag}@{digest}")
        return
    if a.sign_image:
        _, headers, _ = reg.call("GET", f"/manifests/{a.tag}", headers={"Accept": ", ".join(
            [INDEX, IMAGE, "application/vnd.docker.distribution.manifest.v2+json"])})
        push_signatures(reg, a.tag, {"image": headers["Docker-Content-Digest"]})
        return
    if not a.windows:
        ap.error("LINUX_DIR and WINDOWS_DIR are required")
    if exists(reg, a.tag):
        raise SystemExit(f"release {a.tag} already exists; bump the version")
    entries, layers = [], {}
    for os_name, directory in (("linux", a.linux), ("windows", a.windows)):
        data, diff_id = layer(directory)
        if a.out:
            with open(os.path.join(a.out, f"artemis-sensor-{os_name}-{a.tag}.tar.gz"), "wb") as f:
                f.write(data)
        layers[os_name] = layer_digest = reg.blob(data)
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
    # Before the release itself: hosts take it as soon as its tag exists.
    push_signatures(reg, a.tag, layers)
    digest, _ = reg.manifest(a.tag, {"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json",
                                     "manifests": entries}, "application/vnd.oci.image.index.v1+json")
    print(f"{a.repo}:{a.tag}@{digest}")

if __name__ == "__main__":
    main()
