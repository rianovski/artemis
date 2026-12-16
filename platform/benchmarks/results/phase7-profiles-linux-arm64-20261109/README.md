# Artemis and Pyroscope profile service results

On November 9, 2026 UTC, the runner completed 30 isolated Linux arm64 cases on an Apple M5 under Colima 0.10.3, Ubuntu 24.04.4 and kernel 6.8.0-117. Both services used ext4 named volumes, a two-CPU quota and 1 GiB RAM. The paired engines received the same gzip Connect protobuf requests on private loopback. See the [method and reproduction commands](../../profiles-service.md).

| Measured profiles | Engine | ACK profiles/s median (min–max) | Through marker profiles/s | ACK p95 ms | Ingest RSS MiB | CPU graph p95 ms | Heap graph p95 ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 128 | Artemis | 10,778 (9,018–13,749) | 10,259 | 4.08 | 5.1 | 0.143 | 0.149 |
| 128 | Pyroscope v1 | 5,992 (4,473–6,425) | 3,577 | 4.74 | 89.2 | 15.763 | 15.643 |
| 512 | Artemis | 14,714 (11,721–17,578) | 14,552 | 2.16 | 5.9 | 0.137 | 0.133 |
| 512 | Pyroscope v1 | 7,774 (7,607–9,533) | 6,294 | 4.41 | 97.6 | 13.174 | 12.940 |
| 2,048 | Artemis | 18,743 (17,725–25,258) | 18,638 | 1.57 | 9.0 | 0.140 | 0.143 |
| 2,048 | Pyroscope v1 | 11,552 (11,302–13,028) | 10,192 | 2.65 | 105.6 | 17.991 | 17.729 |

Each row summarizes five independent cases. Latencies are medians of case p95s. RSS is the median sampled peak in the ACK window. At 2,048 profiles, median CPU time through the storage marker was 30 ms for Artemis and 330 ms for Pyroscope. Over 160 timed graph requests, the median CPU times were 10 ms and 4,460 ms. The [summary](summary.json) includes response sizes, all percentiles, storage allocation, process I/O and the recovery observations.

All 30 cases recovered the expected CPU and heap profiles after SIGKILL. The driver verified 27,840 retained profile observations, including warmup, using exact leaf names and values for every input window. It checked 4,800 additional measured graph results. At each size, the input gzip hash, recovery hash and query schedule and result hashes matched across engines and repetitions.

| Measured profiles | Engine | Logical bytes/profile after ACK | Logical bytes/profile at marker | Logical bytes/profile after recovery | Restart through verification ms |
| ---: | --- | ---: | ---: | ---: | ---: |
| 128 | Artemis | 555.3 | 555.3 | 73.4 | 153 |
| 128 | Pyroscope v1 | 0.23 | 447.3 | 895.1 | 1,549 |
| 512 | Artemis | 555.6 | 555.6 | 71.3 | 182 |
| 512 | Pyroscope v1 | 0.07 | 386.1 | 772.3 | 2,069 |
| 2,048 | Artemis | 557.3 | 557.3 | 70.8 | 355 |
| 2,048 | Pyroscope v1 | 0.02 | 370.2 | 740.4 | 5,360 |

The Artemis marker follows per-request WAL sync. Pyroscope's native v1 ACK is measured separately from the flush RPC and the subsequent check of local block counts and files. The native ACK storage observation had only a small volume metadata file in the Pyroscope cases. At 2,048 profiles, the median Pyroscope flush RPC was 24.8 ms. Artemis had checkpointed into Zstandard segments on startup by the recovery storage observation. The Pyroscope volume contains local database and filesystem object data. The sizes cover the whole volume at each sampled point. [Pyroscope v1 ingester](https://grafana.com/docs/pyroscope/latest/reference-pyroscope-architecture/components/ingester/)

These are sequential, warm-cache, one-tenant tests with synthetic stacks and a single Pyroscope replica. SIGKILL leaves the VM and host caches available. The native ACK and the flush marker use different persistence mechanisms. The [manifest](manifest.json), [environment](environment.json), [calibration](calibration.md) and [source manifest](source-manifest.json) record the exact comparison scope.
