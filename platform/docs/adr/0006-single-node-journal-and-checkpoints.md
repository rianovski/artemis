# ADR 0006: Fsynced journal and atomic partition checkpoints

Date: 2026-11-04. Status: journal primitive implemented; metrics service integration
and full Phase 3 validation are still in progress.

## Decision and acknowledgement boundary

Use a custom Rust `artemis-storage` journal shared by future single-node backends.
It stores versioned opaque application records rather than inventing a telemetry
transport. A successful append requires writing the complete frame and `sync_all`
before the application mutates its visible index or acknowledges the request.
Applications validate all records and capacity/conflicts before that append.

The data directory must be private (0700 on Unix). Newly created directories/files
use 0700/0600; an existing permissive directory is rejected without silently
changing its permissions. An OS-backed exclusive lock file prevents concurrent
writers. A random non-secret database identity binds WAL and segment files to the
manifest, preventing accidental replay of another database's WAL.

## WAL format and recovery

The 32-byte header contains `ARTWAL01`, a 128-bit database ID and base sequence.
Each frame has sequence u64, payload length u32, header CRC32 and payload CRC32,
followed by the application bytes. The independent header checksum prevents a
corrupt length from being mistaken for an incomplete payload. Record length and
total WAL size are bounded. Writes/fsync failures poison the writer until reopen,
because commit status may be uncertain.

Startup verifies format, database identity, sequences, checksums and configured
limits. It truncates only incomplete final headers or payloads with otherwise valid
headers. A complete corrupt record causes startup failure; it is never silently
skipped. Missing WAL, wrong service kind, invalid snapshot/manifest and application
decode failure also fail closed. A post-fsync pre-response crash can replay a
request the caller never saw acknowledged; applications need idempotent retries.

## Immutable partition snapshots

The application supplies complete live-state blocks grouped by time partition.
Segments contain `ARTSEG01`, database ID, covered sequence, partition, payload size
and checksum. Generation-based filenames are internal and validated. This first
format is uncompressed; Zstandard/LZ4 will be evaluated on real metrics records
before selecting and versioning a compressed segment format.

Publication order:

1. Write/fsync each new segment, rename it, fsync the directory.
2. Write/fsync the complete new manifest, atomically rename it, fsync the directory.
3. Atomically replace/fsync the WAL with a new header at the covered sequence.
4. Remove only unreferenced, strictly named internal segment/temp files and fsync
   the directory. Unrelated files are not deleted.

If a crash leaves a new manifest with the old WAL, replay loads the snapshot and
only later WAL sequences, then atomically rebases the WAL before new appends. Repeated
checkpoints without writes still use new generations, allowing retention compaction
without overwriting files referenced by the previous manifest.

Snapshots must represent complete application state through the supplied journal
sequence. The storage layer does not guess domain semantics; backend tests must
verify reconstruction, retention, indexes and acknowledgements end to end.

## Limits, dependencies and evidence

Default record/segment payload cap 8 MiB, WAL cap 64 MiB (absolute configurable
maximum 256 MiB), manifest read cap 4 MiB and at most 16384 snapshot segments.
CRC32fast is an existing MIT OR Apache-2.0 dependency used explicitly for corruption
detection, not adversarial authentication. Serde JSON is used only for a bounded
internal manifest. File locking is from stable Rust, avoiding an additional FFI
dependency. No unsafe code is introduced.

Eleven native storage tests cover exclusive writer locking, ordered replay,
incomplete unacknowledged tails, complete header/payload corruption, snapshot+delta
replay, interrupted manifest/WAL rotation, orphan cleanup, private directory policy,
missing/wrong database data, application rejection, WAL capacity, and arbitrary
committed byte payloads through reopen/checkpoint. These are storage-protocol and
fault-fixture tests, not yet the required HTTP SIGKILL or real disk-full service
tests. They do not prove physical power-loss behavior of a VM/host/storage device.

References: [Rust file locking](https://doc.rust-lang.org/std/fs/struct.File.html),
[Prometheus remote-write 1.0](https://prometheus.io/docs/specs/prw/remote_write_spec/).
