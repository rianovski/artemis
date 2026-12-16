# Phase 7 profiling backend progress

`artemis-profiles` accepts CPU, allocation and live-heap pprof. It stores the original protobuf by tenant, resolves embedded functions and inline frames, and serves raw downloads, time ranges, per-stack comparisons and unary Connect queries. See the [API](../profiles-api.md) and [storage ADR](../adr/0012-profile-journal-and-symbols.md).

| Verification | Local evidence |
| --- | --- |
| Rust | Workspace formatting, all-target/all-feature Clippy and 128 Rust tests passed on macOS. The profiles crate exercises malformed pprof, gzip, unknown fields, inline frame order, relocated addresses, retry deduplication, journal replay and retention. |
| Native API | Two CPU captures and a heap capture from the Go 1.27.1 runtime passed raw upload, gzip Connect protobuf/JSON ingestion, byte-for-byte protobuf download, nanosecond bounds and signed comparison. The fixture checked CPU, live-heap and allocation sample types and rejected an invalid batch atomically. |
| Pyroscope | Four query results on the same inputs matched Pyroscope 2.4.3 v1 for the total and self value of the named application function. CPU diff returned the same two input totals. The allocation fixture sets `__delta__=false` on both engines to compare the input snapshot values directly. |
| Grafana | Grafana 13.3.0 with Pyroscope plugin 13.0.8 passed health for two datasource credentials. Three backend queries returned six frames with expected function names and positive series values. The other tenant's profiles stayed out of the results. |
| Linux recovery | The hardened runtime recovered the original profile and ID across SIGKILL and replacement on a named volume. The process smoke also verified two tenant profiles after a torn WAL tail, an append ENOSPC fault and a checkpoint ENOSPC fault. Offline compaction retained the accepted data. |
| Paired service benchmark | Thirty Artemis/Pyroscope v1 cases verified 27,840 recovered profiles and 4,800 timed CPU and heap graph results. The report records the native ACK and Pyroscope block-publication boundaries separately. [Report and raw results](../../benchmarks/results/phase7-profiles-linux-arm64-20261109/README.md) |

`make profiles-test` runs the full Go fixture, reference, Grafana and Linux fault checks. The pinned versions, image IDs and logs are in the [recorded result](phase-7-result.json).

`make profiler-pprof-test` runs real Linux eBPF CPU and off-CPU captures through
pprof upload, forced backend restart, raw download, native query and Connect
flamegraph. It checks totals against the capture summary and checks a known
function in each profile. Go pprof read the same files and Pyroscope 2.4.3
returned the same totals with the embedded functions. Grafana 13.3.0 returned
a flamegraph and series frame for each. See the [recorded result](profiler-pprof-result.json).
External debug-symbol lookup, additional profile types and broader Pyroscope
endpoints remain in the [completion audit](completion-audit.md).

`make agent-profiles-test` exercises scheduled CPU and off-CPU captures with a
capability-free agent, TLS upload, response loss after commit, and shutdown
cancellation. The [agent pipeline result](agent-profile-pipeline-result.json)
also records native systemd capture after target restart and Flatcar reboot.

## Shared library symbols

The eBPF collector resolves sampled addresses in the main ELF and shared
libraries whose executable mappings match before and after capture. It
opens file descriptors within the target filesystem and checks device and
inode. It parses sampled modules once after dropping privileges and emits
module paths and build IDs in pprof. See the [collector API](../profiles-api.md#upload-an-ebpf-capture).

The final Linux ARM64 build ran four real captures on Colima kernel
6.8.0-117-generic. The two shared-library captures recorded 192 CPU samples
and 758 completed off-CPU intervals. The backend preserved the profiles
across SIGKILL and WAL replay. The native queries and Connect flamegraphs
returned `artemis_shared_spin` and `artemis_shared_wait` with the expected
totals. Go pprof verified the shared object's build ID and the main ELF's
mapping order. Pyroscope 2.4.3 returned the same totals for the two captures.
Grafana 13.3.0 returned a flamegraph and time-series frame for each capture.
The collector wrote the profiles as UID 65532 with no effective capabilities.

The capture summaries, raw profiles, reference output and Linux Clippy log
are under `artifacts/profiler-shared`. Kernel symbolization and external
debug-symbol lookup remain in the completion audit.

## Go goroutine and thread creation snapshots

The profiling backend accepts the Go runtime's `goroutine/count` and
`threadcreate/count` pprof types through native and Connect ingestion. Go
1.27.1 on Linux ARM64 generated two goroutine snapshots with eight and twelve
waiting workers. The native comparison attributed the increase of four to
`main.goroutineFixture`. The fixture also checked raw downloads, retry
deduplication and tenant isolation.

Artemis and Pyroscope 2.4.3 returned the same totals for both new profile
types. Grafana 13.3.0 returned a flamegraph and a series frame for each.
The release runtime recovered both snapshots and the CPU control profile
after SIGKILL and container replacement. All 153 workspace Rust tests passed.
The fixture output, raw profiles and recovery evidence are under
`artifacts/go-runtime-profiles`. [Profiles API](../profiles-api.md#go-goroutine-and-thread-creation-snapshots)
