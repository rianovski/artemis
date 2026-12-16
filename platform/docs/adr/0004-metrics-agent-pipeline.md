# ADR 0004: Bounded in-memory metrics agent

Date: 2026-11-04. Status: implemented for Phase 1; protocol support is a tested subset.

## Scope and model

Keep the existing two crates. Protocol validation, scraping, admission, export,
HTTP routing, and self-observability are separate modules inside `artemis-agent`.
They do not yet justify separate shared workspace crates.

Use the upstream `opentelemetry-proto` 0.33.1 generated metric messages and Prost
0.14 encoding. Accept binary OTLP/HTTP at `/v1/metrics`; export the same schema to
the exact configured URL. Gauge and Sum support scalar point attributes, resources,
scopes, numeric values, timestamps, flags, and bounded exemplars. Validate before
filtering so an unsupported record cannot be silently discarded as a filter match.
Histogram, exponential histogram, summary, compound attributes, profile string-table
references, and resource entity references are explicitly rejected in this phase.

Prometheus text support is deliberately narrow: legacy ASCII metric/label names,
gauges, counters, untyped values, escaped UTF-8 label values, and optional nonnegative
millisecond timestamps. Untyped values become gauges; counters become cumulative
monotonic sums with unknown start time (zero), not an invented start timestamp.
No histogram/summary decomposition, OpenMetrics, quoted UTF-8 names, negative-epoch
timestamps, or reserved `__` labels. Source `job`/`instance` conflicts reject the
scrape instead of overwriting a source label; target identity is otherwise attached.

Name allow/drop lists and exact string point-label predicates filter without
renaming or aggregation. Unsupported data is a whole-request 400; an excessive
sample/byte structure is 413. A fully filtered valid request is a successful no-op.

## Admission and acknowledgement

By default HTTP 200 acknowledges admission of the valid, filtered portion to
the memory queue. With `metrics.spool_dir`, HTTP 200 follows a synced journal
append. The [metrics spool](0013-agent-metrics-spool.md) describes recovery and
retry behavior. Downstream retries can duplicate a batch after an ambiguous
network failure.

Admission reserves a channel slot and encoded-byte permits before committing new
series identities. Rejection consumes neither series capacity nor partial samples.
Cardinality identity includes sorted resource/scope/point attributes, schemas,
metric name/unit/type, and sum temporality/monotonicity. Timestamps, values,
descriptions, exemplars, and dropped-attribute diagnostics are not series identity.
Both series count and canonical-key byte budgets apply. Each key is at most 4096
bytes. Last-seen entries expire lazily on the next nonempty admission.

Use a bounded Tokio mpsc channel and a semaphore for encoded bytes. Byte permits
stay attached to data through batching, HTTP export, and retries. The worker batch
also has sample/byte bounds; request item size must fit one batch. Reject oversized
requests instead of partially splitting them. Concatenating complete
ExportMetricsServiceRequest encodings merges their repeated ResourceMetrics lists;
tests decode the resulting wire body and verify all original records remain.

Buffer-byte metrics count encoded admitted payloads, not total allocator/RSS use.
Decoded requests, gzip buffers, canonical series keys, channel nodes, HTTP headers,
TLS, and the export payload need additional memory. Request concurrency/body size,
series-key bytes, samples, groups, attributes, and response sizes are independently
bounded. This is not a proof that every configuration fits a 128 MiB container.

## Default budgets

| Setting | Default |
| --- | --- |
| Compressed and decoded request / scrape response | 256 KiB each |
| Inflight receive/scrape operations | 4 shared permits |
| Receive body / whole scrape deadline | 2 seconds |
| Channel slots / encoded byte permits | 32 / 4 MiB |
| Worker batch samples / bytes / flush interval | 1024 / 256 KiB / 1 second |
| Active series / canonical-key bytes / TTL | 2048 / 2 MiB / 300 seconds |
| Export timeout / maximum attempts | 2 seconds / 3 attempts |
| Backoff base / maximum permitted delay | 100 ms / 5 seconds |
| Export response, compressed and decoded | 64 KiB each |
| Scrape targets | 16 maximum, sequential per target |

