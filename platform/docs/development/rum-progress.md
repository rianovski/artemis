# RUM implementation progress

> **Dibekukan 2026-11-24** atas keputusan owner: prioritas pindah ke
> [kesiapan Artemis menggantikan Artemis hub](artemis-hub-readiness-plan.md).
> Catatan di bawah berhenti diperbarui 2026-11-22; pekerjaan Codex sampai
> 2026-11-24 17:00 (player replay web, Flutter replay, driver collector React
> Native) ada di baseline commit tanpa ringkasan di sini. Jangan lanjutkan RUM
> sebelum owner mencairkannya.

Updated 2026-11-22. Phases 10–16 and operational packaging in 18 have work in progress; no whole phase is marked complete. Phases 17 and 19 remain planned. The owner requires all implementation and internal testing before the final pilot. No pilot or user deployment has run.

## Implemented

- Rust `artemis-rum` process with distinct public/private/admin listeners, strict config, TLS, credential/project separation, exact-origin browser CORS and bounded admission/body decoding.
- Private redb metadata store with atomic event/receipt/cursor accounting, quotas, ordered session/stream/event pagination, tombstones and restart recovery. Read access is independent from write capability expiry.
- Consent-gated TypeScript browser transport with prequeue sanitization, bounded memory and batches, periodic/manual flushing, stable retry identities, response deadlines, explicit actions/views and opt-in navigation/error listeners.
- Internal integration against a real server process and Chromium, including scope isolation, privacy sentinels, lost acknowledgement, abrupt process termination, durable retry/deletion, CORS and consent revocation. Real HTTPS tests for both listeners also verify rejected certificates and invalid startup.
- Existing gateway uses the shared TLS implementation and retains its TLS regression test.
- Independent deletion ledger, hash chain, separately retained anchor and metadata checkpoint; explicit initialization/migration/verification; current witnesses replay deletion before an old metadata snapshot becomes ready. Read concurrency remains available; ambiguous deletion failures poison readiness until recovery.
- Optional numeric web performance and fetch/XHR/resource instrumentation with consent cleanup, W3C propagation constrained by origin/redirect policy, and a Chromium TTFB/FCP comparison against pinned web-vitals.
- Browser network events resolve to actual stored Artemis backend spans with matching trace and parent IDs in the real Chromium integration.
- Consent-preserving web account reset, template-only History navigation, stale callback/metric fencing, independent tab/reload sessions and real Chromium BFCache tests. Terminal responses pause automatic capture until explicit resumption, preventing self-generated rejection loops. Latest web checks: 32 unit tests, five Chromium lifecycle cases and process/trace integration pass.
- Credential-scoped explorer API: creation-time/platform/application/release/error filters, session summaries, merged timeline and bounded overview pages. A page scans at most 500 candidates; empty filtered pages retain continuation. Latest web vital instances replace prior values and distinguish missing measurements. Timeline indexes reference canonical events without duplicating their payload. Projection backfill, quota accounting, deduplication and deletion/restore are tested together.
- Scoped error groups by sanitized name/type, exact observed event/unique-session/release counts, session links and timeline group IDs. Shared accounting, quota rollback and deletion/restore are tested. Grouping is explicitly generic and unresolved; symbolication is not implemented. The service suite now has 54 passing tests, including replay storage and HTTP authorization.
- Grafana Go resource adapter with server-only encrypted reader credentials, fixed organization/project grants, scope attestation, strict read routes, TLS/redirect checks, bounded responses and admission. SDK-level HTTPS/race tests and actual Grafana 13.3.0 Docker integration pass across four scopes, including role/login grants, scope attestation, secret handling and TLS negative cases. The minimum Go toolchain is 1.27.4; govulncheck v1.10.0 reports zero findings. The frontend remains an internal loading stub.
- Swift Package and Android Kotlin/Java core with native adapters, bounded background persistence, generation-fenced revoke/reset, immutable retries and optional offline spools. Slow-disk tests cover capture, coalescing, revoke/regrant and cleanup. Android uses Keystore AES-GCM; iOS uses protected application-private files.
- Android: 21 JVM tests, three Keystore/lifecycle emulator tests and one Views/Compose fixture test passed. Separate seed, force-stop and recover invocations verify the exact unacknowledged batch across processes. Release AAR and unsigned fixture APK build. Evidence: `sdk/android/verification/emulator-api36.txt`.
- Host Java and Swift executables send five events each to the real HTTPS collector, exercise consent/privacy, private scope isolation, indexed summaries/timeline, backend trace correlation, SIGKILL recovery and logical erase. Test CA trust is scoped to each fixture, with hostname verification retained. This host integration does not replace physical Android/iOS device testing; neither native SDK is a complete phase 15 deliverable yet.

