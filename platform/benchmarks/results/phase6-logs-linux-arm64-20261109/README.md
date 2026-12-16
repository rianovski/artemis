# Artemis and Loki log service results

On November 9, 2026, the log service runner completed 30 isolated Linux arm64 cases on an Apple M5 with Colima 0.10.3, Ubuntu 24.04.4, kernel 6.8.0-117 and ext4 named volumes. Each service had a two-CPU quota and 1 GiB memory limit. The paired engines received the same gzip JSON requests on private loopback. See the [method and reproduction commands](../../logs-service.md).

| Measured streams | Engine | ACK events/s median (min–max) | ACK p95 ms | Ingest RSS MiB | Exact-query p95 ms | Label-regex p95 ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 8 | Artemis | 69,487 (54,534–115,066) | 5.36 | 5.9 | 0.180 | 0.428 |
| 8 | Loki 3.7.9 | 65,215 (42,679–69,526) | 4.97 | 114.7 | 1.949 | 4.172 |
| 64 | Artemis | 157,802 (137,907–164,520) | 3.37 | 8.7 | 0.192 | 0.444 |
| 64 | Loki 3.7.9 | 94,890 (82,863–104,136) | 5.82 | 123.8 | 1.680 | 4.385 |
| 256 | Artemis | 224,370 (178,648–241,876) | 1.86 | 18.4 | 0.260 | 0.528 |
| 256 | Loki 3.7.9 | 174,997 (164,222–178,989) | 2.80 | 146.8 | 1.976 | 3.504 |

Each row aggregates five independent cases. The latency columns show the median of case p95s. At eight streams, each case sends two measured requests, so its p95 is the slower of the two. RSS is the median of each case's sampled peak during ingestion. At 256 streams, median ingest CPU time was 30 ms for Artemis and 110 ms for Loki. Median query CPU time was 40 ms and 370 ms over 250 requests, respectively. The [summary](summary.json) also includes substring, structured metadata and miss latencies, process I/O, storage allocation and min/max for each reported metric.

Every case acknowledged all measured writes, then recovered all expected records after SIGKILL. The runner checked 217,600 recovered event observations across both engines, including warmup. It verified another 7,500 measured query results across five query kinds. At each size the input gzip hash, recovered data hash and all query hashes matched across repetitions and engines. The restart-through-verification median for 256 streams was 314 ms for Artemis and 10.73 s for Loki, including Docker start, readiness and 260 separate verification queries.

| Measured streams | Engine | Logical bytes/event after ACK | Logical bytes/event after recovery | Allocated bytes/event after recovery |
| ---: | --- | ---: | ---: | ---: |
| 8 | Artemis | 217.3 | 51.5 | 80.0 |
| 8 | Loki 3.7.9 | 200.5 | 200.5 | 208.0 |
| 64 | Artemis | 216.9 | 51.3 | 67.8 |
| 64 | Loki 3.7.9 | 200.5 | 200.5 | 201.4 |
| 256 | Artemis | 216.9 | 51.1 | 65.5 |
| 256 | Loki 3.7.9 | 200.5 | 200.5 | 200.9 |

Volumes include WAL, checkpoint and index files. Artemis had checkpointed on startup at the recovery observation. Loki was serving WAL-replayed data, then an explicit flush after the query workload published one chunk file per retained stream in every case. At 256 streams, the median elapsed time through the flush poll was 74.5 ms. The flushed chunk files alone took 64.2 logical bytes per retained event. These measurements describe different storage lifecycle points and file sets. Artemis ACK follows per-request WAL sync. Loki ACK follows its native WAL path, with its documented disk-full exception. The observed process crash retained host and VM caches. [Loki WAL documentation](https://grafana.com/docs/loki/latest/operations/storage/wal/)

The corpus is synthetic and sequential. The benchmark uses one tenant, local filesystem storage, a warm cache after recovery checks, and the included service configurations. The largest run contains 16,384 measured events plus 256 warmup events. The result scope covers this workload and the pinned images. See the [manifest](manifest.json), [environment](environment.json), [calibration notes](calibration.md) and [source manifest](source-manifest.json).
