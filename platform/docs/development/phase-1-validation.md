# Phase 1 validation

Date: 2026-11-04 (Asia/Jakarta). Scope: opt-in agent metrics MVP, not gateway/storage.

## Implemented behavior

- Prometheus legacy text gauge/counter/untyped scraping with per-target scheduling,
  timeout/response limits, target identity, and explicit unsupported-data rejection.
- Binary OTLP HTTP gauge/sum ingress/export using upstream generated schema, gzip
  receive/response decoding, scalar attributes, preserved resource/scope and values.
- Exact metric-name and point-label filters; bounded item/encoded-byte buffering,
  sample/byte/time batches, and active-series count/canonical-key-byte budgets/TTL.
- Finite, status-aware retries with jitter/Retry-After, partial-success accounting,
  self metrics, downstream-aware readiness, and bounded shutdown drain.
- Explicit opt-in configuration. The existing default files still collect nothing.

## Executed checks

| Check | Actual result |
| --- | --- |
| Rustfmt | Passed |
| Clippy workspace/all targets, warnings denied | Passed natively and in Linux container |
| `make test` | Passed natively: 32 Rust tests plus compiled-process smoke |
| `make docker-test` | Passed Linux arm64: 32 Rust tests, format/lint/build, CLI/HTTP/probe/SIGTERM/SIGINT smoke |
| Model properties | Arbitrary i64 serialization, stable canonical identity under label reorder, arbitrary text without panic |
| Pipeline failure tests | Queue item/byte limits, cardinality/TTL, no partial admission, partial success without retry, permanent/oversized/malformed responses, connection recovery, slow downstream, drop/readiness accounting, shutdown flush |
| `make metrics-test` | Passed twice after fixture import correction; final run includes nonempty gzip and incomplete-body timeout |
| Official upstream chain | Python SDK/exporter 1.45.2 -> Artemis -> Collector 0.164.0 -> official protobuf verifier |
| Upstream assertions | Gauge/counter values, explicit timestamp, labels, resource/scope, name filtering, gzip, invalid/oversized/unsupported input, HTTP body deadline, self metrics |
| `cargo audit --deny warnings --json` | Passed: 0 vulnerabilities, 0 warnings, 201 lockfile packages including workspace/test dependencies |
| Release baseline | Five process runs, each with 1 second warmup and 3 second measured window; 11,999,000 accepted/exported/receiver-verified points including warmup, zero dropped |
| Alloy comparison | Five pairs at each of three sizes, with 8,150,000 sink-verified gauge points per implementation including warmup. [Linux arm64 results](../../benchmarks/results/phase1-alloy-linux-arm64-20261110/README.md) |
| Scrape relabeling | The Linux Docker chain checked that the Collector received the original scrape labels and the configured capture replacement. Rust tests cover rule order, anchored matching, post-relabel collision and input limits. |
| Remote-write output | A Linux arm64 release agent sent a scraped counter to Prometheus 3.15.1. The HTTP fixture checked the v1 headers and identical bytes after a 503. The Prometheus query returned value 7, the exact timestamp and the relabeled series. OTLP ingress returned 404 in scrape-only mode. |
| File log export | The macOS and Linux arm64 process drills queried five durable records after verified TLS forwarding to the gateway and logs backend. They covered initial backfill and tailing, structured JSON attributes, filtering, partial lines, oversized records, rotation, truncation and rejection of a FIFO. |
| Kubernetes CRI input | The local Kind 1.37.0 node produced four containerd frames with stdout, stderr and a split 17,015-byte message. macOS, Linux arm64 and Linux amd64 under Colima emulation queried three CRI records and compared exact nanosecond timestamps, streams and complete bodies. The Flatcar systemd unit also exported all three through its TLS gateway. [Raw input and validation results](agent-collection-evidence/result.json) |
| Journald input | A Flatcar ARM64 systemd agent exported backfill and live messages for one transient service. Killing its journal reader and logging another message exercised restart from the saved cursor. The backend returned all three expected records with exact journal timestamps, unit and priority. The filter removed a fourth record, and stopping the agent removed its child. |

Reproduce the ordinary file drill with `make file-logs-test`. To include fresh
containerd frames, use the existing disposable
[Kind environment](../../deploy/kubernetes/README.md) and its local kubeconfig.

