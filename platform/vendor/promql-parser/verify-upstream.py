#!/usr/bin/env python3
"""Check the locked upstream archive and the narrow maintained patch footprint."""
import argparse
import hashlib
from pathlib import Path
import tarfile

parser = argparse.ArgumentParser()
parser.add_argument("--archive", type=Path, required=True)
args = parser.parse_args()
expected = "66a8af6f5cd47af26d5447890e5e18ff5531e9daaf9c93ca2e9226d8f0a784c0"
if hashlib.sha256(args.archive.read_bytes()).hexdigest() != expected:
    raise SystemExit("Upstream archive checksum mismatch")
root = Path(__file__).resolve().parent
allowed = {"Cargo.toml", "src/parser/ast.rs"}
changed = set()
checksums = []
with tarfile.open(args.archive) as archive:
    for entry in archive.getmembers():
        if not entry.isfile():
            continue
        path = Path(entry.name).relative_to("promql-parser-0.11.1")
        if ".." in path.parts:
            raise SystemExit("Unexpected archive path")
        original = archive.extractfile(entry).read()
        checksums.append(f"{hashlib.sha256(original).hexdigest()}  {path}")
        if (root / path).read_bytes() != original:
            changed.add(str(path))
if changed != allowed:
    raise SystemExit(f"Unexpected modified upstream files: {sorted(changed)}")
if (root / "UPSTREAM-SHA256SUMS").read_text() != "\n".join(checksums) + "\n":
    raise SystemExit("Upstream file checksum manifest mismatch")
print(f"Verified {len(checksums)} published files; only {', '.join(sorted(changed))} modified")
