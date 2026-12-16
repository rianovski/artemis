# Socket I/O probe measurements

Seven paired runs compared 256 IPv4 loopback connections per worker, each
followed by one 16-byte send. The worker used one pinned CPU. The driver
alternated case order and retained all 3,584 connect-and-send durations.
The captures accounted for 1,792 successful send calls and 28,672 bytes.

| Measurement | Baseline median | Capture median | Median paired change |
| --- | ---: | ---: | ---: |
| Workload wall time | 2.99 ms | 6.28 ms | +3.44 ms |
| Workload process CPU | 2.98 ms | 6.28 ms | +3.42 ms |
| Connect-and-send p95 | 17.42 µs | 29.92 µs | +13.46 µs |

The collector's median setup time was 433.42 ms and median process CPU
before output was 36.52 ms. Median peak RSS was 24.88 MiB. The collector
measurements include loading and attaching four programs, with CPU and
RSS also including detach. They exclude kernel map memory. The workload
measurement excludes setup and describes short bursts in the recorded
Colima VM.

The [raw cases](cases.json) record per-run measurements and binary hashes.
The [compatibility results](compatibility.json) record separate tests for
both socket families and protocols, truncation, peek, failed reads and
PID or cgroup selection. The [environment](environment.txt) and
[source archive](source.tar.gz) record the benchmark inputs.

Run `make profiler-network-io-test` for the Colima gate. To repeat the
measurements, use the same container settings and run
`python3 benchmarks/profiler_tcp.py --mode io --runs 7` inside the test image.
