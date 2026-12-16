# Off-CPU scheduler probe measurements

Seven paired runs compared a single Python worker with and without the Artemis
scheduler probe. Each worker performed 256 requested 5 ms sleeps on one pinned
CPU. The capture ran for one second with kernel stacks enabled. The driver
alternated case order and retained all 3,584 wake durations.

| Measurement | Baseline median | Capture median | Median paired change |
| --- | ---: | ---: | ---: |
| Workload wall time | 1,574.62 ms | 1,575.45 ms | +3.63 ms |
| Workload process CPU | 12.29 ms | 14.13 ms | +2.46 ms |
| Wake p95 | 6.419 ms | 6.424 ms | −0.004 ms |

The seven captures accounted for 1,146 completed wait intervals across 3,838
observed scheduler switches. The collector's median setup time was 17.79 ms,
median process CPU was 21.14 ms, and median peak RSS was 24.75 MiB. Process CPU
and RSS include BTF loading and setup and exclude kernel map memory. The wake
measurements include Linux timer and scheduler behavior. This workload bounds
the comparison to short voluntary sleeps in the recorded Colima environment.

The [raw cases](cases.json) include the measurements, counters and binary
hashes. The [compatibility run](compatibility.json) records separate kernel
tests for cross-CPU thread attribution, stack frames, map pressure,
cancellation and target exit. The [host manifest](environment.txt) and
[source archive](source.tar.gz) record the build inputs and environment.

Reproduce the functional gate with `make profiler-offcpu-test`. Run the paired
workload inside that test image using the same resource and capability settings
and `python3 benchmarks/profiler_offcpu.py --runs 7`.
