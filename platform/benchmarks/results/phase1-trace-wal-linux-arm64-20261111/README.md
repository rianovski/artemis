# Grouped trace WAL sync: preserved raw evidence

This publishes the November 11 experiment previously kept under
`artifacts/agent-trace-wal`. The [analysis and reproduction instructions](../../../docs/development/agent-traces-validation.md#grouped-wal-sync-comparison)
state its durability, batching and resource boundaries. Each of four
configurations ran five times and delivered 84,000 verified spans including
warmup. All 20,000 measured request latencies remain in
[the raw JSON Lines](benchmark-volume-final.jsonl).

Grouped Artemis achieved a median 43,959 verified spans/s versus 27,480 for its
previous sync path, 22,781 for Alloy with fsync and 122,061 for volatile Artemis.
These are sequential healthy-export observations with tail sampling disabled,
not general saturation or failure-mode performance claims. The before/after
Artemis comparison is about 60% higher throughput on this workload.

The environment, binary/payload hashes, summaries, original source hash list and
unchanged measured driver are preserved here. A failed preliminary volume run's
stderr remains separate from the complete final matrix. The source hash list is
not a complete frozen source archive; use the recorded binary generations when
reproducing the historical comparison. The driver's hash matches that list.
