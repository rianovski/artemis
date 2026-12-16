# Artemis RUM service

The initial service stores client sessions and bounded RUM events. Public ingestion, private reading/deletion and local health use separate listeners. This is an internal development component; see [remaining phase gates](../../docs/development/rum-progress.md).

Copy `configs/rum.example.toml` to the ignored `configs/rum.toml`. Replace both example verifiers with SHA-256 verifiers of independently generated 32..256-byte printable random tokens. Generate each token into a private file and pipe it to `artemis-rum --hash-token`; the command outputs only its verifier. The public project token is distributed to the SDK. Reader tokens remain in trusted server-side applications.

```sh
cargo build --locked -p artemis-rum
target/debug/artemis-rum --config configs/rum.toml --check-config
target/debug/artemis-rum --config configs/rum.toml --init-storage
target/debug/artemis-rum --config configs/rum.toml
```

Defaults bind ingestion on `127.0.0.1:9020`, query on `127.0.0.1:9021` and health on `127.0.0.1:9022`. Both data listeners can configure separate TLS certificates. Any non-loopback listener requires TLS; health always remains loopback HTTP. Certificates and all three binds are validated before accepting traffic. `--healthcheck` checks the configured admin listener. SIGTERM/interrupt drains requests within the configured deadline.

## HTTP contract v1

JSON requests reject unknown fields. IDs are 32 lowercase hexadecimal characters and cannot be all zero. Tenant/project are selected from authenticated credentials; request-supplied tenant/project headers cannot override them.

| Listener | Method/path | Credential and result |
| --- | --- | --- |
| Public | `POST /v1/rum/sessions` | `X-Artemis-Project-Key`; body `SessionStart`; returns 201 with `session_id`, `ingest_token`, `expires_at_ms` |
| Public | `POST /v1/rum/sessions/{id}/events` | Project key plus `Authorization: Bearer <session capability>`; returns batch receipt after durable commit |
| Public | `POST /v1/rum/sessions/{id}/replay` | Project key plus session capability; opted-in web session; durable replay receipt |
| Public | `OPTIONS` on ingestion routes | Exact configured origin/method/headers; no key value required for browser preflight |
| Private | `GET /api/v1/rum/sessions?after=<id>&limit=50` | `rum:read`; sessions sorted by ID, exclusive cursor |
| Private | `GET /api/v1/rum/sessions/{id}` | `rum:read`; metadata without capability verifier |
| Private | `GET /api/v1/rum/sessions/{id}/streams?after=<cursor>&limit=50` | `rum:read`; stream IDs, epochs, next sequence and exclusive cursors |
| Private | `GET /api/v1/rum/sessions/{id}/events?stream_id=<id>&epoch=0&after_sequence=0&limit=50` | `rum:read`; events in sequence order; omit `after_sequence` to include sequence zero |
| Private | `DELETE /api/v1/rum/sessions/{id}` | `privacy:erase`; idempotently blocks access and removes logical records; unknown ID returns 404 |
| Private | `GET /api/v1/rum/sessions/{id}/replay?after=<cursor>&limit=50` | `replay:read`; bounded chunk metadata page |
| Private | `GET /api/v1/rum/sessions/{id}/replay/{blob_id}` | `replay:read`; verified decoded JSON attachment |
| Private | `POST /api/v1/rum/symbols?<binding fields>` | `symbols:write`; private immutable JavaScript source-map upload |
| Private | `GET /api/v1/rum/sessions/{id}/errors/{event_id}/symbols?stream_id=<id>&epoch=0&sequence=0` | `rum:read`; resolve only the exact stored error and stored session binding |
| Admin | `GET /health`, `/ready` | Local process/availability status; `healthz`/`readyz` aliases |

