# CPU collector perturbation experiment

Run the actual Linux eBPF kernel checks first, then measure on an otherwise idle
Docker host. This experiment compares a finite CPU workload with no collector,
49 Hz and 99 Hz requested sampling. It does not compare languages or establish
the overhead of every future probe.

```sh
make profiler-test
make profiler-benchmark PROFILER_BENCHMARK_OUTPUT=artifacts/profiler-run
```

The coordinator refuses an existing output path or unrelated active containers.
It creates/removes only uniquely named test containers. Each target has a separate
cgroup with one CPU quota per worker, 128 MiB and 32 PIDs. The collector gets one
CPU, 256 MiB and 16 PIDs, sharing the target PID namespace. The Python controller
runs on the host, outside both VM container budgets. Caches remain warm and cores
are not pinned; host background activity is uncontrolled.

The native fixture performs a fixed count of volatile unsigned-64 affine
recurrences per worker. An independent logarithmic Python computation verifies
every final state modulo 2^64. Ten million warmup operations precede readiness.
A separate excluded calibration chooses one iteration count targeting about two
seconds on one worker; that count remains fixed across all measured modes/runs.
One/two workers execute with actual POSIX threads; their CPU time is measured with
the process CPU clock and their elapsed work with the monotonic clock, including
thread creation/join. These are synthetic known-frame-pointer loops.

An optional collector readiness event is emitted after all attachments and
privilege drop. Only then does the controller release the workload. After reporting
its work, the target stays alive until collection finishes so pidfd lifetime checks
remain meaningful. Work must fit inside less than half the eight-second capture
window; a slow/contended trial fails rather than presenting partial coverage as a
measurement. Setup/observer startup are recorded separately from target work.

Each of five repetitions runs all modes for each worker count. Mode order rotates
and worker-count order alternates. Every case verifies states, samples, thread/
process identity, frames, capability drop, clean exit and zero aggregation drops.
Any failure preserves logs and terminates the experiment. All existing source
hashes must remain unchanged during measurement. Actual container image IDs must
match the initial manifest, preventing silent mutable-tag mixing.

The collector reports process CPU and its own peak RSS before final diagnostic
serialization/output. That scope includes initialization, sampling wait/pidfd
polling and map retrieval, but excludes final serialization/write/exit. Its CPU
does not include most kernel probe work charged to interrupted tasks or IRQ
context. Paired target wall/CPU changes are observations that include sampling
perturbation and host/VM noise; negative changes are retained rather than clamped.
These data are not an isolated measurement of total kernel CPU overhead.

`summary.json` retains every repetition plus min/median/max. Each profile's change
is computed against the same worker count's control in that repetition. Do not
pool observations, choose only the fastest run, claim a statistically established
speedup from five noisy pairs, or call an unresolved difference zero overhead.
Raw work/capture/container/readiness records, compiler/package/environment/image
facts, source archive and hashes support reproduction. No cold-cache, maximum
capacity, arbitrary-language unwinding or production-sizing claim is made.
