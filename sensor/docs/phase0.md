# Phase 0 — groundwork (2026-10-26)

## Done

- Repository `artemis-sensor` on git (observability), Cargo workspace:
  - `crates/contract`: the metric contract, compiled in from
    `contract/metrics.json`.
  - `crates/compare`: `artemis-compare`, the release gate.
  - `crates/agent`: the agent binary's shape. Collectors start in phase 1.
- Static musl build from macOS with `rust-lld`, plus `cargo zigbuild` for
  crates with C code (`scripts/build.sh`). The image is `FROM scratch`, built
  on jump2 (`scripts/build-image.sh`).

## The contract

`contract/metrics.json` was generated from what Artemis Insight'
`internal/artemis` queries, checked against the hub's Prometheus for
lab-k3s. It lists 115 metrics. Each entry gives the producer, the kind,
the labels every series must carry, and the key the compare tool groups by.

| Producer | Metrics |
|---|---|
| `cluster` (kube state, Kubernetes events) | 42 |
| `integrations` (PostgreSQL, Redis, Kafka, RabbitMQ, synthetics) | 38 |
| `node` (cAdvisor-style containers, node-exporter-style host, pod tags) | 20 |
| `node:flows` | 8 |
| `module:kubescape` | 6 |
| `module:security` (Tetragon) | 1 |

Not in the list, because the agent does not produce them:

- `traces_span_metrics_*` and `traces_service_graph_*`. The hub derives them
  from spans; the agent must deliver the spans.
- `unified_slo:*`, a hub recording rule.
- `st_*`, names the backend gives to `pg_stat_statements_*`.

Logs must keep `source`, `namespace`, `pod`, `service_name`, `cluster`,
`project` and `env`.

Two things the hub data showed:

- The Prometheus metadata calls every series a gauge, counters included,
  because the OTLP conversion drops the type. The contract takes the kind
  from the `_total` suffix; the backend uses `rate()` on those anyway.
- Today's node-exporter metrics come from **one node only**
  (`node-drsmoke01`, where the agent DaemonSet runs). A shadow run must
  compare like with like: use `--match 'node="node-drsmoke01"'`.

## The compare tool

```bash
artemis-compare --prometheus http://127.0.0.1:19190 \
  --baseline lab-k3s --candidate lab-k3s-next [--producer node] [--match …]
```

Every query is evaluated at one moment, so both sides see the same samples.

- Gauges are compared by their sum per key, counters by their 5-minute rate.
  The default tolerance is 5 %.
- A metric fails when it is missing, when a series lacks a contract label,
  when a key group is missing, or when a value is outside the tolerance.
- Exit status 1 on any failure.

Checks run on 2026-10-26:

- lab-k3s against itself: 115 metrics, 0 failed, twice in a row.
- Against `lab-k3s-next`, which has no data yet: every metric is
  reported missing.
- A full run takes about 55 s.

## Kernels and cgroups (lab-k3s, all 15 nodes)

A one-shot read-only pod per node checked `/sys/kernel/btf/vmlinux` and the
cgroup mode, and was deleted afterwards.

- **BTF is present on every node**, including Ubuntu 20.04 (5.4) and Rocky 8
  (4.18). eBPF with CO-RE works everywhere, so no BTFHub files are needed
  here.
- **The cgroup mode is mixed**: v1 on 6 nodes (Ubuntu 20.04 and Rocky 8), v2
  on 9. The container collector must read both from the first release.
- The 4.18 kernels are RHEL backports. Phase 3 checks each eBPF feature
  (ring buffer, the tracepoints it uses) at start and falls back to the perf
  buffer where one is missing.

## Still open

- A CI pipeline for this repository. The build runs locally for
  now; the definition is set up with phase 1, once there is an image to
  publish.
