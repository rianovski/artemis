# ADR 0014: Preserve OTLP histograms in the agent and project cumulative backend samples

Status: accepted for the explicit-bound histogram implementation.

## Context

Application SDKs export latency distributions as OTLP Histogram points. The
agent previously accepted only scalar Gauge/Sum points and the metrics engine
stores scalar series. Rejecting SDK histograms prevented normal latency panels
even though the query engine already evaluates classic histogram quantiles.

## Decision

The agent keeps the typed histogram, its temporality, bucket counts, optional
statistics and exemplars through filtering, processing and durable export.
This preserves the upstream OTLP contract when forwarding to another receiver.
Scaling changes observations and boundaries together, leaving counts unchanged.
Sum aggregation combines only aligned intervals with identical boundaries.
Unsupported reducers and invalid distributions fail before admission.

The metrics backend projects cumulative distributions into classic `_bucket`
and `_count` series plus optional `_sum`, `_min` and `_max`. It converts disjoint
OTLP bucket counts to cumulative totals and preserves the original resource,
scope and attribute identity across all components. Histogram metadata remains
attached to the base family. Projection is lazy, and each generated point,
series and context byte is charged to the existing batch limits before WAL
admission. No storage format migration or dependency is needed.

The shared validator permits at most 1024 buckets per point, checks their shape
and checked count total, validates finite ordered boundaries, and applies the
existing timestamp, flags, scalar-attribute and exemplar limits. Backend counts
must fit the stored signed 64-bit integer representation; larger counts are
rejected instead of silently rounded. The agent can forward the original unsigned
counts to receivers with a wider representation.

## Alternatives and consequences

Flattening in the agent would lose the distribution's typed representation for
OTLP receivers and complicate correct unit conversion and aggregation. Storing
a new native histogram record would require changes to WAL/checkpoint encoding,
query values, compatibility and recovery. That remains a separate requirement
for native/exponential histogram support.

Classic projection costs multiple scalar series per distribution. Missing
statistics do not become zero, and count-only points do not invent buckets.
Min/max are additional Artemis projections. Delta accumulation, backend exemplar
storage and synthetic staleness for disappearing components or changed bucket
layouts are not implemented by this decision. The agent can forward delta
histograms, while the backend rejects them explicitly.

The [validation record](../development/phase-1-validation.md#otlp-histograms)
covers SDK HTTP/gRPC, processing, spool and backend recovery, bounded expansion,
Prometheus reference queries and Grafana frames. These are correctness checks,
not evidence of throughput or memory superiority over another histogram store.
