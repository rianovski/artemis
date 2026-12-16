# ADR 0007: Bounded Zstandard checkpoints and v1 migration

Date: 2026-11-04. Status: implemented; validation is recorded in Phase 3 progress.

## Measured choice

The [five-process codec experiment](../../benchmarks/results/phase3-codecs-linux-arm64-20261104/README.md)
compares raw, safe LZ4 block encoding and Zstandard level 3 on actual metrics
application checkpoint payloads. Zstandard used 10.94%/4.58%/38.38% of raw bytes
for the counter/gauge/arbitrary-f64 corpora; LZ4 used 32.26%/42.05%/63.48% and
decoded faster. The raw timings, checksums, hardware/container/compiler manifest
and frozen source are preserved. These synthetic payload measurements do not
replace service storage/amplification/recovery/load comparisons.

Select `zstd 0.14.3` with default optional features disabled, level 3, for immutable
metrics checkpoints. `zstd-sys 2.1.2+zstd.1.5.7` provides the native codec. Keep
the WAL uncompressed so this experiment does not change per-request fsync or
acknowledgement semantics. Keep a raw segment when compression plus the larger
header would not reduce the file size. LZ4 remains a measured alternative in the
benchmark harness, not an untested production codec switch.

Generic Journal callers default to raw writes; `artemis-metrics` defaults
`limits.snapshot_compression = "zstd"`. It can be set to `"none"`. Every current
reader accepts both formats regardless of the configured write preference.

## Format and crash contract

WAL and application protobuf versions remain 1. Manifest readers accept versions
1 and 2. Version 1 segment references retain `filename`, `partition`, and decoded
`payload_bytes`; version 2 can add `encoded_bytes` for a compressed segment.
Raw fallback segments keep `ARTSEG01` and the original 48-byte header.

Compressed `ARTSEG02` has the following 56-byte little-endian header:

| Offset | Bytes | Meaning |
| --- | ---: | --- |
| 0 | 8 | Magic |
| 8 | 16 | Database ID |
| 24 | 8 | Covered WAL sequence |
| 32 | 8 | Signed time partition |
| 40 | 4 | Decoded payload length |
| 44 | 4 | Encoded payload length |
| 48 | 1 | Codec ID 1, Zstandard |
| 49 | 3 | Reserved, must be zero |
| 52 | 4 | CRC32 over header bytes 0..52 and encoded payload |

Payload begins at offset 56. Both lengths must agree with the manifest; decoded
length is checked against the configured segment budget before reading/allocating.
Compressed references must actually save bytes including the eight extra header
bytes. File reads are bounded, CRC is verified before decompression, decoder
window is capped at 8 MiB, and output is read through a decoded-length-plus-one
limit and must have the exact declared size. Unknown codec/flags, oversized window,
bad lengths, truncated/invalid frames or checksum failures fail startup; complete
corruption is never repaired by discarding acknowledged state.

Publication order remains segment write/fsync/rename, atomic manifest publication,
then covered-WAL replacement and orphan cleanup. Any uncertain checkpoint failure
poisons that writer until reopen. Recovery handles a v2 manifest beside the old
WAL without replaying covered batches twice.

## Migration and rollback boundary

The new reader opens existing raw v1 databases. A subsequent metrics checkpoint
publishes manifest v2 and compressed/raw blocks while preserving sequence, typed
values, precise timestamps, tenant indexes and retention floor. The writer never
rewrites the old files in place before publishing the replacement manifest.

Old binaries that only understand manifest v1 must fail closed on v2. Setting
compression to none with a new reader is not a downgrade protocol. Do not point an
older binary at a migrated volume; use a verified pre-upgrade backup and the
Phase 8 restore/rollback procedure once that gate is implemented.

Tests cover raw-to-v2 application-record migration, new-reader/raw-write preference,
old-WAL rotation, raw fallback, exact values and checksums, valid-outer-CRC
decoded-length/window attacks, unknown codec/flags, truncation and size budgets.
Process/container crash, ENOSPC and real-client checks must also remain green
after format changes; unit tests alone are insufficient for the Phase 3 gate.

## Benchmark harness review, 2026-11-17

The baseline technology proposal names Criterion and custom load generators,
while allowing evaluated alternatives. The implemented codec example uses a
custom `Instant`/`black_box` loop over actual checkpoint payloads, round-trip
checks before timing, raw per-trial output and five independent processes.
The service harnesses also need process/container, recovery and upstream-binary
observations. Keep these existing measured harnesses rather than add Criterion
solely to satisfy a dependency name. Criterion remains an option for future
focused statistical microbenchmarks; it is not currently a workspace dependency.
The present reports expose repetitions and raw timings without claiming
Criterion confidence estimates or significance tests.
