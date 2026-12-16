# RUM symbol artifact contract

`artemis_rum::symbols::SymbolStore` compiles uploaded flat version 3 JavaScript source maps into a separate private redb database. It supports web JavaScript and React Native JavaScript mappings. Native dSYM, ProGuard/R8, NDK ELF/DWARF, Hermes bytecode, Dart/Flutter symbol files, WebAssembly byte offsets, index maps, remote maps, and transitive map chains are unsupported. The private RUM query listener exposes scoped upload and stored-error resolution routes. Artifact retention and garbage collection are not implemented.

## Identity and lookup

Every artifact binds exactly one tenant, project, platform, application, release, build ID, explicit artifact ID, and optional architecture. CI must provide the artifact ID and send the same ID with error stack frames. The `file` field, source labels, URL paths, and basenames never select an artifact. Missing or mismatched binding fields cannot fall back to another release or project.

An upload's SHA-256 covers its exact received bytes. Identical bytes at the same binding return `duplicate: true`; different bytes at that binding return a conflict. JSON whitespace or changes to discarded fields still change the digest. The same bytes at another binding consume another artifact and its full logical storage charge. Uploads publish the metadata, source labels, symbol names, mapping index, and project/global usage counters in one transaction. Invalid maps, quota failures, and duplicate generated positions publish none of those rows.

Lookup coordinates and returned original coordinates are zero-based. JavaScript columns count UTF-16 code units. A lookup returns the segment with the greatest generated column at or before the requested column on that same line. Original columns are the stored mapping positions; an in-between lookup does not add the distance between generated columns. `mapping_match` distinguishes exact matches from greatest-lower-bound matches. A one-field segment explicitly stops resolution until the next mapped segment. Empty lines, columns before the first segment, and positions beyond the artifact's last line remain unresolved. Null source entries remain `source_unavailable` even when `sourcesContent` is present.

