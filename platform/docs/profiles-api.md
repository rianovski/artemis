# Profiles API

Run the single-node profiling backend with a private data directory and a bearer credential.

~~~sh
cargo build --locked -p artemis-profiles
cp configs/profiles.example.toml configs/profiles.toml
target/debug/artemis-profiles --hash-token < token.txt
target/debug/artemis-profiles --config configs/profiles.toml
~~~

Put the generated verifier in the TOML file. The data listener defaults to loopback port 9015 and requires explicit opt-in for a remote bind. The admin listener stays on loopback port 9016 and exposes GET /healthz, /readyz and /metrics. Terminate TLS and enforce connection limits at the ingress proxy when using a remote bind.

Every data request uses Authorization: Bearer. Each verifier grants read, write or read_write for one tenant. An optional X-Scope-OrgID must match that tenant. The server applies global and per-tenant concurrency limits before reading the body.

## Native endpoints

| Method and path | Request and response |
| --- | --- |
| POST /api/v1/profiles | A raw or gzip pprof body with application/octet-stream or application/x-protobuf. Provide query parameters name and service_name, plus optional label.NAME parameters. The response contains inserted, either 1 for a committed record or 0 for a duplicate. |
| GET /api/v1/profiles | Supply start_ns and end_ns and optionally selector and limit (1–256). The response contains profiles ordered by timestamp and ID and a truncated flag. |
| GET /api/v1/profiles/{id} | Download the original protobuf wrapped in gzip, including any unknown protobuf fields. |
| POST /api/v1/profiles/query | Submit startNs, endNs, profileTypeID and optional labelSelector as JSON. Receive the number of matching profiles, the total and root-to-leaf stack values. |
| POST /api/v1/profiles/compare | Submit baseline and comparison objects in the query format with the same profileTypeID. The response contains each total and signed comparison-minus-baseline values per stack. |

Native ranges are half-open and use Unix nanoseconds. The upload preserves the timestamp inside the profile. Nanosecond metadata and integer sample totals use decimal strings in JSON. For example, the CPU type ID from a Go runtime profile is process_cpu:cpu:nanoseconds:cpu:nanoseconds. The list response reports the type IDs for every profile. Selectors use brace-delimited label matchers with =, !=, =~ and !~. Values are double-quoted strings with JSON escaping. Regexes match the entire label value. A missing label matches as an empty string.

Supported sample types include CPU, off-CPU (`off_cpu` or `offcpu`) and wall-clock nanoseconds, Go block and mutex profiles (`contentions` count, `delay` nanoseconds), sample counts, allocation and live-heap objects, and allocation and live-heap bytes. The query layer adds the incoming sample values as provided. Send interval values when aggregating allocation rates across captures. Profiles use embedded pprof function and inline line tables to resolve symbols. Unresolved locations retain their module, build ID and address, with file-relative normalization where the mapping provides enough information.

### Go goroutine and thread creation snapshots

Upload binary pprof snapshots from `runtime/pprof.Lookup("goroutine").WriteTo(w, 0)`
or `runtime/pprof.Lookup("threadcreate").WriteTo(w, 0)`. With upload names
`goroutine` and `threadcreate`, the datasource lists
`goroutine:goroutine:count:goroutine:count` and
`threadcreate:threadcreate:count:threadcreate:count`.

