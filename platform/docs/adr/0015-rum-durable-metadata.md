# ADR 0015: Separate public client ingestion and transactional RUM metadata

Status: accepted for the initial RUM implementation, 2026-11-20. Independent deletion recovery and indexed exploration are implemented; replay blob storage remains subsequent work.

## Context

Browser and mobile credentials are copyable. They cannot authorize reading telemetry or selecting arbitrary tenant identity. A client batch also needs a single durable acceptance boundary across event rows, ordering, deduplication and quota accounting. The existing signal journals accept frame prefixes and are not multi-record transactions.

## Decision

Use a separate Rust `artemis-rum` service with public ingestion, private query/control and loopback health listeners. Public keys resolve a fixed tenant/project. Each session has its own random write capability. Private readers resolve a fixed scope and explicit operation permissions. CORS is an exact browser-origin policy, not an authentication mechanism. Remote data listeners require verified TLS configuration; listener code is shared with the gateway.

Use disk-backed redb 4.6.0 tables and immediate-durability transactions for sessions, events, stream cursors, dedup receipts and logical quotas. Dependency versions already in Cargo.lock remain unchanged. Queries use bounded ordered ranges; storage admission and decoding have fixed concurrency/item/byte bounds. This choice provides local node durability, not replication or proven throughput superiority. See the [redb API](https://docs.rs/redb/4.6.0/redb/) for the transaction model.

Client-generated random session IDs plus random capabilities make bootstrap retries idempotent. Resuming requires equal metadata and capability and does not extend the original expiry. Event dedup keys include scope/session/stream/epoch/batch ID; a stored digest detects conflicting content. The same transaction persists receipt, sequence and events before success. Existing event IDs are not globally deduplicated across unrelated batches.

Write capability expiration is separate from retention. Logical erasure commits a tombstone and removes live rows, while reporting physical purge as incomplete. Reusing a deleted identity remains forbidden. Tombstones retain a quota slot until a safe retention policy exists. Erasure durably commits to an independent hash-chained ledger, advances a separately retained anchor, then removes metadata. Startup verifies both witnesses and replays current deletions before opening old metadata for access. Missing, stale or inconsistent witnesses prevent readiness. Rolling back every witness together cannot be detected locally; operators must retain the current ledger and anchor independently from the metadata snapshot.

Session summaries, time indexes, vital-instance updates and timeline references commit atomically with events and receipts. Timeline queries resolve canonical event rows in the same read transaction, avoiding duplicate event payload storage. Exploration scans at most 500 candidate sessions per page and exposes continuation even for an empty filtered page. Aggregates describe stored observations, not population estimates. Versioned projection backfill runs atomically after deletion recovery, before readiness, and adjusts quota accounting.

Replay bytes will not enter the metadata journal. The planned blob path must sync and publish immutable objects before committing references, then reclaim unreferenced objects. Outbox projections are also pending: event acceptance currently does not promise writes to the four existing signal stores.

## Evidence and consequences

The initial tests cover scoped negative authorization, bounded compressed bodies, atomic quota rejection, concurrent/bootstrap retries, event conflicts/gaps, abrupt process restart, deletion and HTTPS. Chromium verifies real preflight, consent and upload behavior. Functional tests do not establish storage capacity, latency, SDK overhead or production readiness. [Progress and outstanding gates](../development/rum-progress.md) remain authoritative for those claims.
