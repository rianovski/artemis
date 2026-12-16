# Process lifecycle probe measurements

Seven paired runs compared 160 consecutive fork, exec and wait cycles with
and without the lifecycle probe. The worker used one pinned CPU. The driver
alternated case order, retained all 2,240 cycle durations and matched all
1,120 captured child lifecycles to the worker's fork events.

| Measurement | Baseline median | Capture median | Median paired change |
| --- | ---: | ---: | ---: |
| Workload wall time | 34.94 ms | 38.61 ms | +3.68 ms |
| Parent process CPU | 8.45 ms | 9.87 ms | +1.49 ms |
| Child process CPU | 26.07 ms | 28.26 ms | +2.37 ms |
| Cycle p95 | 277.83 µs | 309.50 µs | +10.08 µs |

Each capture retained 481 records. The collector's median setup time was
7.26 ms, median process CPU before output was 9.64 ms and median peak RSS
was 24.88 MiB. Collector CPU and RSS include loading and setup and exclude
kernel map memory. These measurements cover a short sequential burst in the
recorded Colima VM.

The [raw cases](cases.json) include per-run counters and binary hashes. The
[compatibility results](compatibility.json) cover PID and cgroup selection,
ring pressure, the userspace cap, privilege drop and Flatcar execution. The
[environment](environment.txt) and [source archive](source.tar.gz) describe
the benchmark inputs.

Run `make profiler-process-test` for the Colima gate. To repeat the paired
workload, use the same container settings and execute
`python3 benchmarks/profiler_process.py --runs 7` inside the test image.
