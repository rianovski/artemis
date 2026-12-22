#!/usr/bin/env python3
"""Create, verify or restore an offline Artemis journal backup, or verify
and restore an online snapshot a running store made (`POST /snapshots` on its
admin port, kept under `<data_dir>/snapshots/<name>`)."""

import argparse
from contextlib import contextmanager, suppress
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile

KINDS = ("logs", "metrics", "profiles", "traces")
FORMAT = "artemis-storage-backup-v1"
INDEX = "backup.json"
MANIFEST = "manifest.json"
WAL = "wal.log"
LOCK = "LOCK"
JSON_LIMIT = 4 << 20
WAL_LIMIT = 256 << 20
SEGMENT_LIMIT = 129 << 20
MAX_SEGMENTS = 16_384
CHUNK = 1 << 20
# Data outside the journal: sealed log and trace blocks, and the metrics TSDB.
TREES = ("blocks", "tsdb")
SNAPSHOT_FORMAT = 1
SNAPSHOT_MANIFEST = "snapshot.json"
SNAPSHOT_FILES = 1_000_000


class InvalidBackup(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise InvalidBackup(message)


@contextmanager
def directory(path, private=True):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        if private:
            require(os.fstat(descriptor).st_mode & 0o077 == 0, "data and backup directories must be private")
        yield descriptor
    finally:
        os.close(descriptor)


@contextmanager
def regular(root, name):
    descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=root)
    with os.fdopen(descriptor, "rb") as source:
        require(stat.S_ISREG(os.fstat(source.fileno()).st_mode), f"expected regular file {name}")
        yield source


def unique_json_keys(pairs):
    output = {}
    for key, value in pairs:
        require(key not in output, "duplicate JSON field")
        output[key] = value
    return output


def read_json(root, name):
    with regular(root, name) as source:
        contents = source.read(JSON_LIMIT + 1)
    require(len(contents) <= JSON_LIMIT, f"{name} exceeds JSON limit")
    value = json.loads(contents, object_pairs_hook=unique_json_keys)
    require(isinstance(value, dict), f"{name} must contain an object")
    return value, contents


def unsigned(value, bits):
    return type(value) is int and 0 <= value < (1 << bits)


def journal(root):
    manifest, contents = read_json(root, MANIFEST)
    version = manifest.get("version")
    kind = manifest.get("kind")
    database = manifest.get("database_id")
    generation = manifest.get("generation")
    through = manifest.get("through_sequence")
    segments = manifest.get("segments")
    require(type(version) is int and version in (1, 2) and kind in KINDS, "unsupported journal format or kind")
    require(unsigned(database, 128) and database != 0 and unsigned(generation, 64) and unsigned(through, 64),
            "invalid journal identity or generation")
    require(isinstance(segments, list) and len(segments) <= MAX_SEGMENTS, "invalid journal segment list")
    sizes = {MANIFEST: len(contents)}
    with regular(root, WAL) as source:
        header = source.read(32)
        size = os.fstat(source.fileno()).st_size
    require(len(header) == 32 and header[:8] == b"ARTWAL01"
            and int.from_bytes(header[8:24], "little") == database
            and int.from_bytes(header[24:32], "little") <= through
            and 32 <= size <= WAL_LIMIT, "WAL header or size differs from journal")
    sizes[WAL] = size
    for position, segment in enumerate(segments):
        expected = f"segment-{generation:020}-{position:06}.seg"
        require(isinstance(segment, dict) and segment.get("filename") == expected, "invalid journal segment name")
        payload = segment.get("payload_bytes")
        encoded = segment.get("encoded_bytes")
        require(unsigned(payload, 64) and payload <= 128 << 20, "invalid segment payload size")
        if encoded is None:
            sizes[expected] = 48 + payload
        else:
            require(version == 2 and unsigned(encoded, 64) and encoded <= SEGMENT_LIMIT - 56,
                    "invalid segment encoding size")
            sizes[expected] = 56 + encoded
        with regular(root, expected) as source:
            if source.read(8) == b"ARTSEAL1":  # encryption at rest: a header, and a tag for each 4 KiB
                sizes[expected] += 32 + 16 * -(-sizes[expected] // 4096)
    identity = {"kind": kind, "database_id": str(database), "generation": generation, "through_sequence": through}
    return identity, sizes


@contextmanager
def new_file(root, name):
    descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=root)
    with os.fdopen(descriptor, "wb") as output:
        yield output
        output.flush()
        os.fsync(output.fileno())