The accepted profile follows the mapping delta and signed 32-bit VLQ rules in [ECMA-426 (2024), section 5.1](https://tc39.es/ecma426/2024/#sec-mappings). Original source, line, column, and name deltas carry across lines; generated columns reset on each line. Negative deltas and out-of-order generated positions are supported when the resulting coordinates stay nonnegative. The profile rejects ambiguous duplicate generated positions, malformed field counts, invalid characters, truncated VLQs, VLQs requiring more than seven encoded digits, overflow, and configured resource-limit violations. It rejects invalid mappings rather than returning partial results.

## Privacy and storage

The upload body, `sourcesContent`, `sourceRoot`, and `file` are never persisted. Source labels are display text only. Query strings, fragments, control characters, URL authorities and credentials are removed. Absolute filesystem paths and accepted URL paths become their basename; relative paths have separators and dot components normalized. Unknown schemes or malformed URL-like labels become `source-N`. Labels are capped at 512 UTF-8 bytes. Symbol names are retained as supplied, with a 256-byte cap and no control characters. Labels and names can still contain identifiers chosen by the uploader, so symbol upload access belongs to trusted build identities.

There is no URL, file, or source fetch during upload or lookup. The database stores bounded metadata and per-position index rows, so lookup reads only the relevant line range and selected dictionary entries. Hard ceilings are a 4 MiB JSON upload, 10,000 sources, 20,000 names, 100,000 generated lines, and 100,000 mapping segments; deployments can choose smaller limits. Project and global artifact counts and logical bytes are checked atomically. Logical bytes count artifact/index row keys and values, excluding database allocation overhead and usage counters. These quotas are not filesystem size limits; operators must also bound the storage volume.

On Unix, newly created directories use mode 0700 and the database uses 0600. Existing group/world-accessible or differently owned directories/files are rejected. The directory and database are opened without following final-component symlinks; the database opens relative to the checked directory handle. Database hard links and nonregular targets are rejected. The service's configured parent directory must already exist and be trusted. Creation syncs the symbol directory and its parent before reporting success. Equivalent Unix permission checks are not implemented on other operating systems.

## Private HTTP API

Both routes run on the configured private query listener. Public project keys, ingest capabilities, caller-supplied tenant/project headers, and binding overrides cannot authorize access. Blocking storage work runs outside the async runtime worker; existing global/project private request admission limits apply. Responses use `Cache-Control: no-store` and include the credential's tenant/project headers on success. Errors expose only generic HTTP status text.

Upload a raw flat source-map JSON body with `Content-Type: application/json`:

```text
POST /api/v1/rum/symbols?platform=web&application=checkout&release=1.2&build_id=abc123&artifact_id=bundle-debug-id
Authorization: Bearer <private symbols:write credential>
```

`platform`, `application`, `release`, `build_id`, and `artifact_id` are required query parameters; `architecture` is optional. Duplicate or unknown parameters are rejected. Tenant and project come only from the private credential. Uploads require `symbols:write`; `rum:read`, `replay:read`, public keys, and session capabilities cannot upload. The upload limit bounds both encoded request bytes and decoded JSON bytes; `identity` and `gzip` are supported. SHA-256 covers the exact decoded map bytes. A new artifact returns 201, an identical retry returns 200 with `duplicate: true`, and a different map at the same binding returns 409. Unsupported formats/platforms return 422; quota failures return 429 with `Retry-After`.

Resolve one exact stored error:

```text
GET /api/v1/rum/sessions/<session-id>/errors/<event-id>/symbols?stream_id=<producer-stream-id>&epoch=0&sequence=42
Authorization: Bearer <private rum:read credential>
```

`stream_id` and `sequence` are required; `epoch` defaults to zero. Other query parameters and request bodies are rejected. The route requires `rum:read`; `symbols:write` or `replay:read` alone cannot read error symbols. The engine loads the exact event at that producer position, checks its ID and error kind, and loads its stored session under one metadata snapshot and the existing erasure gate. Platform, application, release, build ID, tenant and project come from that stored session. Artifact IDs, architecture and positions come only from its stored error frames. No request can override them. Cross-scope, missing, mismatched, non-error and erased event/session lookups return 404.

A result contains `event_id`, `format`, `frame_metadata`, and one entry in `frames` per stored frame. JavaScript session formats identify `javascript_source_map_v3`; native formats are null and their frames return `unsupported_platform`. `frame_metadata: missing` with an empty frame list identifies a legacy error with no typed frame field. Individual frames return mapped labels, original positions, names, digest and match quality, or an explicit unresolved reason. Raw map bytes, source contents, generated-file URLs, local paths and internal database errors are not returned.

## Typed error frames

`Event` accepts an optional `error_frames` array only on `kind: error` events:

```json
{"artifact_id":"bundle-debug-id","architecture":null,"generated_line":12,"generated_column":8}
```

The array contains at most 64 frame objects. Each object accepts only the four fields above; fields can be absent/null when metadata is missing. Artifact IDs use `[A-Za-z0-9._-]` with 1..128 bytes, architecture uses the same alphabet with 1..64 bytes, generated lines are 0..99,999, and generated columns are 0..16,777,215 UTF-16 units. URLs, raw stack/function text, source paths, source contents, release and scope fields are rejected. Invalid frame metadata rejects the whole event batch before storage. Missing fields remain unresolved rather than selecting a filename fallback. Absent `error_frames` is omitted during serialization, preserving existing event/dedup bytes; frame JSON inside generic scalar attributes is not part of the contract.

`SymbolFrameSet::new` and `SymbolStore::resolve_frames` remain available for internal callers. Direct callers must establish session/error membership themselves; the HTTP route uses the engine method that performs those checks under the erasure gate. The browser SDK can capture these typed frames only for explicitly configured exact generated asset URLs; it does not fetch source maps or retain raw stacks. Native SDK frame capture and native symbol formats remain separate work.

## Configuration and lifecycle

The service opens `data_dir/symbols/symbols.redb` separately from session metadata. Configure lower limits in a strict `[symbols]` TOML table; omitted fields use `SymbolLimits` defaults. For example:

```toml
[symbols]
max_upload_bytes = 1048576
max_artifacts_per_project = 128
max_project_bytes = 67108864
max_artifacts = 512
max_store_bytes = 268435456
```

Other bounded fields are `max_sources`, `max_names`, `max_segments`, `max_generated_lines`, and `max_coordinate`. Absolute store ceilings are 1,024 artifacts/256 MiB per project and 4,096 artifacts/1 GiB globally. Symbol logical-byte quotas are separate from the RUM session/event quota. Existing Unix permissions/link checks apply at startup. Build artifact bindings persist across service restarts; session erasure blocks symbol reads through that session and does not delete shared build artifacts. There is no public artifact listing, raw-map download, replacement, deletion or retention endpoint. Bound the storage volume and manage offline artifact retention until that lifecycle is implemented.

## Verification

`cargo test -p artemis-rum --test symbols` checks identity isolation, reopen/dedup/conflict behavior, mapping gaps, private labels and discarded content, malformed uploads, bounds, quota rollback, and Unix permissions/link rejection. The offline oracle fixture is a subset of the official [TC39 source-map tests](https://github.com/tc39/source-map-tests), revision `bc255a703449b2bc10989772d940df5bf37acf4f`. It includes basic mappings, negative deltas, continuation digits, all segment forms, column resets, and cross-line state. Expected positions come from the upstream test actions; source contents were removed from the copied map fixtures. The upstream license accompanies the fixture in `services/artemis-rum/tests/fixtures/symbols/LICENSE-tc39.md`.

Validation recorded on 2026-11-23: all ten symbol integration tests passed, including all eleven copied TC39 oracle cases. `cargo clippy -p artemis-rum --all-targets -- -D warnings` passed. The tests also verify that structured frame resolution derives the binding from stored session metadata and reports unsupported native platforms explicitly. The full `cargo test -p artemis-rum` suite passed 69 tests, including four symbol HTTP tests for permissions/scopes, immutable uploads, quota/size rollback, exact stored-error membership, wrong releases, legacy/native results, reopen and erasure. These checks establish the authenticated JavaScript storage and stored-error resolver flow; Browser symbol capture has 42 passing SDK unit tests across the package, and the actual Chromium/Rust process fixture passes manual and observed error resolution against a shipped minified esbuild bundle/map and an independent source-map-js oracle. Native formats and production end-to-end verification remain separate work.
