# Outbound TCP probe measurements

Seven paired runs compared 256 sequential IPv4 loopback connections per
worker with and without the probe. The worker used one pinned CPU and
connected to a fresh listener in the same network namespace. The driver
alternated case order and retained all 3,584 connection durations. It
verified the destination, outcome and process identity for all 1,792
captured connections.

| Measurement | Baseline median | Capture median | Median paired change |
| --- | ---: | ---: | ---: |
| Workload wall time | 1.80 ms | 3.20 ms | +1.40 ms |
| Workload process CPU | 1.80 ms | 3.20 ms | +1.40 ms |
| Connect p95 | 11.79 µs | 16.92 µs | +5.04 µs |

The collector's median setup time was 10.33 ms, median process CPU before
output was 10.69 ms and median peak RSS was 24.88 MiB. Collector CPU and
RSS include loading and setup and exclude kernel map memory. The paired
changes describe short loopback connections in the recorded Colima VM.

The [raw cases](cases.json) record per-run measurements and binary hashes.
The [compatibility results](compatibility.json) record separate tests
for IPv6, refusal, PID and cgroup isolation, sampling and map pressure.
The [environment](environment.txt) and [source archive](source.tar.gz)
record the build inputs. Run `make profiler-tcp-test` for the Colima gate.
To repeat the measurements, use the same container settings and run
`python3 benchmarks/profiler_tcp.py --runs 7` inside the test image.