def checksum(source, expected, output=None):
    digest = hashlib.sha256()
    size = 0
    require(os.fstat(source.fileno()).st_size == expected, "journal file size differs")
    while block := source.read(CHUNK):
        size += len(block)
        require(size <= expected, "journal file grew during read")
        digest.update(block)
        if output is not None:
            output.write(block)
    require(size == expected, "journal file shrank during read")
    return digest.hexdigest()


def copy_or_verify(source, sizes, output=None, expected=None):
    digests = {}
    for name, size in sizes.items():
        with regular(source, name) as input_file:
            if output is None:
                digest = checksum(input_file, size)
            else:
                with new_file(output, name) as output_file:
                    digest = checksum(input_file, size, output_file)
        digests[name] = {"bytes": size, "sha256": digest}
        if expected is not None:
            require(digests[name] == expected[name], f"checksum differs for {name}")
    return digests


@contextmanager
def staging(source, destination):
    parent = destination.parent.resolve(strict=True)
    destination = parent / destination.name
    require(not destination.exists() and not destination.is_symlink(), "destination already exists")
    require(not destination.is_relative_to(source) and not source.is_relative_to(destination),
            "source and destination overlap")
    with tempfile.TemporaryDirectory(prefix=".artemis-backup-", dir=parent) as temporary:
        stage = Path(temporary)
        with directory(stage) as target:
            yield target
            os.fsync(target)
        destination.mkdir(mode=0o700)
        try:
            stage.rename(destination)
        except OSError:
            with suppress(OSError):
                destination.rmdir()
            raise
        with directory(parent, private=False) as parent_fd:
            os.fsync(parent_fd)


def tree_files(source):
    """Sizes of the files under `blocks/` and `tsdb/`, relative to `source`,
    leaving out locks and the temporary files of a write that never
    finished (the store deletes those on open)."""
    sizes = {}
    for tree in TREES:
        top = source / tree
        if not os.path.lexists(top):
            continue
        require(not os.path.islink(top) and os.path.isdir(top), f"{tree} must be a directory")
        for current, directories, files in os.walk(top, followlinks=False):
            for name in list(directories):
                path = os.path.join(current, name)
                require(not os.path.islink(path), f"unexpected link {name}")
                if name.endswith(".tmp"):
                    directories.remove(name)
            for name in files:
                path = os.path.join(current, name)
                mode = os.lstat(path).st_mode
                require(stat.S_ISREG(mode), f"unexpected entry {name}")
                if name == LOCK or name.endswith(".tmp"):
                    continue
                sizes[os.path.relpath(path, source)] = os.lstat(path).st_size
                require(len(sizes) <= SNAPSHOT_FILES, "too many block files")
    return sizes


def backup(source, destination):
    with directory(source) as root, regular(root, LOCK) as lock:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise InvalidBackup("journal is locked by a running process") from error
        identity, sizes = journal(root)
        trees = tree_files(source)
        with staging(source.resolve(), destination) as target:
            files = copy_or_verify(root, sizes, output=target)
            for path, size in trees.items():
                files[path] = {"bytes": size, "sha256": snapshot_entry(source, path, size, None, output=target)}
            with new_file(target, INDEX) as output:
                output.write(json.dumps({"format": FORMAT, **identity, "files": files}, sort_keys=True).encode())
        return {**identity, "files": len(files)}


def verify(source, kind, destination=None):
    with directory(source) as root:
        index, _ = read_json(root, INDEX)
        identity, sizes = journal(root)
        files = index.get("files")
        require(index.get("format") == FORMAT and all(index.get(key) == value for key, value in identity.items()),
                "backup index identity differs from journal")
        require(kind is None or kind == identity["kind"], "requested journal kind differs from backup")
        trees = tree_files(source)
        require(isinstance(files, dict) and files.keys() == sizes.keys() | trees.keys(),
                "backup file list differs from journal")
        require(set(os.listdir(root)) == set(sizes) | {INDEX} | {path.split("/")[0] for path in trees},
                "unexpected files in backup")
        for name, size in sizes.items():
            entry = files[name]
            require(isinstance(entry, dict) and entry.get("bytes") == size
                    and isinstance(entry.get("sha256"), str)
                    and re.fullmatch(r"[0-9a-f]{64}", entry["sha256"]), f"invalid checksum entry for {name}")
        for path, size in trees.items():
            entry = files[path]
            require(isinstance(entry, dict) and entry.get("bytes") == size
                    and isinstance(entry.get("sha256"), str)
                    and re.fullmatch(r"[0-9a-f]{64}", entry["sha256"]), f"invalid checksum entry for {path}")
        journal_files = {name: files[name] for name in sizes}
        if destination is None:
            copy_or_verify(root, sizes, expected=journal_files)
            for path, size in trees.items():
                snapshot_entry(source, path, size, files[path]["sha256"])
        else:
            with staging(source.resolve(), destination) as target:
                copy_or_verify(root, sizes, output=target, expected=journal_files)
                for path, size in trees.items():
                    snapshot_entry(source, path, size, files[path]["sha256"], output=target)
        return {**identity, "files": len(files)}


