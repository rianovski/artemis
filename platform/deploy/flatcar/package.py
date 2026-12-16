#!/usr/bin/env python3
"""Package one exported Linux bundle and its Flatcar service files."""

import argparse
import gzip
import hashlib
import io
from pathlib import Path
import tarfile


ROOT = Path(__file__).resolve().parents[2]
SERVICES = ("agent", "gateway", "metrics", "traces", "logs", "profiles")
STATEFUL = set(SERVICES[2:])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()

    files = {
        name: (args.bundle / name).read_bytes()
        for name in (
            "target.txt", "rustc.txt", "cargo.txt", "Cargo.lock.sha256",
            "lib/artemis/cpu.bpf.o", "licenses/ARTEMIS", "licenses/ARTEMIS-CPU-BPF",
            *(f"bin/artemis-{service}" for service in (*SERVICES, "profiler")),
        )
    }
    for probe in ("offcpu", "process", "tcp", "network-io", "dns"):
        name = f"lib/artemis/{probe}.bpf.o"
        if (args.bundle / name).is_file():
            files[name] = (args.bundle / name).read_bytes()
            license_name = f"licenses/ARTEMIS-{probe.upper()}-BPF"
            files[license_name] = (args.bundle / license_name).read_bytes()
    for name in ("artemis@.service", "artemis-container@.service", "gateway-tls.conf",
                 "agent-tls.conf", "agent-journal.conf", "agent-profiler.conf",
                 "artemis-profile-cpu.socket", "artemis-profile-cpu@.service",
                 "profile-capture.sh"):
        files[f"systemd/{name}"] = (ROOT / "deploy/flatcar" / name).read_bytes()
    for mode in ("process", "tcp_connect", "network_io", "dns"):
        for suffix in (".socket", "@.service"):
            template = ROOT / "deploy/flatcar" / f"artemis-ebpf{suffix}.in"
            files[f"systemd/artemis-ebpf-{mode}{suffix}"] = (
                template.read_text().replace("MODE", mode).encode()
            )
    for service in SERVICES:
        suffix = "" if service == "agent" else ".example"
        config = (ROOT / f"configs/{service}{suffix}.toml").read_text()
        if service in STATEFUL:
            config = config.replace(f'data_dir = "data/{service}"', 'data_dir = "data"')
        files[f"configs/{service}.toml"] = config.encode()
    files["configs/agent.profiles.toml"] = (ROOT / "configs/agent.profiles.toml").read_bytes()
    files["SHA256SUMS"] = "".join(
        f"{hashlib.sha256(data).hexdigest()}  {name}\n"
        for name, data in sorted(files.items())
    ).encode()

    with args.archive.open("xb") as output, gzip.GzipFile(fileobj=output, filename="", mode="wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as archive:
            for name, data in sorted(files.items()):
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                entry.mode = 0o755 if name.startswith("bin/") else 0o644
                archive.addfile(entry, io.BytesIO(data))

    with args.archive.open("rb") as archive:
        digest = hashlib.file_digest(archive, "sha256").hexdigest()
    print(f"{digest}  {args.archive}")


if __name__ == "__main__":
    main()
