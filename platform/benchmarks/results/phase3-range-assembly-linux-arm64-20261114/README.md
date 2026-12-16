# Range response assembly: preserved raw evidence

This publishes the November 14 paired comparison previously under
`artifacts/promql-range-assembly`. The [analysis](../../../docs/development/phase-3-services-validation.md#range-response-assembly)
records the one-CPU budgets, disabled Artemis cache and workload boundaries.
Each response verified all 23,040 values, labels and timestamps. Backend order
alternated over 30 measured requests after five warmups per engine.

The preserved raw timings produce nearest-rank medians of 20.68 ms before,
15.87 ms after and 7.61 ms for Prometheus. The Artemis change reduced its measured
median by 23%; Prometheus remained faster. HTTP and client JSON decoding are
included. This does not establish current-version or platform-wide superiority.

The driver, environment/image IDs, earlier query implementation, recorded source
hashes, runtime override and compatibility output accompany the raw JSON. The
hash list identifies the measured source generation; it is not a full source
archive. The recorded local image generations are needed for an exact historical
replay. Fixed repeated-character tokens in this isolated fixture are test data.
