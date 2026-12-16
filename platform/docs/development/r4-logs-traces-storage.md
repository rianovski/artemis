# R4: logs and traces storage (L6, T5)

Status: design, 2026-11-25. Implementation follows in the steps below, logs
first; traces reuse the same storage layer.

## Why

Both engines keep every event in memory (`BTreeMap` per stream or trace)
behind an `artemis_storage::Journal` whose checkpoint rewrites all retained
data. Their limits stop far below the hub:

| | Engine ceiling today | Hub (plan §2) |
|---|---|---|
| Logs | 400 k events, 256 MiB, 8,192 streams | 2,518 lines/s, 1.08 MB/s, 485 streams, 15 days: 3.3 G lines, ~1.4 TB raw |
| Traces | in-memory traces, same journal | 531 spans/s, 376 KB/s, 15 days (ceiling 30): ~490 GB raw (~970 GB) |

(The plan's L6 row says "±93 GB raw" for 15 days; 1.08 MB/s is 93 GB per
*day*.) TraceQL metrics must reach 168 h.

Raising limits does not help: the data has to live on disk, compressed, and
be read back only for the hours and streams a query touches.

## Choice: local compressed blocks first, S3 as a later copy

The hub keeps logs and traces in SeaweedFS S3 today. The plan accepts either
an S3 tier or evidence that local compression fits a PVC. Both need the same
thing first — immutable, compressed, indexed files per hour — because an S3
tier would upload exactly those files. So:

1. Sealed hours become immutable block files on local disk (this design).
2. Measure bytes per line and per span on hub-shaped data; if the 15-day
   total does not fit a reasonable PVC, add an S3 tier that uploads sealed
   blocks to SeaweedFS and reads them back through a local cache. The block
   format does not change for that.

Log lines compress well with zstd (repeated keys, paths, levels); Loki's own
chunks reach 5–10×. At 10× the hub's 15 days of logs are ~140 GB, at 5×
~280 GB; traces at 5–8× are 60–100 GB. Step 2 replaces these guesses with
measurements.

## Design

```
push ─► journal (head: current and previous hour) ─► query
            │ once an hour is older than the newest data by > 1 h
            ▼
        sealed hour file per tenant ─► query (only matching streams)
            │ retention: delete whole files below the floor
```

- **Head**: the existing in-memory state and journal, holding only unsealed
  hours. Its limits then bound one or two hours, not the retention.
- **Sealing**: an hour `h` is sealed when the newest event seen is at least
  `h + 2 h` (an hour of late data accepted). Events older than the newest
  sealed hour are refused, as the TSDB refuses out-of-order samples; the
  difference is documented.
- **Block file** (`<tenant>/<hour>.blk`, written to a temp name, fsynced,
  renamed): per stream one zstd frame of its events in time order (delta
  timestamps, line, structured metadata), then a footer: the streams' label
  sets, postings for the engine's `index_labels`, and per stream its frame's
  offset, length, first and last time and event count; CRC32 over the footer;
  fixed trailer with the footer's offset. Positioned reads, no mmap
  (`unsafe_code = "forbid"`), as in the metrics TSDB.
- **Sealing work** runs off the request path in the same next-job / run /
  finish pattern as metrics: the snapshot of the hour is taken under the
  lock, the file is written without it, and the head drops the hour when the
  file is in place. A crash before the rename leaves the hour in the journal;
  a crash after it leaves a file whose hour is also in the journal, which
  open resolves by dropping the journal copy.
- **Queries** merge the head and the sealed hours that overlap the range.
  Only footers are kept in memory; a matching stream's frame is decoded when
  the query reaches it, so a narrow query over 15 days touches 360 small
  frames, and a broad one is bounded by `max_visited_events` as today.
  Cursors move from borrowed head events to owned decoded ones.
- **Retention** deletes whole files below the floor; the head prunes as
  today.
- **Traces**: the same hour files, keyed by trace instead of stream, with a
  trace-id index (sorted ids → frame) and the search index the engine already
  keeps (service, span name, status, duration bands) as postings in the
  footer. A trace that spans an hour boundary lives in the hour of its first
  span; lookups by id check both neighbouring hours.

## Steps

1. Block file writer and reader in `artemis-storage`, generic over frames
   and postings, with crash and corruption tests.
2. Logs: sealing, query over head and blocks, retention by file. Logs
   comparison against Loki stays green; hub-shaped load for 72 h of data
   time (accelerated) measures bytes per line, memory and query latency.
3. Traces: the same, with the trace-id lookup and TraceQL metrics over
   168 h; the Tempo comparison stays green.
4. If step 2 or 3 shows the local total does not fit, the S3 tier.

## Traces (T5), after logs

Logs showed what the hub's rate needs: seal on any head limit, read sealed
data outside the engine lock from a snapshot, merge a settled hour's blocks
off the lock, free per-frame copies once interned. Traces reuse all of it;
what differs is the unit (a trace, not a stream) and the lookups.

- **Seal unit and timing.** A trace is sealed once it has been idle (no new
  span) for `seal_idle_secs` (default 30, Tempo's `trace_idle_period` is
  10 s), or all of the head when it reaches `seal_bytes` or three quarters
  of a span limit. Idle sealing keeps a trace whole in one block in the
  usual case, so the service graph (built on ingest from the head's
  parent/child pairs) keeps its edges. A span arriving after its trace was
  sealed starts a new head trace; reads join a trace's parts by ID.
- **Frames.** Spans sorted by (trace ID, span ID), cut into frames of at
  most ~1 MiB raw that never split a trace (one larger trace is its own
  frame). A frame's key is its first and last trace ID; postings map the
  engine's `IndexPolicy` keys (resource/span attribute = value) to frames.
  Each block's meta holds its time span, a bloom filter of its trace IDs
  (10 bits a trace, ~1 % false positives) and, like logs, its replay
  coverage and the files a merge replaces.
- **Lookups.** `trace(id)`: head, then every block whose bloom says maybe:
  binary search the frames' ID ranges, decode one frame. `visit` (search,
  summaries, TraceQL metrics): head, then blocks overlapping the time range,
  frames from the smallest posting of the indexed filters, decoded one at a
  time, charged to `max_query_spans` (raised for sealed data, as logs'
  `max_visited_events`). Duplicates across head and blocks (a re-sent span)
  are dropped at read by (trace ID, span ID); conflict detection stays a
  head-only check.
- **168 h of TraceQL metrics.** Accepted as a query range, bounded by the
  visited-span limit; per-block rollups for the common shapes (rate, count,
  quantile of duration by service, span name, status) are the follow-up if
  the measured latency is too slow.
- **Budget.** 531 spans/s is ~1.9 M spans an hour; an hourly merged block
  needs ~250 KB of bloom per ~200 k traces, ~90 MB in memory for 15 days.

Steps: (a) seal and read (`trace`, `visit`) with crash and parity tests;
(b) merge; (c) hub-rate load with the Tempo comparison green.
