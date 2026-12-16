# Metrics engine implementation plan

Scope: Phase 3 single-node Rust TSDB, using the journal in ADR 0006. This document
is an implementation contract and open checklist. Current implemented endpoints and
limits are in [the API guide](../metrics-api.md); evidence is in
[Phase 3 progress](../development/phase-3-progress.md).

## Current foundation

- Implemented: durable bounded journal, sequence/header/payload checksums, exclusive
  writer, private directories, partition snapshot publication/recovery.
- Implemented: remote-write 1.0 raw Snappy/protobuf bindings in `artemis-protocol`.
  Metadata and unknown exemplar/histogram record bytes are retained for explicit
  capability handling. Optional scalar presence preserves negative zero; absent
  values retain the standard proto3 +0 default. Float NaN/staleness bits and i64
  timestamps have property tests. Framed Snappy and excessive decoded sizes fail.
- Implemented locally: `artemis-metrics` service, tenant memtable/index, atomic
  domain validation/append/publication, query subset, checkpoint/retention, SIGKILL,
  real ENOSPC and non-root Docker volume recovery.
- Implemented and directly tested: Prometheus/Grafana subset, OTLP/gateway
  credentials, bounded query cache, measured Zstandard checkpoint format and v1 migration.
- Locally measured: disclosed durable-epoch comparison, service resources,
  recovery/query tails, offline compaction and concurrent maintenance/query/write
  correctness. See the dated Phase 3 validation and raw result limitations.
- Pending across the project: broader query-language conformance, maximum/production
  load validation and the Phase 8 backup/restore/security gate.

## Write/index contract

1. Authenticate an API credential to a configured tenant before parsing a body.
   Do not derive authority from labels or an unverified tenant header. Separate data
   and administrative listeners. Gateway-to-backend authentication must use an
   explicit backend credential, never trust its forwarded tenant header by itself.
2. Receive `/api/v1/write` with the actual remote-write 1.0 header/content-type/raw
   Snappy rules. Reject a v2 protobuf type explicitly rather than decoding it as an
   empty v1 request. Support `/v1/metrics` for the working agent's OTLP subset.
3. Bound compressed/decoded input, inflight requests, samples, series, label sizes,
   metadata, total active series/points and index bytes. Validate the complete
   request and duplicate conflicts before journaling; rejection must be atomic.
4. Maintain a series catalog and inverted label index scoped by authenticated
   tenant, plus ordered samples per series. Canonicalize label maps and handle
   empty label values consistently with selector semantics. Preserve exact stored
   integer/float values, NaN/staleness, and OTLP timestamp precision; avoid a
   lossy f64 re-encode in the persistence path.
5. Append a versioned application batch, fsync, then publish to memtable/index and
   return success. Exact replay/retries are idempotent; conflicting same-timestamp
   values must have an explicit tested policy. Disk errors poison writes and never
   synthesize a successful acknowledgement.
6. Offload synchronous disk work from async HTTP workers with bounded concurrency.
   Shutdown must not hang forever while Tokio drops blocking tasks.

## Storage and maintenance

- Partition live state by time, write immutable checkpoint blocks, publish manifest
  atomically, then retire covered WAL. Test the existing interrupted-rotation path
  through actual metrics records as well as journal blobs.
- Add retention pruning and compaction without exposing data outside the retention
  interval; reclaim old physical segments after durable replacement. Keep indexes
  and generation-aware bounded query caches consistent with writes and retention.
- Benchmark Zstandard and LZ4 against uncompressed real encoded records before
  choosing compression; record compiler/hardware/image/dataset, CPU/size and raw
  repetitions. Keep old on-disk versions readable or provide a tested migration.
- Add snapshot and offline/live backup/restore behavior with a verified consistent
  manifest/segment/WAL boundary. Do not overwrite an occupied restore destination.

## Query/API contract

Implement actual Prometheus response shapes for instant/range queries, labels,
label values, series and metadata. Support an explicitly tested PromQL subset,
reject unsupported syntax/functions, and do not claim full PromQL before upstream
conformance. Enforce lookback/staleness, evaluation times/steps and query/result
budgets. Grafana's probe expression `1+1` must produce a real scalar result, not a
hardcoded special response. Use a real evaluator for supported expressions.

Validation must include the actual Grafana built-in Prometheus datasource:
datasource creation, health check, and backend `/api/ds/query` frames with known
data. A direct hand-built API response is not sufficient evidence. Also ingest
from an actual pinned Prometheus remote-write sender and query a reference server
for the advertised expression/selector/aggregation subset.

## Required failure and compatibility evidence

- Parser/serialization/index properties, duplicate/ordering and label semantics.
- Wrong/missing credentials, forged tenant header, cross-tenant write/query leakage.
- Malformed protobuf/Snappy, expansion/sample/cardinality/response/time limits.
- HTTP acknowledged writes -> SIGKILL -> restart -> exact query reconstruction.
  Unacknowledged writes may replay; never assert they must disappear.
- Incomplete WAL tails versus complete corruption, snapshots and retention boundaries.
- Actual disk-full/write/fsync failure with no false 2xx and recovery after restart.
- Container volumes/UID/resource controls and graceful/hard shutdown behavior.
- Equivalent durability/configuration benchmarks against a pinned VictoriaMetrics
  baseline; no fabricated superiority or extrapolation from the Phase 1 agent run.

Proceed to eBPF only after the single-node Phase 3 gate passes; continue preserving
all later phase and cross-phase requirements in completion-audit.md.