```sh
bash tests/kubernetes/capture_cri_fixture.sh "$artemis_kubeconfig" artifacts/containerd.log
python3 tests/integration/file_logs_export.py target/debug artifacts/containerd.log
```

The journald drill uses a disposable Flatcar guest with native units and a TLS
gateway route for `/v1/logs`. Install the journal drop-in and configure
`logs.journal` with unit `artemis-journal-fixture.service`, name
`flatcar-journal`, `from_beginning = true` and
`exclude = "artemis-journal-filtered"`. Before starting the agent, write one
fixture record with
`sudo systemd-run --unit=artemis-journal-fixture.service --wait --collect /usr/bin/echo artemis-journal-before`.
Use fresh backend state and a temporary test key named
`ARTEMIS_BACKEND_TOKEN` in the gateway environment file with read/write
access to the fixture log tenant. Mark the guest with
`sudo touch /run/artemis-disposable-validation`, then run the drill.

```sh
python3 tests/flatcar/validate_journal.py --ssh-config /path/to/ssh_config flatcar-test-host
```

The drill restarts the agent's journal reader and stops the agent after checking
the results. See the [Flatcar runbook](../../deploy/flatcar/README.md).

The compatibility fixture originally imported Python's `metrics_exporter` module;
the upstream module is singular `metric_exporter`. The fixture was corrected and
the complete real-container chain rerun successfully. Clippy issues in initial
code/test helpers were corrected rather than suppressed.

## Reproducible evidence

- [Upstream result JSON](phase-1-upstream-result.json)
- [Agent log spool result](agent-log-spool-result.json) for file and CRI restart
  recovery, Linux disk-full testing and cross-boot journald replay on Flatcar
- [Dependency audit JSON](../security/dependency-audit-phase1-2026-11-04.json),
  RustSec commit `965bf9ad083b58e6340d65829d85217b18be9290`
- [Release baseline, raw data and manifest](../../benchmarks/results/phase1-linux-arm64-20261104/README.md)
- [Design, limits and delivery contracts](../adr/0004-metrics-agent-pipeline.md)
- [Protocol subsets/deviations](../../COMPATIBILITY.md)

Full local logs remain under ignored `artifacts/phase1-*`. Tests were executed on
macOS arm64 and Linux arm64 in Colima (4 CPUs/4 GiB VM). The benchmark container used
2 CPUs/512 MiB shared by producer, verifier, and child agent; its raw CPU/peak RSS
measurements apply to the child agent's full lifetime. Its short, sequential,
repeated-gauge workload is not a sustained-load capacity recommendation or an Alloy
comparison. See the manifest/source hashes because this repository has no commit yet.

## Metrics OTLP gRPC validation

Run `make metrics-otlp-grpc-test` on Colima. The release test uses
OpenTelemetry Python SDK 1.45.2 with gzip. It verifies shared and separate
agent listeners, independent metrics and trace admission, HTTP/gRPC
backpressure, decoded size limits and rejection of unsupported metrics.

