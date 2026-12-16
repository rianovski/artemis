# Agent metric processing

Add `[[metrics.process]]` rules to an enabled metrics pipeline. A rule matches
one metric name after scrape relabeling and filtering. The agent applies rename,
unit and scale before optional aggregation. It calculates series cardinality
from the output. Existing admission limits still bound the input points,
output bytes and output series.

```toml
[[metrics.process]]
name = "request_duration_ms"
rename_to = "request_duration_seconds_mean"
unit = "s"
scale = 0.001
aggregate = "mean"
group_by = ["job", "instance", "route"]
```

This rule combines gauges for each selected label set and exact timestamp within
one scrape or OTLP scope. Different timestamps, resources and scopes keep their
own samples. Each `rename_to` is reserved as an output name. A request with an
input using that name is rejected if its samples pass the filter.

- Set `scale` to a finite positive factor. Scaling applies to point and exemplar
  values. The agent rejects overflow and integer inputs that would lose precision
  on conversion to a float. Set `unit` explicitly for a unit conversion.
- Gauges accept `sum`, `min`, `max` and `mean`. Sums accept `sum` with matching
  temporality and monotonicity. Points in a group must share the start timestamp.
  Integer-only sums use checked integer addition. Mean and mixed numeric inputs
  use floating point.
- Aggregation requires a derived name and keeps only `group_by` attributes.
  An empty list creates a group per timestamp. Aggregated points omit exemplars.
  Duplicate source samples, conflicting metadata, nonfinite values and flagged
  points reject the request.

Both OTLP/HTTP and scrape-only remote write export processed metrics. Remote
write can emit multiple ordered timestamps for a derived series. Label
collisions and timestamps that collapse into the same millisecond are rejected.
When the metrics spool is enabled, it stores the processed batch before
acknowledging ingress.

Classic text histogram and summary samples use the same scalar processing path.
Rules match component names such as `request_seconds_bucket`,
`request_seconds_count`, `request_seconds_sum`, or the summary's base name.
Buckets and counts are cumulative monotonic sums. Observation sums and summary
quantiles are gauges because their values can decrease. Keep `le` when grouping
buckets. Scaling bucket counts does not scale their boundary labels, and combining
summary quantile values does not calculate a quantile of the combined observations.
These rules do not transform a complete distribution as one object.

OTLP explicit-bound histograms retain their typed distribution. Scaling multiplies
boundaries, sum, min/max and exemplars by the same positive factor, preserving
counts. Set `unit` to match the conversion. Collapsed boundaries or nonfinite
scaled values fail validation. `aggregate = "sum"` combines distributions with
identical boundaries, timestamp and start time after applying `group_by`.
Counts use checked integer addition, sums add, minimum/maximum combine, and
exemplars are removed from derived groups. An optional statistic is retained only
when both input distributions provide it. Duplicate inputs, flagged points,
nonfinite aggregate inputs, incompatible buckets and count overflow reject the
request. Other histogram reducers are unsupported. Delta/cumulative temporality
is preserved and aggregation never crosses temporality, resource or scope.

Use `artemis_aggregated_samples_total` to count points combined into other
points. `artemis_filtered_samples_total` counts records removed by filters.
The processing scope follows the
[OpenTelemetry metrics data model](https://opentelemetry.io/docs/specs/otel/metrics/data-model/).

The model and HTTP tests verify grouping, timing, integer precision and
cardinality. The Colima interoperability test scaled and summed two scraped
counters, restarted the agent after SIGKILL, and queried the derived series
from Prometheus. See the [validation record](development/agent-metric-processing-result.json).