Private credentials are bound to exactly one tenant/project. `replay:read` grants only the replay routes, independently from `rum:read`; `symbols:write` grants artifact upload, independently from both reader permissions. See the [symbol artifact contract](../../docs/reference/rum-symbols.md) for typed error frames, supported JavaScript formats, limits and endpoint details. Pagination limits are 1..100, with strict rejection of duplicate/unknown query parameters. No private endpoint enables browser CORS.

For idempotent bootstrap, send `X-Artemis-Session-Id` with a new cryptographically random ID and `Authorization: Bearer` with a new random capability. Supply both together and reuse both plus identical metadata after an ambiguous response. The transaction charges quota once and returns the original expiry. Conflicting metadata/capability returns 409; expired or erased identities cannot resume. Without both headers the server generates credentials; such legacy bootstrap attempts cannot be deduplicated after a lost response. The web SDK uses the idempotent form.

`SessionStart` contains `schema_version: 1`, `platform` (`web`, `android`, `ios`, `react_native`, `flutter`), `application`, `release`, `build_id` and `consent: {rum, replay}`. RUM consent must be true. Advertising a platform in this contract does not mean its SDK exists.

`EventBatch` contains `schema_version`, `stream_id`, `epoch`, `batch_id`, `first_sequence` and 1..256 `events`. Each event has an ID, kind, integer `wall_time_ms`/`monotonic_ms`, name, flat attributes, optional trace/span IDs and optional typed `error_frames` on error events. See `src/model.rs` for exact bounds. Names/metadata are at most 128 UTF-8 bytes, attributes at most 32 entries. Request schemas provide structural validation, not automatic PII detection. SDKs must sanitize before enqueueing.

Receipts return `batch_id`, `first_sequence`, `last_sequence` and `duplicate`. Sequences start at zero for each stream/epoch. Identical retries return the prior receipt with `duplicate: true`; changed content under the same batch ID, sequence overlap and sequence gaps return 409. Events plus receipt, cursor and quota accounting share one redb transaction. Client event IDs are checked for duplicates within a batch; delivery deduplication is based on batch identity, not a global event-ID index.

## Resource and storage boundaries

### Replay storage contract

The storage API currently accepts web codec `rrweb@2.2.2`, schema 1 and privacy
policy version 1. It is a backend foundation; the browser recorder, masking
implementation, pre-error buffer and sandbox player are not delivered by this
API. Direct uploads receive structural validation, not automatic PII detection.
Producer code must sanitize before retention. Mobile codecs are not accepted yet.

`ReplayBatch` includes `stream_id`, `epoch`, `batch_id`, `first_sequence`,
`checkpoint`, `checkpoint_sequence`, nullable `gap_reason`, and 1..512 rrweb
events. A new stream/epoch begins at zero with a full snapshot. A checkpoint
contains exactly one full snapshot before incremental events; dependent chunks
reference the most recent checkpoint's first sequence. An explicit checkpoint
can resume after missing sequences with `queue_limit`, `background` or
`capture_restart`; its receipt records the gap's starting sequence. Mutations
cannot silently cross a gap. Changing privacy policy requires a new compatible
epoch/codec implementation. Current session consent is immutable: enabling replay
requires a new session with `consent.replay: true`; SDK consent rotation is pending.

JSON is bounded to 1 MiB, 48 nesting levels, 65,536 values, 64 fields per object,
16 KiB strings and 512 events. Custom/plugin event kinds are rejected. The server
canonicalizes the envelope, compresses it to at most 256 KiB, and stores it once
under an unpredictable server-generated blob ID. At most 2,048 chunks fit in a
session, also subject to the shared project byte quota. Chunk/index/dedup bytes
are charged transactionally; quota rejection publishes no blob. The wire request
still obeys the configured ingest body limits, including bounded gzip expansion.