HTTP 503 signals exhausted inflight/queue capacity or draining; 429 signals the
series budget. The producer must decide its own finite retry/persistence policy.
The agent exposes counters for rejections, retries, filtering, export/drop outcomes,
scrape failures, admitted bytes/samples, and current series count/key bytes.

## Export and lifecycle

Reqwest uses Rustls with bundled WebPKI roots and normal certificate verification.
No redirects or ambient proxy variables are followed. Credentials/query/fragment
are forbidden in endpoint URLs. HTTPS is required except loopback HTTP or an
explicit `allow_insecure_http` development override. Non-loopback ingestion needs
an explicit `allow_remote_metrics` opt-in and remains unauthenticated plaintext.
Neither override is a production deployment profile.

Export uses finite attempts and exponential jitter for connection failures,
timeouts and retryable HTTP statuses. In-memory mode drops a batch when the
requested delay exceeds its configured budget. Spool mode retains it for the
next retry. Permanent errors, malformed or oversized responses, and partial
success are terminal. Partial success updates accepted and rejected point counts.
Downstream diagnostic bodies stay out of agent logs.

Initial readiness means the worker can accept data; it does not probe the backend.
A failed export makes readiness false until a later batch succeeds. Admission
continues while bounded capacity exists so recovery remains possible. Draining
stops admission and scrapers, closes the receiver, flushes pending batches, and
uses the configured process deadline. Deadline expiry logs unexported sample count,
aborts remaining tasks, and exits nonzero. Health stays a process-liveness endpoint.

## Dependency admission

| Dependency | Reason, cost, and alternatives | License metadata |
| --- | --- | --- |
| opentelemetry-proto / Prost | Upstream-generated schema avoids handwritten telemetry messages; metrics feature also resolves upstream API/SDK crates, although no SDK pipeline is instantiated; build/lockfile size grows | Apache-2.0 |
| Reqwest 0.12 / Rustls | Bounded streamed responses, connection pooling and verified HTTPS; disable defaults, proxy auto-discovery, and redirects; Hyper directly would require another TLS/client layer | MIT OR Apache-2.0 / Apache-2.0 OR ISC OR MIT |
| URL | Shared typed endpoint validation using the same URL model as the client; IDNA adds transitive dependencies | MIT OR Apache-2.0 |
| flate2 Rust backend | OTLP gzip support with decoded size caps; pure Rust compression backend avoids another native library | MIT OR Apache-2.0 |
| bytes / httpdate / fastrand | Shared export body across retries, standard Retry-After dates, jitter; small focused crates already used in this ecosystem | MIT / MIT OR Apache-2.0 / MIT OR Apache-2.0 |
| Proptest (test only) | Serialization/identity invariants and malformed-text exploration beyond fixed cases | MIT OR Apache-2.0 |
| OpenTelemetry Python SDK/exporter (test only) | Independent upstream producer and generated decoder, pinned 1.45.2 | Apache-2.0 |

The HTTP client stays on its existing 0.12 API with a tested exact lockfile; review
0.13 separately rather than enabling default features during a protocol milestone.
Advisory audit and package license metadata must be checked after resolution. No
performance or memory improvement is assumed from these choices.

## Evidence and references

Native/router/property tests cover strict parsing, values, canonical identity,
atomic admission, byte/item/cardinality/TTL limits, retry classes, partial success,
invalid/large responses, network recovery, slow downstream, readiness, and shutdown.
Docker tests use OpenTelemetry Python SDK 1.45.2 and Collector 0.164.0 plus a real
Prometheus text source. This proves the advertised cases, not full OTLP or
Prometheus conformance.

- [OTLP specification](https://opentelemetry.io/docs/specs/otlp/)
- [Prometheus text exposition](https://prometheus.io/docs/instrumenting/exposition_formats/)
- [Upstream generated Rust types](https://docs.rs/opentelemetry-proto/0.33.1/)
- [Collector 0.164.0 HTTP exporter](https://github.com/open-telemetry/opentelemetry-collector/tree/v0.164.0/exporter/otlphttpexporter)
