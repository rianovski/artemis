# Phase 2 — the cluster component (2026-10-26)

## What it is

`artemis-sensor cluster`: one replica per cluster (`deploy/shadow-cluster.yaml`),
reading what only needs saying once. It replaces today's
`artemis-cluster-state` (kube-state-metrics + Alloy), `artemis-integrations`
(Alloy with its postgres, redis and blackbox exporters and
database_observability) and `k8s-events-exporter`.

| Part | Today | Rust |
|---|---|---|
| Kubernetes object state | kube-state-metrics v2.17, 14 resource kinds, ≈ 29,500 series | the same 145 names and labels, from paged lists of the API server's cache (`kstate.rs`) |
| Kubernetes events | k8s-events-exporter (Go) | `events.rs`: same series, masking and limits |
| Synthetic checks | blackbox_exporter, 8 targets | `synthetics.rs`: HTTP and TCP/TLS probes with blackbox's 22 metric names |
| Redis | redis_exporter | `redis.rs`: INFO, command stats, latency percentiles and histogram, keyspace, slowlog, CONFIG |
| PostgreSQL metrics | postgres_exporter (9 collectors + defaults) | `postgres.rs`: same collectors, `pg_settings_*`, activity, archiver, conflicts |
| Database monitoring | Alloy `database_observability.postgres` | `postgres.rs`: query samples, wait events, query associations, table names, schema details, EXPLAIN plans, health, all with Alloy's `op` values and logfmt lines |
| Kafka, RabbitMQ, Kubescape | Alloy scrapes | fixed scrape targets; kafka_exporter stays as a sidecar module |

Integrations are configured in one JSON file (`deploy/integrations.json`,
mounted from a ConfigMap): synthetic modules and targets, Redis and
PostgreSQL instances, fixed scrape targets and the names to drop (today's
`prometheus.relabel "common"`).

## Matching today's agent exactly

- `server_id` on every PostgreSQL series and DBM line is Alloy's
  sha256("<system_identifier>:<inet_server_addr>:<inet_server_port>"),
  verified against the live value.
- Three kube-state-metrics details found by comparison:
  - `kubeproxy_version` is always `deprecated`.
  - The reason series of `kube_job_status_failed` are 1/0.
  - A missing `finishedAt` is Go's zero time (-62135596800).
- The hub's metrics bridge keeps one type per metric name, and today's agent
  delivers *everything* as gauges: histograms as `_bucket`/`_sum`/`_count`,
  summaries with a `quantile` label.
  - The Rust agent flattens histograms and summaries the same way while
    `ARTEMIS_TYPED_COUNTERS` is off.
  - It still parses them as typed, so switching that on later sends real
    OTLP histograms.
- NaN gauges are kept (RabbitMQ's head-message timestamp of an empty queue).

## Comparison so far

- **Kube state.** 186 metrics compared (plus every `kube_*` name). After the
  three fixes, the differences left were the shadow pods' own rollouts and
  awx job pods that come and go between the two agents' lists.
- **Synthetics** 170 series and **Kubescape** 997 series, the same as today.
- **Queues and DBM.** The missing names were the flattened histograms and
  summaries, fixed by flattening.
- **DBM logs** arrive with every `op`.
  - Query associations are now sent at most once per query per five
    minutes, at most 100 queries. That is lighter than today, and the
    Artemis Insight DBM pages read samples, wait events and plans, not
    associations.

## Resource use

|  | Today | Rust |
|---|---|---|
| Memory | ≈ 230 MiB (cluster-state) + ≈ 170 MiB (integrations) | 40–60 MiB |
| CPU | ≈ 5m + ≈ 4m | ≈ 30m while listing 31,000 objects every 30 s |

It reached that by keeping listed objects as raw JSON until they are parsed
in slices of 50, and by encoding OTLP family by family. The first version
held everything twice and sat at 125 MiB.

## Lesson: the hub's bridge has no room for a second cluster

With the cluster shadow running, the hub's metrics bridge (an OpenTelemetry
Collector with a Prometheus exporter) went over its memory limiter. From
05:17 to 05:33 UTC it refused data 1–4 times a minute, which can leave gaps
for the real cluster too. The shadow cluster component was scaled to zero
at 05:33.

- `deploy/shadow-cluster.yaml` now defaults to zero replicas. A comparison
  is a short window: scale to 1, compare after 10–15 minutes, scale back to 0.
- After cutover the series count is the same as today, so this is a shadow
  problem only. It is also a reason for hub phase H2: the agent can write to
  Prometheus directly instead of going through the bridge.