The test kills the agent after successful gRPC admission, then starts the TLS
gateway. The recovered batch reaches the backend over OTLP/HTTP. A Prometheus
query verifies the transformed gauge, cumulative counter, and expected labels.
The backend's direct gRPC listener checks bearer credentials before decode,
enforces tenant isolation and shares its request budget with HTTP. A second
SIGKILL confirms that acknowledged metrics remain queryable after restart.
See the [agent configuration](../../configs/agent.metrics.toml) and
[backend metrics API](../metrics-api.md#otlp-metrics-mapping).

The release drill passed three times on Colima Linux ARM64. The trace SDK
regression and the Prometheus 3.15.1 and Grafana 13.3.0 datasource suite
passed on the same binaries. Grafana verified datasource health and data
frames for both tenants, with 22 instant and three range queries checked
against Prometheus. Both macOS and Linux ARM64 passed 145 Rust tests and
their workspace process suites. The logs, binary image ID and source hashes
are under `artifacts/metrics-otlp-grpc`.

## Kubernetes node log validation

The optional [DaemonSet profile](../../deploy/kubernetes/README.md#node-local-pod-logs)
passed server-side dry run and deployment on Kind 0.33.0 with Kubernetes
1.37.0 and containerd 2.3.4 on Colima Linux ARM64. The collector discovered
three files from a new pod and sent six records through the TLS gateway.
Loki-compatible readback checked the init container, both restart numbers,
stdout and stderr, the 17,015-byte reassembled message, exact CRI timestamps,
and the namespace, node, pod, UID and container attributes. A pod in an
excluded namespace produced no records.

During a gateway outage, the DaemonSet replacement reopened the node spool
and recovered one pending record. The backend returned all six records once
after the gateway resumed. The Linux release fixture also passed source removal
before replay, durable slot reuse under a one-file limit, skipped symlinks,
and retained rotation across a process restart. The Kind probes verified
gateway access from the collector, denial of direct backend access, and
gateway denial from the excluded namespace. The running collector had UID
65532, no effective capabilities, a read-only log mount and a mode-0700 spool.
macOS and Colima Linux ARM64 each passed 147 Rust tests and their workspace
integration suites. The Kubernetes discovery process drill runs on Linux.

Run the filesystem drill via `make docker-test`. Run
`python3 tests/kubernetes/node_logs.py KUBECONFIG READER_TOKEN_FILE`
after deploying the base and DaemonSet in a disposable Kind cluster named
`artemis-node-logs`. Load the local agent and phase 8 fixture images and
prepare the per-node state directory before applying the profile.
Logs and image and binary hashes are under `artifacts/kubernetes-node-logs`.

## Additional scrape relabel actions

The agent supports `hashmod`, `labelmap`, `keepequal` and `dropequal`
in ordered scrape rules. Hashmod uses Prometheus's MD5-derived shard algorithm.
Labelmap reads a snapshot of the incoming labels, so a newly created name
cannot trigger another mapping within the same rule. Source count, regex,
label count and expanded-value budgets continue to apply.

The Linux ARM64 fixture ran a release agent alongside Prometheus 3.15.1.
Both scraped the same endpoint with equivalent rules. It compared the complete
label set, sample value and explicit timestamp after normalizing the distinct
job names. A second run killed the agent after durable admission and checked
the relabeled sample after spool replay. Both runs verified identical payload
bytes across retries and graceful shutdown. The existing transformation and
aggregation spool fixture also passed.

Workspace Clippy and 158 Rust tests passed. Tests cover missing-label equality,
mapping collisions, mapping snapshot behavior, a known shard result, configuration
field validation and label limits. Logs and scripts are under
`artifacts/agent-relabel-actions`. Run the remote-write integration script
with `--relabel` and optionally `--spool` to exercise the reference comparison.

The subsequent case-conversion run adds `lowercase`, `uppercase` and dynamic
replacement targets to the same fixture. It compares simple Unicode casing
for dotted I, sigma, sharp S, Greek ypogegrammeni and a ligature, as well as
capture-expanded label names. Prometheus uses `metric_name_validation_scheme:
legacy` to match the agent's ASCII label-name contract. An invalid expanded
name is skipped. UTF-8 label values are retained.

Both the normal retry run and the SIGKILL spool replay matched Prometheus.
Formatting, workspace Clippy and 159 Rust tests passed. RustSec found zero
vulnerability advisories in the updated lockfile. Two ICU casemap packages
were added for simple mappings. The Linux ARM64 agent grew from 11,433,144
to 11,505,360 bytes, a 72,216-byte increase across these changes. Raw logs,
binary identities and source hashes are under `artifacts/agent-relabel-casing`.

## Classic histogram and summary scraping

The text scraper accepts classic histogram and summary families. It preserves
their component series, timestamps and labels through OTLP scalar metrics or
remote-write float samples. Bucket/count components are cumulative monotonic
sums; observation sums and quantiles are gauges so negative observations are
not incorrectly rejected as decreasing counters. This does not add native
histograms or composite OTLP Histogram/Summary intake.

The release Linux ARM64 fixture scraped two histogram label sets and one summary,
then compared all 16 resulting series with Prometheus 3.15.1 scraping the same
endpoint. It also compared histogram quantiles, the sum/count ratio and a summary
quantile. Both normal retry and durable replay passed. The durable case killed
the agent after admission while exports returned 503, disabled the scrape source,
then recovered all 16 samples from the spool. Replayed compressed bytes matched
the initially refused batch. Both processes stopped cleanly after verification.

The fixture uses canonical numeric boundary labels. Artemis preserves the source
spelling rather than applying [Prometheus 3 label normalization](https://prometheus.io/docs/prometheus/latest/migration/#le-and-quantile-label-values).
Malformed boundaries, negative counts, late metadata, input limits and label
collisions after relabeling have regression tests. Model tests round-trip all
components through both export protocols, including negative sums and quantiles.
Formatting, workspace Clippy and all 163 Rust tests passed. No dependency changed.

Run `tests/integration/scrape_distributions.py AGENT PROMETHEUS` and repeat with
`--spool` using executables for the same host architecture. The recorded container
recipe, build/check logs, reference output, image identity and source hashes are
under `artifacts/agent-classic-distributions`. The container uses two CPUs,
512 MiB memory, no external network, a read-only filesystem and no capabilities.

## OTLP histograms

The agent now accepts explicit-bound OTLP histograms over HTTP and gRPC and
preserves their typed form through processing, export and durable replay.
Delta and cumulative temporalities are accepted by the agent. Positive scaling
updates boundaries and statistics together. Sum aggregation requires matching
boundaries and observation intervals. Shared validation rejects malformed counts,
boundaries, timestamps, flags and exemplars before filtering. The backend accepts
cumulative histograms and projects them to queryable classic components with
bounded expansion. See the [mapping and limits](../metrics-api.md#otlp-metrics-mapping).

The OpenTelemetry Python SDK 1.45.2 gRPC fixture records three observations,
converts milliseconds to seconds, then kills the agent before the TLS gateway
starts. After spool recovery, the backend returns the expected four cumulative
buckets, count, sum, min/max and median. Another SIGKILL restarts the backend and
verifies those queries again. A malformed histogram following a valid gauge is
rejected atomically through agent and backend ingress. The existing authentication,
tenant isolation, decoded-byte limits and shared-listener checks also pass.

The HTTP SDK fixture sends different distributions for two tenants through the
gateway. Twelve aggregate/bucket/quantile queries match equivalent classic series
written to Prometheus 3.15.1. Grafana 13.3.0 renders four checked histogram frames,
including different medians for the two tenants. The full previous suite of 96
instant and 28 range reference expressions, five vector-match errors and three
ranking errors passed on the same metrics binary.

Native formatting, workspace Clippy and 169 Rust tests passed. New tests cover
typed round trips, series identity, filters, unit conversion, aligned aggregation,
overflow, invalid boundaries/counts, projected point/series/byte limits, optional
statistics, stale markers and checkpoint recovery. No dependency changed.
The Linux SDK recovery fixture ran without capabilities, external networking or
root privileges, with two CPUs and 512 MiB memory. Raw logs, source hashes, images
and reproducible scripts are under `artifacts/otlp-histograms`. All disposable
Compose services and volumes were removed after the Grafana check.

This work does not add exponential histograms, native Prometheus histogram
records, OTLP summaries, backend delta accumulation or backend exemplar storage.
The scalar projection retains nanosecond timestamps and integer counts within
the documented backend range. It does not synthesize stale markers when bucket
layouts change. No throughput or memory superiority is claimed from these tests.

## Original MVP boundaries

The gaps below describe the initial Phase 1 baseline. The
[completion audit](completion-audit.md) tracks the current state.

No hosted CI or Linux amd64 run, image vulnerability scan, full protocol conformance,
Alloy comparison, long-duration/adversarial RSS test, custom CA/mTLS test, persistent
buffer, runtime reload, histogram/summary, gRPC/JSON, relabeling, or remote write.
There is no durable acknowledgement, TLS server, authentication, tenant isolation,
metrics database/query API, or Grafana data source. Those boundaries remain explicit
in the roadmap rather than represented by placeholder services.

Next milestone: Phase 2 gateway, beginning with authenticated metrics routing and
tenant-derived request/rate/queue limits, with wrong-credential, spoofing, isolation,
overload, retry, and shutdown tests.
