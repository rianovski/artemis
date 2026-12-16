# Phase 4 CPU collector measurements

Linux aarch64, 2026-11-05. All 30 measured cases passed exact final-state checks:
five independent repetitions, one/two worker threads, and control/49/99 Hz modes.
The calibration is retained separately and excluded. Each worker performs
1,040,000,000 volatile uint64 recurrences; measured work totals 46.8 billion
operations across the 30 cases, excluding warmups/calibration. No measured case
failed or was omitted. All 20 sampling cases have known user frames, the expected
worker identities, no user-stack failures and no aggregation drops.

## Observed changes

Values below summarize five paired changes, each against the same worker-count
control in that repetition. Mode order rotates and worker-count order alternates.
Negative changes remain visible; they are not evidence that profiling accelerates
the workload. These small observations do not resolve overhead from host/VM noise.

| Workers | Requested Hz | Paired wall change %, median (min–max) | Paired CPU change %, median (min–max) | Samples, median | Collector CPU ms before output, median | Collector process peak RSS MiB before output, median |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 49 | +0.096 (-0.495–+0.582) | +0.095 (-0.098–+0.266) | 98 | 12.55 | 2.29 |
| 1 | 99 | +0.062 (-1.053–+0.481) | +0.110 (-0.022–+0.394) | 198 | 12.68 | 2.29 |
| 2 | 49 | -0.327 (-0.955–+0.156) | -0.007 (-0.293–+0.210) | 199 | 12.55 | 2.29 |
| 2 | 99 | -0.279 (-1.051–+0.269) | +0.107 (-0.293–+0.322) | 404 | 12.91 | 2.29 |

Control work elapsed medians are about 1.996 s for one worker and 2.054 s for
two. The latter consumes about 4.088 process CPU seconds. The sampled cases run
for eight seconds, covering the complete finite work plus idle wait; the target
remains alive until the collector finishes. Sample counts are observations, not
promises of an exact rate. No p99 or confidence-bound claim is made from five
paired timings, and observed ranges are not an upper bound on production overhead.

Collector CPU/RSS cover initialization, polling and map retrieval before final
diagnostic serialization/output/exit. Most probe execution occurs in interrupted
tasks/IRQ context and is outside collector process CPU. Paired target perturbation
also includes VM/host scheduling and frequency variation. This is not isolated
total-kernel CPU attribution.

**Process RSS is not total collector memory.** The configured stack map alone has
8,323,072 bytes of value capacity, plus hash/map/program/kernel metadata outside
process RSS. Actual charged cgroup/kernel-map peak memory was not measured in the 30-case CPU
experiment. Do not use the 2.29 MiB process RSS as a complete memory-sizing figure.

A separate [live Colima cgroup observation](supplementary-memory/default.json),
made from the VM host outside the collector cgroup after attach/privilege drop,
recorded 9.09 MiB charged current memory and 9.45 MiB peak with default maps. The
[reduced 1-row/64-stack configuration](supplementary-memory/reduced.json) recorded
0.59 MiB current and 3.84 MiB peak. This is one observation per configuration,
including anonymous/file/kernel charging; shared RSS pages can be charged elsewhere.
It is not isolated map allocation or a production sizing bound. Raw memory.stat,
image ID and the checksummed observer source are retained separately from CPU trials.

## Environment and scopes

- Apple M5 host, 24 GiB RAM, Darwin 27.0.0; four-vCPU Colima VZ VM, Ubuntu
  24.04.4, Linux 6.8.0-117-generic aarch64, cgroup v2. Actual hardware/tool/image
  facts are in [environment.json](environment.json). Physical storage type is unknown.
- Rust 1.99.1 release/thin LTO/one codegen unit; Clang 14.0.6; frame pointers
  preserved and sibling-call optimization disabled in the workload. This does not
  test arbitrary language/JIT/native unwinding or general symbolization.
- Target: separate thread-count CPU quota, 128 MiB, 32 PIDs, no capabilities.
  Collector: separate one-CPU/256 MiB/16-PID budget and shared target PID namespace.
  It bootstraps with BPF/PERFMON/SETUID/SETGID, then runs UID 65532 with empty
  capability sets. Both use read-only root, no networking and default seccomp.
- Python controller runs on the host, outside both VM container budgets. No
  concurrent task builds or unrelated workload containers ran during measurement.
  Host background activity is uncontrolled, cores are not pinned and caches are warm.
- Ten million warmup operations precede target readiness. An independent logarithmic
  modular-arithmetic implementation verifies every final state. Work starts only
  after collector attach and privilege drop; startup/observer delay is separate.
  No native kernel policy settings were changed.

## Evidence and reproduction

[Manifest](manifest.json), [all repetitions and min/median/max](summary.json),
[frozen source hashes](source-manifest.json), and [harness protocol](../../profiler.md).
Every case retains warmup/work/checksum states, capture/stack data, readiness and
sanitized actual container limits/image IDs. Every frozen archive/per-file hash
was verified against that archive. Current worktree sources may have advanced.
Actual image IDs match the initial manifest and recorded source files stayed
unchanged throughout measurement.

```sh
make profiler-test
make profiler-benchmark PROFILER_BENCHMARK_OUTPUT=artifacts/profiler-run
```

These results do not prove zero overhead, performance superiority over another
profiler, maximum capacity, production sizing, other kernels/amd64, Flatcar or
Hyper-V. Broader probes, profile export/symbolization and agent integration remain
in [the full-project audit](../../../docs/development/completion-audit.md).
