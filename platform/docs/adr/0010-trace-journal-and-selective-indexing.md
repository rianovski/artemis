# ADR 0010. Trace journal and selective indexing

Status: implemented for the single node trace service.

The trace service stores a canonical protobuf batch in the shared checksummed
journal. It acknowledges newly retained spans after the WAL append syncs.
`(tenant, trace ID, span ID)` identifies a span. An exact retry can succeed
without an append. A conflicting span rejects the entire batch before mutation.
The journal publishes a new checkpoint manifest before rotating the covered WAL.
The checkpoint carries the retention floor and groups retained spans by tenant
and end hour. Zstandard compresses checkpoint blocks with raw fallback. See
[ADR 0006](0006-single-node-journal-and-checkpoints.md) and
[ADR 0007](0007-compressed-checkpoints.md) for the file and recovery contracts.

The service rebuilds its in-memory trace ID and attribute indexes on replay.
Trace lookup uses the ID index. A search can use the smallest available posting
list, then check all predicates and time bounds on candidate spans. The default
policy indexes only the `service.name` string resource attribute. Operators can
add a bounded set of resource or span keys. Long values and unindexed attributes
use a scan with a visit budget. The service rejects a search that exhausts the
budget before producing its requested limit.

| Choice | Evaluation |
| --- | --- |
| WAL | The shared implementation provides one durability boundary for a batch and detects incomplete tails separately from corrupt records. A sync per retained batch and a single writer put an upper bound on write parallelism. |
| Columnar storage | Parquet or a similar columnar layout could reduce I/O for historical attribute scans and improve compression. It adds block building, typed schema and index maintenance, and a second read path during block publication. Current workloads use a bounded retained set and direct trace lookups. |
| Object storage | A remote block store would enable longer retention and storage decoupled from the process. It also needs remote manifest publication, recovery, cache, credentials and retry semantics. The current manifest and lock require a local filesystem. |
| Trace ID index | A tenant-scoped ordered map offers exact IDs, span deduplication and deterministic scans. All indexed data must fit the configured retained budgets and is rebuilt on startup. |
| Bloom filters | A Bloom filter could skip many remote or on-disk block reads on ID misses. The current exact in-memory index answers misses directly. |
| Compression | Zstandard checkpoints use the shared bounded decoder and checksums. WAL records use raw protobuf. Measure codec costs against real trace payloads before changing either path. |
| Partitioning | End-hour groups bound the time range in each checkpoint block and preserve spans that cross hour boundaries. The service currently rewrites retained blocks at checkpoint and keeps an in-memory read index across hours. |

The service applies a deterministic tenant/trace ID hash for admission sampling.
Changing the rate applies to incoming spans. Replay loads retained spans at the
new configuration's resource limits without reapplying sampling. The service
graph pairs a retained server span with its retained client parent from the
same trace and tenant. Counts and duration sums describe the retained data and
can decrease at retention time.
