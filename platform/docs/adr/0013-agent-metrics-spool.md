# ADR 0013: Durable admission for agent metrics

Date 2026-11-10. Status implemented.

## Commit and replay

`[metrics].spool_dir` enables a journal for normalized batches. OTLP/HTTP
ingress returns 200 after `Journal::append` syncs the batch to disk. A valid
fully filtered request still returns success with no stored records. Scraped
Prometheus batches use the same admission path for both OTLP/HTTP and remote
write output. Without a spool, the existing memory queue and batching apply.

The agent reserves bytes and an item slot before appending. Slots stay reserved
through delivery and the synced acknowledgement record. The journal replays
FIFO batches and their acknowledgements. Recovered batches must fit the
configured limits. The append path checkpoints pending batches when it reaches
the 16 MiB WAL cap. The spool reuses the storage crate's directory lock,
checksums, atomic manifest and torn-tail recovery.

The storage identity hashes the export URL, wire protocol and active bearer
credential with a format identifier. Startup rejects a spool with a different
identity. This prevents replay under a different endpoint or credential.

## Delivery and resources

One worker exports each recorded batch as admitted. It retains the head during
transient network failures and retryable HTTP responses. A new retry round
honors `Retry-After` between 100 ms and one day, or uses bounded exponential
backoff with jitter. A valid partial success, permanent rejection or invalid
response retires the batch and counts rejected points. See the
[OTLP response and retry contract](https://opentelemetry.io/docs/specs/otlp/#otlphttp-response).

Shutdown leaves pending records for restart. A response received before the
local acknowledgement sync can produce duplicate delivery after recovery.
The queue budgets cover encoded admitted bytes and in-flight items. Additional
memory is needed for decoded requests, journal staging and checkpoint copies.
Allow disk space for the WAL, old and new pending checkpoints, and their
metadata.

The optional path pays an fsync at admission and another to retire a batch.
Reusing the workspace journal avoids a separate storage format with its own
crash recovery and locking implementation. Existing `sha2` computes the
destination identity. Both dependencies were already part of the workspace.