Publication writes a private temporary file, syncs it, creates the immutable
final name without replacement, removes the temporary link and syncs the
directory. Only then does one redb transaction commit its chunk descriptor,
reverse owner index, dedup identity, checkpoint cursor and quota accounting.
Acknowledgement means local durable storage. An ambiguous publication/commit
failure closes readiness until restart. Startup removes interrupted publications
and unreferenced blobs, then verifies all live references, sizes and compressed
checksums without loading the full catalog. Missing/corrupt committed blobs fail
startup. Downloads additionally verify the decoded checksum and size. Replay
files use mode 0600 inside a 0700 directory; symlink/hardlink reads are rejected.

Reads require `replay:read` for the owning tenant/project/session; a blob ID alone
does not authorize access. Responses are JSON attachments with `no-store`,
`nosniff` and a restrictive sandbox CSP, without private browser CORS. This is
not a player sandbox implementation. Session erase first commits the deletion
witness and metadata removal, then unlinks its replay blobs and syncs the
directory. Recovery replays deletion before live-blob verification, so restoring
old metadata cannot resurrect an erased replay. Physical redb pages and backups
remain outside the `physical_purge_complete: false` guarantee.

`make rum-replay-test` runs actual HTTPS upload/download, checksums, permission
and project isolation, gzip bounds, SIGKILL/restart receipt durability, exact
retry, physical blob removal and old-metadata restore with current witnesses.
Store tests also cover checkpoint dependency, gaps, pagination, atomic quotas,
orphan collection and unsafe filesystem entries. ENOSPC fault injection,
retention, object-store tiering and large-catalog recovery budgets remain open.

### Event and service budgets

Ingest bodies default to 256 KiB encoded and 1 MiB decoded with a 2-second body deadline; identity/gzip are supported. Per-project and global concurrency admission stays held until blocking work actually finishes, including after caller cancellation. Public project request/bootstrap rates are bounded. Query admission is separate. TLS connection/header/handshake limits reuse the gateway implementation. Responses are `no-store` and logs omit payloads/credentials.

Metadata uses private disk-backed redb tables, an 8 MiB database cache, a single writer and durable commits. Project quotas bound logical session/event/index bytes, not physical file size, page overhead or filesystem free space. Query pagination reads bounded index ranges. Write capability expiry does not delete retained telemetry or prevent authorized reading.

Erasure leaves a durable tombstone, rejects late writes and cannot recreate the same identity. The response explicitly reports `physical_purge_complete: false`. Old pages and backups may still contain bytes. Tombstones retain their session quota slot; there is no retention sweep yet, so eventually a full project rejects new sessions. Do not manually remove tombstones to recycle quota.

## Deletion witnesses and offline restore

Configure `data_dir`, `deletion_ledger_dir` and `deletion_anchor_dir` as three distinct directories; equal or nested canonical paths are rejected. Ledger and anchor paths have no implicit defaults. Their leaf directories must be owned by the service user with mode 0700; database and witness files must be private regular files with no symlinks or hardlinks. Parent directories must be trusted. Different paths alone do not provide separate backup or failure domains: operators must retain the current ledger and anchor independently of restored data snapshots.

`--init-storage` explicitly creates a fresh store and exits. Normal startup requires all three artifacts and never recreates a missing witness. `--migrate-storage` is an offline operation for a legacy metadata database: it imports existing tombstones and adds a ledger checkpoint. It rejects an already migrated database. If migration stops with complete witnesses before its checkpoint, rerun migration with those same artifacts; once a checkpoint exists, use `--verify-storage` to finish replay. Never replace witnesses with older copies. Migration cannot recover deletions absent from the supplied legacy database. Initialization interrupted before completion requires operator recovery; normal startup stays closed. For interrupted fresh initialization only, archive all three partial directories, configure three new empty directories and rerun `--init-storage`. This procedure does not apply to a service that has accepted data.

Deletion commits a hash-chained ledger entry in `deletions.redb`, atomically replaces and syncs `head.json`, then commits logical record removal and the applied checkpoint in metadata. Mutations hold an exclusive operation guard; readers share the guard through their metadata snapshots. A deletion persistence failure blocks subsequent reads and writes and removes readiness until successful restart. A failed request can have committed its ledger entry; retries are idempotent. Process cancellation does not cancel the blocking storage operation.

