# Artemis and Tempo trace service measurements

Five repetitions at each of three sizes produced 30 verified cases. The
driver recovered 427,520 span observations after SIGKILL, including warmup
and repeated corpora. Every case verified 512 measured binary ID lookups
and 128 measured JSON attribute searches after restart. The raw latencies,
response sizes, process counters and matching checksums remain in the case
directories. The matching corpora used identical compressed protobuf bytes.

The host was an Apple M5 with 24 GiB RAM running Colima 0.10.3. The Linux
arm64 VM had four visible CPUs, 4 GiB of configured memory, kernel
6.8.0-117-generic and ext4 for Docker volumes. Each server had two CPUs and
1 GiB of memory under cgroup quotas. Rust 1.99.1 built Artemis. Tempo 3.1.1
reported revision 9db7df79d and Go 1.27.3. The environment manifest records
the exact image IDs, versions, storage observations and cache conditions.

The table gives the median of the five per-case values. The two ingest
columns have different boundaries. Native ACK is HTTP completion for each
batch. The storage marker is the window from the start of measured ingest
to Artemis's final sync-backed ACK or the published Tempo block metadata.
The Tempo configuration uses a two-second block interval.

| Measured traces | Service | Native ACK spans/s | Storage marker ms | ID P99 ms | Search P99 ms | Logical B/span after recovery |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 128 | Artemis | 205,015 | 5.19 | 0.106 | 0.129 | 71.4 |
| 128 | Tempo | 265,603 | 2,034 | 6.157 | 3.320 | 497.7 |
| 1,024 | Artemis | 235,535 | 34.99 | 0.108 | 0.235 | 71.1 |
| 1,024 | Tempo | 310,702 | 2,060 | 6.705 | 8.027 | 322.6 |
| 4,096 | Artemis | 250,408 | 131.07 | 0.107 | 0.692 | 71.1 |
| 4,096 | Tempo | 341,707 | 2,126 | 12.251 | 24.087 | 299.7 |

At 4,096 traces, Artemis's ID P99 ranged from 0.096 to 0.112 ms and
Tempo's ranged from 11.724 to 18.288 ms. Artemis served these lookups from
its rebuilt in-memory index. Tempo read its local Parquet blocks. Search
returned the same trace IDs, with average responses of 87,732 bytes for
Artemis and 534,667 for Tempo. Tempo adds span sets and query statistics.
The query results measure these selected service configurations and
response contracts.

At that size, the median sampled process RSS through the storage marker
was 41.3 MiB for Artemis and 214.8 MiB for Tempo. The median process CPU
time for 512 ID queries was 0.02 seconds and 8.14 seconds respectively.
The Linux counters are sampled and quantized. The raw observations also
include idle CPU, search CPU, process I/O and lifetime RSS. The largest
case's restart controller time was 224 ms for Artemis and 151 ms for Tempo.
It includes Docker startup and the readiness probe. The query phase begins
after the full recovery verification and warmup.

The storage column includes files present after replay. Artemis had
checkpointed and compressed its retained data at startup. Tempo used its
local vParquet5 block format. The process write-byte ratios include the
work observed during the storage marker window. Tempo can flush warmup
data during that window, while the denominator counts measured request
bytes. These observations do not isolate codec efficiency or filesystem
write amplification.

The initial calibrations exposed attribute ordering differences, a Tempo
shutdown timeout, and Artemis's default accounted-byte limit. Later
attempts showed time-bounded search missing data once the corpus exceeded
Tempo's default WAL time slack. The final profile routes search to published
blocks and uses one hour of timestamp slack. The driver starts the corpus
three minutes in the past, verifies block metadata overlap and keeps
timestamps fixed across repetitions. Failed attempts and calibration outputs
are listed in the calibration logs and excluded from the final matrix.
Tempo's final teardown uses SIGKILL after all timed checks.

The ACK throughput measures different write contracts. The storage marker
and crash test observe process recovery at a named boundary. They do not
establish power-loss equivalence. This short sequential corpus does not
measure saturation, distributed storage, or heap allocations. A small run
has only eight measured writes, so its nearest-rank ACK P99 is its maximum.

See the [method and commands](../../traces-service.md), [summary](summary.json)
and [environment](environment.json). The frozen source archive carries the
measured source and lockfile. Checksums describe the archive and its members
independently of later workspace changes.
