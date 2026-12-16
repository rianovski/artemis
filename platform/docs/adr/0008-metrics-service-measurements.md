# ADR 0008: Durable-epoch service measurements and optional allocation profiling

Date: 2026-11-05. Status: implemented harness; measurements require completed raw runs.

## Completion boundary

Artemis remote-write HTTP 204 follows WAL fsync. VictoriaMetrics v1.155.0 normally
acknowledges buffered ingestion. Comparing those HTTP response times as equivalent
durable throughput would change the delivery contract. This harness sends the same
four remote-write requests to each receiver, then requires a VictoriaMetrics
`/snapshot/create` response before declaring the epoch complete. Artemis already
syncs each request. Snapshot deletion is outside the epoch latency and inside the
ingestion phase's CPU, I/O and elapsed-time accounting.

The pinned upstream implementation flushes pending rows and in-memory parts to
files before creating the snapshot. The relevant primary sources are
[storage snapshot](https://github.com/VictoriaMetrics/VictoriaMetrics/blob/v1.155.0/lib/storage/storage.go),
[table snapshot](https://github.com/VictoriaMetrics/VictoriaMetrics/blob/v1.155.0/lib/storage/table.go),
and [partition flush/snapshot](https://github.com/VictoriaMetrics/VictoriaMetrics/blob/v1.155.0/lib/storage/partition.go).
`force_flush` alone is not used as the durability fence. This is a deliberately
disclosed logical epoch comparison; the two storage architectures and per-request
guarantees remain different. SIGKILL recovery verifies acknowledged data; it does
not prove physical power-loss behavior.

Both receivers use native authentication, one tenant, one-day retention, native
compression, disabled query caches, two CPU quotas, 1 GiB memory and the same
read-only Debian runtime base. The VictoriaMetrics executable is copied unchanged
from its digest-pinned official image. A separate one-CPU, 256 MiB driver shares
loopback/PID namespaces for transport and observation, but has a separate cgroup.
Neither service publishes a port. Record the image IDs and source archive for
each run, because tags alone are mutable.

## Observations and limits

Use five independent repetitions and 64/256/1024-series cases, alternating engine
order. Each measured epoch has four points per series; four epochs warm up and
128 are measured. Verify every stored timestamp/value before and after SIGKILL
and after offline Artemis compaction. The dataset checksum covers measured wire
bytes. The fixed 1,000-query mix has instant selector, instant aggregation and
range aggregation requests with result verification on every request.

CPU comes from Linux process ticks; RSS is sampled every 10 ms. `/proc/1/io`
provides process-attributed syscall/block-write observations. It does not expose
filesystem journal, virtual disk or physical device amplification. The denominator
for byte amplification is uncompressed protobuf request bytes. Logical stored
bytes count unique regular-file inodes without following snapshot symlinks.
The filesystem cache remains warm; no physical-device/cache-isolation claim is made.

The sequential driver includes encoding and snapshot housekeeping in phase elapsed
time, while epoch latency excludes encoding/housekeeping. These are achieved rates
for this driver/workload, not maximum service capacity. CPU used during a separate
two-second post-ingest settling interval remains visible. Recovery controller time
includes Docker launch and observer startup; the separate process-start-to-observed-
readiness time includes observer delay. Neither is pure replay time.

Artemis `--compact` provides a separate exclusive offline replay/checkpoint
measurement. VictoriaMetrics forced merge is online and asynchronous; both active
merge state and a new successful completion log are required. Its two-second CPU
observation window includes background work. These scopes must not become a direct
compaction-cost ratio. Query p99 is computed for each 1,000-request mix, then
summarized across repetitions; each family has only about 333 requests. Do not
publish p99.9 or strong per-family tail claims from this sample size.

## Allocation instrumentation

The default Artemis binary keeps the normal System allocator. An explicit
`allocation-stats` feature uses exactly pinned `stats_alloc 0.1.10` to wrap System
and export finite global allocation counters on the administrative `/metrics`
endpoint. The wrapper adds atomic accounting and therefore runs in a separate
profiling experiment, excluded from normal timing comparisons. The dependency is
MIT licensed, small and has no dependencies; its old release date is a maintenance
consideration. It is optional and must remain covered by all-features Clippy/tests
and dependency review. This choice avoids introducing application unsafe allocator
code or changing the production allocator to obtain measurements.

Rust counters observe Rust System allocations and net reallocation changes. They
do not include native Zstandard C allocations. Go runtime allocation counters have
different allocation/reallocation semantics and exclude native allocations too.
Report them as runtime-specific allocation pressure, without a cross-language
allocation ratio. VictoriaMetrics caches Go runtime metrics asynchronously; the
driver waits 1.1 seconds at each boundary for both instrumented receivers. Raw
snapshots preserve observation times. Deltas and rates include intervening idle,
background work, metrics requests and, for ingest, warmup. They are not exact
operation-only allocation rates or retained heap/RSS estimates.

The summarizer rejects missing cases, failed cases, incorrect counts, incomplete
query sets and different measured datasets. It retains all repetitions and reports
per-run values plus min/median/max, without pooling latency observations or
selecting the fastest run. Source archives describe the measured binary/harness
generation, not subsequent worktree edits.