`max_deletion_entries` (default and maximum 100,000) bounds permanent identities globally across all projects, including live sessions and erased identities. Creation reserves an identity slot, so ordinary deletion does not fail because another session consumed its ledger capacity. Tombstone slots are never recycled. The ledger uses a 1 MiB redb cache and disk indexes for ordered entries and identity lookup. Startup streams chain/index validation and replays one entry at a time, with bounded record sizes; it verifies the anchor and metadata checkpoints. Bootstrap updates a global reservation counter transactionally; startup checks that counter against project budgets. These limits bound logical records and recovery memory, not allocated redb pages, filesystem free space or guaranteed ENOSPC-free writes. Full filesystem exhaustion and actual device I/O failures still require operational fault testing.

To restore, stop the process, restore a consistent metadata snapshot with its referenced `data_dir/replay/` blobs, and obtain the separately retained current ledger **and** current anchor. Preserve private permissions. Run:

```sh
target/debug/artemis-rum --config configs/rum.toml --verify-restore
```

`--verify-storage` is an alias. Both commands are offline and may repair an interrupted anchor update and replay unapplied deletions into metadata. They open no listeners. Start the service only after verification succeeds. A ledger ahead of the anchor is accepted only when the anchor matches a verified prefix, covering the crash between the two durable writes. An old metadata snapshot receives all later deletions before readiness, including tombstones for identities absent from that snapshot. Missing artifacts, mismatched identities/hashes, a ledger behind its anchor, or metadata ahead of the ledger cause startup failure.

There is no local way to detect rollback of data, ledger and anchor together to mutually consistent old copies. Retain a current witness outside the restored snapshot set, or use an external version authority. Hash chaining checks consistency; it does not resist a privileged administrator rewriting every artifact. Keep backups consistent while the service is stopped; this change does not add a running backup/checkpoint exporter or remote witness service.

Logical deletion still reports `physical_purge_complete: false`: old redb pages, backups, caches or future projections may retain bytes. Missing IP/session rate limits, outbox/projections, retention, operational packaging and load measurements are recorded in the progress document.

### Private explorer queries

All explorer routes require `rum:read` on the private listener. Tenant/project
come from the reader credential. Existing session, streams and events routes
remain available. Public project keys cannot query these routes. Responses use
`Cache-Control: no-store`; session records contain public metadata only, never
capability verifiers. GET bodies, content encoding, duplicate/unknown parameters,
invalid bounds/cursors and limits outside 1–100 are rejected. These routes share
existing per-project/global query admission and readiness checks.

- `GET /api/v1/rum/explore/sessions`: optional `from_ms`, `to_ms`, `platform`,
  `application`, `release`, `has_error`, `after`, `limit`. Time bounds are inclusive
  **session creation timestamps**, not an event-time window. Platform values are
  `web`, `android`, `ios`, `react_native`, `flutter`; text filters match exactly;
  `has_error` is `true` or `false`. The response is
  `{sessions:[{session,summary}],next_cursor,scanned,complete}`.
- `GET /api/v1/rum/explore/overview`: same filters and pagination; response is
  `{session_count,sessions_with_errors,aggregates,next_cursor,scanned,complete,coverage}`.
  Each response aggregates only its returned session page. Accumulate all pages
  for the selected window; do not label a partial page as a complete total.
- `GET /api/v1/rum/sessions/{id}/summary`: summary of all accepted events in this
  session, with event/error/network/vital report counts and first/last event wall
  timestamps. A session with no events has null first/last timestamps.
- `GET /api/v1/rum/sessions/{id}/timeline?after=...&limit=...`: response
  `{events:[{stream_id,epoch,sequence,event}],next_cursor,complete}` sorted by wall
  timestamp then stream ID, epoch and sequence. Wall clocks can differ across
  producers; this merge does not establish causal order. Producer positions are
  preserved for gap/correlation work. It includes all event kinds.

