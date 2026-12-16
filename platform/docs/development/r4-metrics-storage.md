# R4: metrics storage engine

Status: design, 2026-11-25. Implementation follows in the steps below, each
measured with `artemis-hub-load` against VictoriaMetrics 1.154.1.

## Why a new engine

The current engine (`services/artemis-metrics/src/engine.rs`) keeps every
sample in a `BTreeMap<Timestamp, Value>` per series, charged 128 bytes,
behind a journal whose checkpoint rewrites all data. Its largest allowed
limits are 100 k series and 1 M points. With hub-shaped series it refuses
writes after about 73,000 samples (about 18,000 series). One million points
is six seconds of the hub's traffic.

## What the hub needs (read from its VictoriaMetrics, 2026-11-25)

| Measure | Value |
|---|---|
| Series written today | 1.61 M (`/api/v1/status/tsdb`) |
| Series written in the last hour | 1.36 M (`storage/hour_metric_ids`) |
| Series over the 30-day retention | 29.1 M (`/api/v1/series/count`) |
| Label pairs per series | about 14 (22.8 M pairs / 1.61 M series) |
| Largest metric | `traces_span_metrics_duration_seconds_bucket`, 447 k series |
| Samples per second | 156 k (plan §2) |
| Churn | about 150 k new series per hour |
| RAM budget (VM cluster + rw-bridge) | < 20 GiB |

The 30-day series count is 18 times the active count, so one in-memory
index over the whole retention is ruled out. Active series live in memory;
everything older lives in immutable blocks on disk, each with its own index,
as in the Prometheus TSDB.

## Design

```
remote write ─► WAL ─► head (active series, last ≤ 3 h)
                         │ every 2 h: cut the oldest 2 h
                         ▼
                     block 2 h ─► compaction ─► block 24 h (…)
                         ▲ query = head ∪ blocks overlapping the range
retention: delete whole blocks older than the floor
```

**Chunks.** Samples are stored in Gorilla-compressed chunks of up to 120
samples: timestamps as delta-of-delta, values XOR-ed with the previous
value. Hub samples are regular (15–30 s) and mostly flat or monotonic,
which this encoding fits: Prometheus measures about 1.3 bytes per sample.
Millisecond timestamps only; sub-millisecond precision (accepted today
through OTLP) is kept in a rare extension field.

**Head.** Per tenant:
- a symbol table interning every label name and value once;
- series as `u32` ids holding their label pairs as symbol ids (about
  14 × 8 bytes), the open chunk and the closed chunks not yet in a block;
- postings `(name, value) → sorted ids`, appended in id order;
- a hash of the label set to the id, for writes.

Target: under 1 KiB per active series, so 1.6 M series fit in about 2 GiB.

**WAL.** Each accepted write is appended before it is acknowledged, as
today, but in records shaped like Prometheus' WAL: a series record carries
a new series' labels once with its ref, and sample records carry
`(ref, t, v)` only. The current journal writes every label with every batch
and caps the WAL at 256 MiB, which at the hub's rate means a full
checkpoint every few minutes. Segments before a block cut are deleted after
a small checkpoint of the series still in the head, so replay only covers
the head.

**Blocks.** A directory per time range:
- `chunks`: the chunks back to back;
- `index`: symbols, series (label symbol refs and chunk offsets with time
  ranges), postings per label pair, and a label-name table;
- `meta.json`: range, series and sample counts, compaction level.

Blocks are written to a temporary directory and renamed, so a crash leaves
either the old state or the new one. The workspace forbids unsafe code, so
readers use positioned reads (`read_at`) instead of memory maps; the page
cache still holds the files, and the heap keeps only one offset per symbol
and one entry per label pair. Cutting moves whole chunks only: a chunk that
straddles the cut stays in the head until the next cut, so no sample is in
both the head and a block.

**Compaction.** 2 h blocks merge into 24 h blocks, so 30 days is about
30 blocks plus the newest dozen, and the series churned out in a day are
stored once per day.

As built (S5): a 2 h block belongs to the day of its newest sample; once
the head's cut has passed that day's end, no later cut can add to it, and
the day's blocks are merged into one level-1 block. The merge streams: both
sources and the result are in label order, so one series is in memory at a
time, plus the result's postings (one `u64` per series and label pair).
The new block is renamed into place before the sources are deleted; a
level-0 block found inside a level-1 block on open is a leftover of a crash
between the two and is deleted. Cutting and compaction run inline in the
write that triggers them; S6 measures whether they must move off the write
path.

**Retention.** A block whose whole range is older than the floor is
deleted. The floor moves forward at hour granularity, so samples a little
past it may live until their block goes.

**Queries.** `select` keeps its signature: for each block overlapping the
range and for the head, matchers resolve through postings (intersection for
`=`, label-value scans for `=~`/`!=`), then chunks are decoded only inside
the range. Results from several blocks are merged per label set. Limits on
series, points and bytes per query stay.

**Accounting and limits.** Limits move from "points in memory" to what the
head holds (active series, head bytes) and to disk (block bytes, checked by
the existing disk guard). Samples older than the head's lower bound are
refused as out of order, as Prometheus and VictoriaMetrics' default do. The
hub's writers send in time order.

## Steps

| Step | Content | Measured by |
|---|---|---|
| S1 | Gorilla chunk encoder/decoder | unit tests, bytes per sample on hub-shaped values |
| S2 | Head: symbols, series, postings, chunks; WAL replay | existing engine tests, RSS per active series |
| S3 | Block writer and reader (positioned reads); cutting the head | crash tests, block bytes per sample |
| S4 | Queries across head and blocks | existing query and hub-compare suites |
| S5 | Compaction and retention by block | accelerated 30-day run (`--speedup`) |
| S6 | Full-scale run: 1.6 M series, 156 k samples/s, churn | RAM, CPU, disk against the VM cluster |
| S7 | Query performance (M4): parallel series evaluation, result cache | hub corpus p95 at full scale |

The old engine stays the default; the new one is chosen with
`[limits] storage = "tsdb"`, on an empty data directory (the journal's data
is not converted). Limits under `tsdb` allow the hub's scale (series up to
20 M, head bytes up to 64 GiB); points and state bytes then bound what the
head holds in memory, not blocks on disk.

What `tsdb` does differently from the journal engine, by design:
- timestamps are whole milliseconds (OTLP's sub-millisecond part is cut)
  and every value is float bits (an integer converts exactly below 2^53);
- a sample older than its series' newest sample in the head is refused,
  unless it is already stored with the same value; a retry of data already
  in a block is refused rather than stored twice;
- query results come in label order rather than first-written order.

Metadata and the retention floor are small files written by rename
(`metadata-<tenant>.pb`, `state.json`); the head cuts a block when it spans
a block plus an hour, then checkpoints the WAL.

If S6 shows metrics cannot stay under the 20 GiB budget with the hub's
answers unchanged, that is recorded as the result (plan §6) and
VictoriaMetrics stays for metrics.