- Replay storage API for explicitly opted-in web sessions: pinned rrweb 2.2.2 envelope, separate reader permission, bounded compressed immutable blobs, checksum verification, transactionally charged metadata/dedup/cursors, explicit checkpoint/gap dependencies, startup orphan recovery and fail-closed live-blob validation. Store and real HTTPS/SIGKILL/restore/deletion tests pass. This does not yet supply a recorder or player.
- iOS: real Objective-C compiler/runtime fixture passes five events over two sessions; runnable UIKit/SwiftUI app XCUITest passes. Latest core host suite has 24 tests and strict iOS 26.1 simulator suite has 26. Bridge transition tickets keep native capture/delivery held through async controls; stale grants cannot reopen a newer fence.
- React Native foundation: TypeScript facade/adapters, actual Kotlin/Swift TurboModules and native-authoritative queues. Android release APK and iOS release simulator builds and actual Hermes/Fabric JS execution pass; Android native ownership instrumentation, seven TypeScript tests and four Swift bridge ordering/saturation/native-control tests pass. Both runtime fixtures currently use offline native transports. Full platform transport, diagnostics, symbols and performance matrices remain open. Flutter 3.50.1 / Dart 3.14.0 is installed in a versioned user cache from the SHA-256-verified official archive; no global PATH changed. Its Artemis SDK is not implemented yet.

See the [service contract](../../services/artemis-rum/README.md), [web SDK](../../sdk/web/README.md), [Android SDK](../../sdk/android/README.md) and [iOS SDK](../../sdk/ios/README.md). The service uses redb 4.6.0; existing locked dependency versions were preserved. Web development dependencies are TypeScript 5.9.3, Playwright 1.65.1 and web-vitals 6.2.3 as a comparison fixture. The runtime web SDK includes attributed numeric algorithms and no runtime package imports.

## Reproducible checks

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cd sdk/web
npm ci
npx playwright install chromium
cd ../..
make rum-test
python3 tests/integration/gateway_tls.py target/debug/artemis-gateway
# On macOS with Xcode, JDK 17 and Android SDK configured:
make rum-native-test
make rum-replay-test
make grafana-rum-test
```

Local machine: macOS ARM64. `artifacts/rum-foundation/` holds local service/browser test logs; `artifacts/rum-native/collector-integration.log` records the host native end-to-end result and `artifacts/rum-native/android-sdk/` contains bounded emulator/JVM reports. The new CI job runs the RUM target on Ubuntu with Node 22 and Chromium; adding it does not establish a successful hosted CI run. These are internal fixtures, not pilot traffic. Functional correctness does not prove the planned CPU, memory, battery or latency targets.

Initial foundation verification had 199 workspace Rust tests and 19 SDK tests passing, with the Chrono maintenance advisory still blocking the audit. The [21 November migration](../security/chrono-migration-2026-11-21.md) removes all resolved Chrono references, including the parser dependency, with no new audit exception. Its full all-feature workspace check passed 357 tests, Clippy and formatting; `cargo audit --deny warnings` passed with zero vulnerabilities/warnings under the unchanged existing bincode policy exception. This count includes 133 upstream parser tests/doctests, plus later service changes are recorded separately. Current release images still require rebuild and scanning.

## Remaining gates

| Area | Work still required |
| --- | --- |
| Baseline/security | Maintain the documented parser patch and existing bincode exception, rebuild scanned release artifacts, device/renderer feasibility fixtures and benchmark baselines |
| RUM storage/operations | Retention/compaction policy, deletion-ledger capacity sizing, free-space/ENOSPC and cancellation stress, bounded outbox/projections, IP/session/global abuse limits, sampling policy, telemetry, packaging |
| Web RUM | Browser-wide metric parity, sampling, framework router/browser matrix beyond current Chromium fixtures, sourcemaps and overhead measurements |
| Exploration | Grafana frontend/browser integration, timeline/waterfall UI, semantic/symbolicated error grouping, release comparison UI, distributions and symbols; bounded error/session APIs and backend adapter exist |
| Web replay | Recorder, safe masking, bounded producer chunks/pre-error buffer, player/seek, retention and consent rotation; storage/deletion foundation is tested |
| Native/framework SDKs | Complete Kotlin/Swift runtime/diagnostic tests and efficiency, historical crash/symbol linkage; complete React Native instrumentation/transport and Flutter implementation; real-device and minimum-OS verification |
| Mobile replay | Views/UIKit, Compose/SwiftUI, Fabric and Flutter renderer adapters with explicit component support matrices |
| Final readiness | Full cross-platform hardening/release artifacts, then phase 19 pilot |

Session deletion removes replay blob files, but old redb pages and backups remain outside the physical purge guarantee. Restoring old metadata requires the independently retained current ledger and anchor; rolling back every witness together cannot be detected locally. Storage must stay unready on missing/stale/mismatched witnesses. The replay reader permission is implemented on the Rust API; symbols upload and frontend replay grants are not yet connected.