Session scans read at most 500 time-index candidates, plus one lookahead, and
perform bounded point reads of their session and summary rows. Filters may yield
an empty page with `complete:false` and a non-null `next_cursor`; clients must
continue. Timeline reads are bounded session-specific disk ranges. Pass the
returned cursor back unchanged (URL encode it), with the original filters.
Cursors are validated structural positions in the credential-derived scope;
they contain no authority. Queries are per-request consistent redb snapshots,
not a multi-request snapshot: concurrent appends/deletes can change later pages,
and new sessions inserted before a cursor require a refresh.

Summary counts describe exact observed, accepted events. Receipt retries do not
increase counts. They are not estimates of users/events never captured by an
SDK. `coverage.counts` is `exact_observed_page`; `sampling` and
`population_estimate` are `missing`. Sampling weights are not fabricated.
Network `duration_ms` accepts nonnegative finite values up to 1e15 and reports
count/sum/min/max/missing; `failed` booleans report failure and missing counts.
The dashboard may calculate a mean from sum/count when count is nonzero. Native
legacy field names are unsupported numeric inputs and counted missing.

Recognized web vital names are CLS/FCP/INP/LCP/TTFB. A lowercase nonzero 32-hex
`metric_id`, boolean `available`, and, when available, bounded nonnegative finite
`value` identify a usable report. `vitals` holds per-name count/sum/missing of the
**latest accepted report per session/name/metric_id**, replacing the previous
contribution even across batches and retries. `available:false` contributes one
missing instance, never a numeric zero. Reports outside this contract increment
`unsupported_vital_count`; `vital_count` counts raw reports, not independent
measurements. Vital min/max remain null and no percentile is claimed. Reports
are not converted across units. Multiple reports for an instance in one batch
resolve in event order; across requests the last committed report wins.

The timeline stores an ordered reference to each canonical event, without a
second event payload. It resolves those references within the same read
transaction. The time index, summaries, timeline and metric-instance state publish in
the same redb transaction as event receipts and sequence accounting. Their bytes
are included in project/session usage and quota checks; metric instance rows are
also bounded by the accepted event quota. Erasure removes all these projections
and old metadata restoration replays the independent deletion ledger before
readiness. Physical purge remains unclaimed. On first open after upgrading, a
single atomic streaming backfill builds the projections **after** deletion
recovery and before serving queries. This may extend startup and increase logical
usage above an existing project's configured quota; reads and deletion remain
available while additional writes obey the quota. Legacy event storage has no
global arrival order: legacy repeated metric instances resolve by stored stream,
epoch and sequence order during this one-time backfill. Backfill is not a
benchmark or a replacement for the remaining retention/compaction work. The v2
projection upgrade also replaces earlier full-payload timeline rows and updates
logical accounting in that transaction. Network duration accepts the web/iOS
`duration_ms` and Android `network.duration_ms` contracts; absent failure flags
remain missing rather than being inferred as successful requests.

### Scoped error groups

Error intelligence currently groups sanitized names and optional `error.type`
strings. Grouping does not consume the separate stored-error symbolication results
or claim that errors with a shared name have the same underlying cause. Raw
stacks are not accepted by the typed frame contract; native symbol formats
remain unsupported. Every response carries
`coverage`: `grouping: name_type_v1`, `resolution: unresolved`,
`semantic_stack_grouping: false`, `counts: exact_observed`, with `sampling`,
`population_estimate` and `first_last` explicitly `missing`. Counts describe live
accepted error events, not users or uncaptured population estimates.

All paths require `rum:read` and use only the reader credential's tenant/project:

