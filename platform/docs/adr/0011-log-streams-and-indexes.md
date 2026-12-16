# ADR 0011. Log streams and selective indexes

Artemis stores canonical stream label sets and timestamped entries in the
shared append-only journal. A log entry keeps its text and structured
metadata. The write path validates and reserves an entire batch against
the tenant and global limits before sync. A timestamp may have multiple
entries in one stream. The engine preserves their insertion order and
uses canonical stream labels to break ties across streams.

Checkpoints group entries by tenant and event hour. They commit a retention
floor and bounded chunks before covered WAL frames are replaced. Zstandard
compresses chunks where it reduces size. Raw fallback covers tiny or
incompressible chunks. Replay rebuilds the same retained entries and indexes.
The journal and recovery invariants come from [ADR 0006](0006-single-node-journal-and-checkpoints.md)
and [ADR 0007](0007-compressed-checkpoints.md).

The read model uses an exact map for stream identity. Inverted postings
exist only for configured stream label names. Structured metadata and log
text stay outside the index. The query selects a small exact posting when
available, applies stream matchers, and merges matching time ranges using a
heap. Limits bound streams, tenant/hour pairs, scanned events, accounted
bytes and response size. Retention removes expired postings and releases
their admission budget.

| Storage option | Decision |
| --- | --- |
| Append-only segments and time partitions | Use the shared WAL and hour-partitioned checkpoints for local durability. Keep an in-memory read model with explicit capacity. |
| Label indexes | Use configurable exact postings. High-cardinality attributes remain structured metadata unless an operator explicitly promotes them. |
| Bloom filters | Useful for skipping historical chunks on text or metadata queries. Evaluate with actual cold scans before adding a filter format. |
| Compression | Reuse bounded Zstandard checkpoint decoding and raw fallback. Benchmark the log corpus before tuning codecs. |
| Object storage | A future remote block format needs publication, recovery, cache and credential semantics. The current writer requires a private local volume. |
| Query acceleration | Bound time range work and use ordered stream merge. Full-text indexing and distributed query acceleration remain separate decisions. |

The Loki boundary follows the [HTTP API](https://grafana.com/docs/loki/latest/reference/loki-http-api/)
and the [pinned push schema](https://github.com/grafana/loki/blob/v3.7.9/pkg/push/push.proto).
