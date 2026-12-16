# Metrics checkpoint payload compression

Measured 2026-11-04 on Linux arm64 in Colima on Apple M5. Five separate containers,
each limited to 2 CPUs, 512 MiB and 64 PIDs, ran five timed trials per codec/pattern,
100 iterations per trial. Every codec first decoded every payload byte-for-byte.
The three corpora each contain 49,152 points in 256 series, generated through the
actual metrics engine, checkpointed and replayed through Journal. Corpus hashes
match across all independent processes.

Values below are medians of the five process medians. Times cover one whole
approximately 1.08 MB corpus, including allocations; they are not per-point or
service throughput measurements. Ratios are encoded/raw application payload bytes,
excluding journal framing and filesystem allocation.

| Pattern | Codec | Payload ratio | Encode ms | Decode ms |
| --- | --- | ---: | ---: | ---: |
| Counters | Raw copy | 1.0000 | 0.016 | 0.017 |
| Counters | LZ4 block | 0.3226 | 0.831 | 0.206 |
| Counters | Zstandard level 3 | 0.1094 | 1.044 | 0.505 |
| Gauges | Raw copy | 1.0000 | 0.017 | 0.017 |
| Gauges | LZ4 block | 0.4205 | 1.154 | 0.289 |
| Gauges | Zstandard level 3 | 0.0458 | 1.033 | 0.540 |
| Arbitrary f64 bits | Raw copy | 1.0000 | 0.017 | 0.017 |
| Arbitrary f64 bits | LZ4 block | 0.6348 | 1.280 | 0.199 |
| Arbitrary f64 bits | Zstandard level 3 | 0.3838 | 2.697 | 0.350 |

Zstandard produced the smallest payload in all three measured patterns; LZ4
decoded faster. The implementation decision is Zstandard level 3 for immutable
checkpoint blocks, with raw fallback when the complete compressed file would not
be smaller. WAL fsync/acknowledgement stays uncompressed. See
[ADR 0007](../../../docs/adr/0007-compressed-checkpoints.md). This choice does not
establish universal optimality or a performance advantage over another TSDB.

Read [summary.json](summary.json) for each process median and raw byte counts;
`run-0.json` through `run-4.json` retain every timing and Linux process CPU tick
counter. CPU counters have the recorded coarse clock resolution. No allocation,
RSS-per-codec, service tail-latency or equivalent-durability VictoriaMetrics
comparison was measured here. The deterministic counter/gauge/float workloads are
synthetic; additional distributions can change the tradeoff.

[manifest.json](manifest.json), [environment.json](environment.json),
[host-environment.json](host-environment.json) and `container-*.json` record the
compiler, image ID, quotas, hashes and measurement limits. There was no other
running container during these five measured runs. An earlier calibration that
overlapped image compilation was excluded and remains scratch output only.

The frozen [source archive](source.tar.gz) contains the measured source files and
lockfile. Later engine/format changes are expected: use this archive and its
manifest hashes to reproduce the recorded measurement, rather than assuming the
latest worktree is identical.

```sh
docker build --target codec-benchmark -t artemis-codec-benchmark:phase3 -f deploy/docker/Dockerfile .
docker run --rm --cpus=2 --memory=512m --pids-limit=64 artemis-codec-benchmark:phase3
```

Repeat the second command in five independent containers for this protocol. The
corpus checksum includes each payload length and its bytes; database IDs and other
journal framing are deliberately excluded from the timed application-payload data.