def snapshot_paths(source):
    """Every regular file under a snapshot, relative, refusing links and
    anything but files and directories."""
    found = set()
    for top, directories, files in os.walk(source, followlinks=False):
        for name in directories + files:
            mode = os.lstat(os.path.join(top, name)).st_mode
            require(stat.S_ISDIR(mode) or stat.S_ISREG(mode), f"unexpected entry {name} in snapshot")
        for name in files:
            found.add(os.path.relpath(os.path.join(top, name), source))
            require(len(found) <= SNAPSHOT_FILES, "too many files in snapshot")
    return found


def safe_relative(path):
    parts = path.split("/") if isinstance(path, str) else []
    return (bool(parts) and not path.startswith("/")
            and all(part not in ("", ".", "..") and "\0" not in part for part in parts)
            and parts[-1] != SNAPSHOT_MANIFEST)


def snapshot_entry(source, path, size, expected, output=None):
    descriptor = os.open(source / path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as input_file:
        require(stat.S_ISREG(os.fstat(input_file.fileno()).st_mode), f"expected regular file {path}")
        if output is None:
            digest = checksum(input_file, size)
        else:
            parent = output
            for part in path.split("/")[:-1]:
                with suppress(FileExistsError):
                    os.mkdir(part, 0o700, dir_fd=parent)
                child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
                if parent != output:
                    os.close(parent)
                parent = child
            try:
                with new_file(parent, path.split("/")[-1]) as output_file:
                    digest = checksum(input_file, size, output_file)
            finally:
                if parent != output:
                    os.close(parent)
    require(expected is None or digest == expected, f"checksum differs for {path}")
    return digest


def snapshot_verify(source, kind, destination=None):
    """Checks a snapshot against its `snapshot.json` (every file listed,
    nothing else present, sizes and SHA-256 equal) and, with a destination,
    copies it there as a data directory the store opens: private, without
    `snapshot.json`."""
    with directory(source, private=False) as root:
        manifest, _ = read_json(root, SNAPSHOT_MANIFEST)
    files = manifest.get("files")
    require(manifest.get("version") == SNAPSHOT_FORMAT and manifest.get("kind") in KINDS,
            "unsupported snapshot format or kind")
    require(kind is None or kind == manifest["kind"], "requested kind differs from snapshot")
    require(isinstance(files, list) and len(files) <= SNAPSHOT_FILES, "invalid snapshot file list")
    listed = {}
    for entry in files:
        require(isinstance(entry, dict) and safe_relative(entry.get("path"))
                and unsigned(entry.get("bytes"), 64)
                and isinstance(entry.get("sha256"), str)
                and re.fullmatch(r"[0-9a-f]{64}", entry["sha256"]), "invalid snapshot file entry")
        require(entry["path"] not in listed, f"{entry['path']} listed twice")
        listed[entry["path"]] = (entry["bytes"], entry["sha256"])
    require(snapshot_paths(source) == set(listed) | {SNAPSHOT_MANIFEST}, "snapshot files differ from snapshot.json")
    if destination is None:
        for path, (size, digest) in listed.items():
            snapshot_entry(source, path, size, digest)
    else:
        with staging(source.resolve(), destination) as target:
            for path, (size, digest) in listed.items():
                snapshot_entry(source, path, size, digest, output=target)
    return {"kind": manifest["kind"], "name": manifest.get("name"), "files": len(listed),
            "bytes": sum(size for size, _ in listed.values())}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for command in ("backup", "verify", "restore", "snapshot-verify", "snapshot-restore"):
        action = commands.add_parser(command)
        action.add_argument("source", type=Path)
        if command not in ("verify", "snapshot-verify"):
            action.add_argument("destination", type=Path)
        if command != "backup":
            action.add_argument("--kind", choices=KINDS)
    args = parser.parse_args()
    try:
        if args.command == "backup":
            result = backup(args.source, args.destination)
        elif args.command.startswith("snapshot-"):
            result = snapshot_verify(args.source, args.kind, getattr(args, "destination", None))
        else:
            result = verify(args.source, args.kind, getattr(args, "destination", None))
    except (OSError, ValueError) as error:
        print(f"artemis backup: {error}", file=sys.stderr)
        return 1
    print(json.dumps({"operation": args.command, **result}, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
