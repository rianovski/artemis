#!/usr/bin/env python3
"""Emit environment facts, leaving unobservable host attributes explicitly unknown."""

import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess


def command(*args):
    try:
        result = subprocess.run(args, capture_output=True, text=True, timeout=10)
        return result.stdout.strip() if result.returncode == 0 else None
    except (OSError, subprocess.TimeoutExpired):
        return None


def memory_bytes():
    if platform.system() == "Darwin":
        value = command("sysctl", "-n", "hw.memsize")
        return int(value) if value else None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) * 1024
    except OSError:
        pass
    return None


def cpu_model():
    if platform.system() == "Darwin":
        return command("sysctl", "-n", "machdep.cpu.brand_string")
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith(("model name", "Hardware")):
                return line.partition(":")[2].strip()
    except OSError:
        pass
    return None


def main():
    root = Path(__file__).resolve().parent.parent
    lock = root / "Cargo.lock"
    disk = shutil.disk_usage(root)
    print(json.dumps({
        "schema_version": 1,
        "captured_at_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "project": "artemis",
        "kind": "environment_metadata_only",
        "system": platform.system(),
        "kernel": platform.release(),
        "architecture": platform.machine(),
        "cpu_model": cpu_model(),
        "logical_cpus_visible": os.cpu_count(),
        "memory_bytes_visible": memory_bytes(),
        "storage_device_type": None,
        "filesystem_capacity_bytes": disk.total,
        "rustc": command("rustc", "-Vv"),
        "cargo": command("cargo", "-V"),
        "git_commit": command("git", "-C", str(root), "rev-parse", "HEAD"),
        "cargo_lock_sha256": hashlib.sha256(lock.read_bytes()).hexdigest() if lock.exists() else None,
        "container_cpu_quota": None,
        "container_memory_limit_bytes": None,
        "workload": None,
        "measurements": None,
        "notes": "Visible CPU/memory may describe the host, not cgroup limits. Record quotas, physical storage, and host details in the run manifest.",
    }, indent=2))


if __name__ == "__main__":
    main()