A goroutine snapshot counts stacks present at capture time. To see growth,
compare time ranges or selectors that isolate one snapshot each. A query
spanning several snapshots sums their counts. The `threadcreate` snapshot
records stacks that led to OS thread creation. The Go runtime can emit entries
without function names, which Artemis preserves as unresolved frames.
[Go runtime/pprof](https://pkg.go.dev/runtime/pprof#Profile)

## Upload an eBPF capture

On Linux, pass `--pprof` to the CPU or off-CPU collector. It writes gzip pprof
to stdout and a JSON capture summary to stderr after dropping privileges.
Use a write credential for the native endpoint. The header file in this
example contains the Authorization header and is readable only by its owner.

~~~sh
umask 077
artemis-profiler --pid "$pid" --duration 5 --pprof > cpu.pb.gz &&
  curl --fail-with-body --header @profile-writer.header \
    --header 'Content-Type: application/octet-stream' --data-binary @cpu.pb.gz \
    'http://127.0.0.1:9015/api/v1/profiles?name=ebpf_cpu&service_name=checkout'
~~~

For blocked time, add `--off-cpu`, write to a separate file, and upload with
`name=ebpf_off_cpu`. Those upload names produce
`ebpf_cpu:cpu:nanoseconds:cpu:nanoseconds` and
`ebpf_off_cpu:off_cpu:nanoseconds:off_cpu:nanoseconds`. Each also has a
`samples:count` series. The CPU time is an estimate based on the requested
sample frequency. Off-CPU nanoseconds sum observed completed intervals and
can exceed wall time across threads. Sampling below one million ppm retains
observed intervals without extrapolating to unobserved intervals.

Raw downloads carry native instruction addresses and per-sample host and
namespace PID/TID labels. The collector resolves function names in the
target's main executable and file-backed ELF shared libraries when their
executable mappings match before and after capture. During setup it opens
library files within the target filesystem and verifies their device and
inode. It parses each sampled module at most once, after dropping privileges.
It emits the module path and build ID where available. Resolution is bounded
to 32 open modules, 16 MiB per ELF and 64 MiB of ELF input per capture.
The collector also caps retained symbol names and entries across modules.
An unavailable module or symbol leaves the original address in the profile.
Kernel frames currently carry addresses. A missing stack gets an explicit frame. Combined stacks
deeper than 128 frames retain their leaf end, and the summary reports the
truncation. Captures with no recorded samples or beyond the pprof location
or byte limits exit with an error. The default JSON diagnostic has kernel
loss counters and stack IDs. See [eBPF permissions and limits](ebpf-kernel-compatibility.md).

## Scheduled agent capture

Enable the optional `[profiles]` section with up to four Unix socket targets.
Each target has a `kind` of `cpu` or `off_cpu`, a `service_name`, an interval
and a capture timeout. The agent connects on startup and at each interval.
The helper returns one gzip pprof profile and closes the connection. The
agent reads up to 1 MiB and checks the profile type before uploading.
See the [example config](../configs/agent.profiles.toml).

The exporter uses the exact `/api/v1/profiles` endpoint and a bearer token
from `exporter_token_env`. Remote destinations require HTTPS. Optional
`exporter_ca_file` adds a CA bundle. Plain HTTP requires
`allow_local_http = true` and a loopback IP literal.

Each target keeps one capture or upload in flight. An upload can make up to
three attempts, using the same bytes each time. Both a new and a duplicate
backend acknowledgement count as a successful export. After the retry
budget, the agent counts the failure and releases the in-memory profile.
The collector cancels an unfinished capture on agent disconnect. Shutdown
drains completed captures up to the agent's shutdown deadline.

The agent publishes capture and export counters at `/profiles/metrics`.
Readiness reports a failed target until its next successful upload. Profile
settings require an agent restart. For the socket units and capability
separation, see [periodic profiles on Flatcar](../deploy/flatcar/README.md#periodic-ebpf-profiles).

## Pyroscope Connect

The HTTP service accepts unary Connect POST requests using application/proto or application/json. A supplied Connect-Protocol-Version must be 1. The following operations are available.

- push.v1.PusherService/Push accepts up to 256 profiles per batch (4 MiB) with a __name__ and service_name label per series. Like Pyroscope it reads and drops `__delta__` (no delta computation is done; senders such as artemis-sensor send `__delta__="false"`). The server returns only after durable admission. It derives its own ID from the canonical label set and original protobuf bytes. Client IDs are accepted as metadata on the wire and do not affect identity.
- querier.v1.QuerierService/ProfileTypes, LabelNames, LabelValues and Series provide discovery over retained profiles. As in Pyroscope, every stored profile appears once per sample type with `__profile_type__`, `__type__`, `__unit__`, `__period_type__`, `__period_unit__` and `__service_name__` added, which matchers may name (Grafana scopes discovery with `{__profile_type__="…"}`). For these methods, a zero start and end select all retained timestamps.
- SelectMergeStacktraces returns the flame graph format with per-level offsets, totals, self values and name indexes. Diff returns the paired flame graph representation for matching types. Both accept maxNodes and use the same threshold rule for ties.
- SelectSeries returns the per-step sum or average. It accepts groupBy labels and a top-series limit. Step is measured in seconds and timestamps are reported in milliseconds.

Connect query ranges use inclusive Unix millisecond endpoints. The service supports ordinary CPU, off-CPU and memory graph and series queries through the Grafana datasource. Span filters, asynchronous queries, heatmaps, exemplars, merged pprof exports, legacy multipart SDK ingestion and gRPC are outside the current API. The [pinned Pyroscope schema](https://github.com/grafana/pyroscope/blob/v2.4.3/api/querier/v1/querier.proto) defines additional formats and operations.

## Storage limits and lifecycle

A profile may be up to 1 MiB before and after decompression. The server accepts at most 4 MiB per push and enforces bounded tables, samples, frames and label counts. It rejects profiles older than the stored retention floor or more than five minutes in the future. Each tenant may retain up to 4,096 profiles or 32 MiB of accounted data. Global limits are 8,192 profiles and 96 MiB. Aggregation selects at most 1,024 profiles or 32 MiB of protobuf and applies a frame visit and response size budget.

A successful push follows a synced WAL append. The service checkpoints retained profiles by tenant and hour using Zstandard and persists a monotonic retention floor. Startup replays the journal and advances retention before readiness. Scheduled compaction advances the floor during service operation. A poisoned journal or storage failure makes the instance unready. Use --compact with exclusive access to the stopped service's data directory.

Run make profiles-test for Go runtime fixture ingestion, Pyroscope/Grafana checks and Linux crash and disk-full tests. The test stack uses a private Compose network with pinned images. See [ADR 0012](adr/0012-profile-journal-and-symbols.md).
