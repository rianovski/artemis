# UDP DNS probe measurements

Seven paired runs compared 256 sequential IPv4 UDP DNS round trips per
worker with and without the probe. The worker used one pinned CPU and a
loopback responder in the same network namespace. The driver alternated
case order and retained all 3,584 round-trip durations. All 1,792 captured
responses matched the resolver and requesting process and had no pending
or lost events.

| Measurement | Baseline median | Capture median | Median paired change |
| --- | ---: | ---: | ---: |
| Workload wall time | 7.55 ms | 14.55 ms | +7.00 ms |
| Workload process CPU | 2.54 ms | 5.47 ms | +3.05 ms |
| Round-trip p95 | 33.29 µs | 86.83 µs | +47.25 µs |

The collector's median setup time was 329.17 ms, median process CPU
before output was 30.32 ms and median peak RSS was 25 MiB. These include
loading and attaching three programs. CPU and RSS also include detach
and exclude kernel map memory. The workload measurements exclude setup
and describe short DNS bursts over loopback in the recorded Colima VM.

The [raw cases](cases.json) record per-run measurements and binary hashes.
The [compatibility results](compatibility.json) cover IPv6, truncation,
base RCODE, PID and cgroup scoping, incorrect peers and IDs, ambiguity,
late responses, pending map pressure, and kernel and userspace output
limits. The [environment](environment.txt) and [source archive](source.tar.gz)
record the build inputs.

Run `make profiler-dns-test` for the Colima gate. To repeat the measurements,
use the same container settings and run `python3 benchmarks/profiler_dns.py --runs 7`
inside the test image.