- `GET /api/v1/rum/explore/error-groups?after=...&limit=...`
- `GET /api/v1/rum/explore/error-groups/{group_id}`
- `GET /api/v1/rum/explore/error-groups/{group_id}/sessions?after=...&limit=...`
- `GET /api/v1/rum/explore/error-groups/{group_id}/releases?after=...&limit=...`
- `GET /api/v1/rum/sessions/{session_id}/error-groups?after=...&limit=...`

Lists return `{items,next_cursor,complete,coverage}`. Group items contain
`{id,name,error_type,event_count,session_count}`; detail returns `{group,coverage}`.
Group-session items contain `{session,event_count}`, with public session metadata.
Release items contain `{release,event_count,session_count}`. Session-group items
contain `{group,session_event_count}`: the nested group's counts cover the whole
project group, while `session_event_count` covers this session. Merged timeline
error entries also expose `error_group_id`, computed from their canonical event;
the legacy per-stream events response is unchanged.

Group IDs are lowercase 64-hex SHA-256 digests. The versioned preimage starts with
`artemis.rum.error.name_type.v1` followed by a NUL byte, then the name's unsigned
64-bit big-endian UTF-8 byte length and bytes, then a one-byte optional-type
presence flag. Present types append the same length/value encoding. Before
hashing, labels remove query/fragment suffixes, leading/trailing whitespace and
control characters, and retain at most 128 UTF-8 bytes. Empty names become
`Error`; absent, non-string or empty sanitized types are absent. This is a bounded
label sanitizer, not a general secret or personal-data detector. SDKs and
applications must still sanitize their event names before ingestion.

Pagination follows lexicographic group ID, session ID or encoded release bytes.
Pass back each returned cursor unchanged and URL encode it. `limit` defaults to
50 and is restricted to 1–100. There are no time/platform/release filters on these
group routes yet; unknown parameters are rejected. Each page reads at most its
limit plus one lookahead index row, with bounded point reads for related records.
There is no all-project group load or hidden filtering scan. Requests use
independent consistent database snapshots; refresh when concurrent ingestion or
deletion changes results. First/last timestamps are omitted rather than keeping
stale extrema after selective deletion.

Group totals, per-session event counts, group-to-session indexes and per-release
counts publish atomically with events, sequence advancement, receipts and quota
accounting. A repeated batch receipt contributes no new errors. Multiple errors
from one session increment event counts but contribute one unique session to the
group and its release. Release is the session's immutable release metadata. The
grouping dimensions intentionally omit application/platform and build identity;
applications sharing a project can share a generic group.

Shared projections use a conservative per-error **reservation** in logical quota
usage. For each accepted error, the reservation is the encoded sizes of the four
possible projection row keys/values with the actual sanitized name/type/release
and maximum-width `u64` counters, capped at 8192 bytes. It is charged to that
error's session even when a shared row already exists. Remaining live errors'
reservations therefore cover all remaining shared rows without moving ownership
between sessions. Deleting a session refunds only its own stored usage; it never
refunds another live session's allocation. These reservations are an upper bound,
not a report of actual allocated redb/file bytes, and repeated generic errors can
reserve more than their incremental index storage.

Erasure traverses only that session's group membership range, subtracts its error
and unique-session contributions, removes its reverse memberships, and deletes
zero-count release/group rows in the same deletion transaction. Current deletion
witnesses are replayed before group readiness after a restore. On first upgrade,
a single atomic streaming backfill reads canonical events after deletion recovery
and before serving queries; it charges the same reservations and is idempotent.
Existing projects can consequently become over quota while reads/deletion remain
available. No event payload is duplicated into these group projections.

Every successful private query response, including legacy routes, carries
`X-Artemis-Tenant` and `X-Artemis-Project` from the authenticated reader credential.
A private backend adapter can verify its configured token-to-project mapping
without an extra context request. Incoming scope headers remain rejected, and
private responses have no browser CORS allowance. These headers are scope
attestation for the existing authenticated connection, not an authorization input.
