# Artemis RUM for Swift

Swift Package; iOS 15+, macOS 12+ for core and host tests. UIKit, SwiftUI,
CADisplayLink and MetricKit adapters compile on iOS. No third-party dependencies.
This is internal implementation, not a release/pilot declaration.

```swift
import ArtemisRUM

var options = RUMOptions(endpoint: URL(string: "https://rum.example")!,
    projectKey: "PUBLIC_INGEST_PROJECT_KEY_AT_LEAST_32_BYTES",
    application: "store", release: "1.2", buildID: "ci-build-42")
options.allowedAttributes = ["cart_size"]
options.traceHosts = ["api.example.com"]
// Optional; use a dedicated application-private Application Support directory.
// options.persistenceURL = privateDirectory.appendingPathComponent("rum-spool.json")
let rum = try RUMClient(options: options)
await rum.setConsent(rum: true) // default is denied; no bootstrap before this
await rum.startView("/products/:product")
await rum.addAction("add_to_cart", attributes: ["cart_size": .number(2)])
await rum.captureError(error) // fixed handled_error label; no raw error content
await rum.flush()
await rum.resetAccount() // call on every login/logout/account switch
await rum.setConsent(rum: false) // cancels delivery, discards memory and spool
```

Only use application-owned safe labels, route patterns, and attribute values.
An allowlist cannot recognize personal data hidden in an approved value. Attribute
keys with sensitive terms remain forbidden. Query/fragment, control characters,
raw error descriptions/stacks, request/response headers and bodies are omitted.
Network events contain duration, status and provenance, without raw URLs.

`InstrumentedURLSession(client:session:)` instruments only requests explicitly
sent through it. HTTPS exact-host allowlisting controls fresh W3C trace context;
existing application traceparent values are preserved and not falsely attributed.
Injected context is removed from redirects. It does not install URLProtocol,
swizzle URLSession or change the application's global session configuration.
Ingest uses an ephemeral session without cookies, cache or credential storage;
ingest redirects are refused. Response collection stops at 64 KiB, request idle
timeout is configurable (10 seconds default), total resource time is capped at
60 seconds. Custom transports must cooperate with cancellation and enforce their
own timeout/response limits.

Retain a `UIKitLifecycleObserver(client:)` for UIApplication notifications. Use
`View.artemisScreen(_:client:)` for SwiftUI appearance or explicit `startView` for
navigation. `recordStartup(since:)` takes the host's monotonic launch boundary;
it is not a synthetic process-start measurement. `DisplayLinkMonitor` explicitly
starts/stops foreground measurements; call `stop` when backgrounded. Its signal is
callback interval and delay count, not GPU frame time or OS hang detection.

`MetricKitDiagnostics(client:sink:)` subscribes to real OS historical diagnostic
payloads and provides bounded crash/hang/CPU/disk exception counts with interval
and provenance. Raw diagnostic JSON/stacks are never queued. The consent-gated
sink does not associate historical diagnostics with the current RUM session.
Build matching, dSYM upload/symbolication and historical session association are
still required. Apple documents MetricKit's delivery and reporting semantics in
[MetricKit](https://developer.apple.com/documentation/metrickit) and
[MXDiagnosticPayload](https://developer.apple.com/documentation/metrickit/mxdiagnosticpayload).
The minimum iOS 15 implementation uses MXMetricManager; the newer iOS 27 async
MetricManager API is outside this pinned Xcode 26.1.1 baseline.

Delivery uses one actor-owned stream, cryptographically random UUID identities,
paired caller-generated bootstrap ID/capability and HTTP v1 receipts. Bootstrap
and batch retries reuse identical payload and capability. Queue/count/byte/age
limits apply before sending. Network errors, 429 and 5xx pause automatic retries after
bounded attempts; call `flush` on an application-owned reconnect signal. An
ambiguous batch remains immutable, including across optional spool recovery.
Bootstrap requires HTTP 201, events require HTTP 200 and a receipt with a boolean
`duplicate` field. Permanent 4xx (including 404/409/413, excluding 429) retire the
invalid session and purge its queue; new capture uses fresh credentials. New
events cannot replace an ambiguous batch's sequence. Expiry drops the context rather than
creating a gap. Stats expose sent/dropped/retry/failure/queue counts.

The spool is opt-in, atomic, bounded, pre-sanitized, backup-excluded and mode 0600;
iOS applies complete-until-first-authentication file protection. It includes the
short-lived ingest capability, so never put it in shared storage. Startup does
not read it until explicit consent. Changed application/release/build/project/
endpoint/attribute policy, TTL expiry, malformed/oversized files, revocation or
account reset discard it. Offline recovery is best effort and does not promise
fsync durability, deletion of already-delivered server data, or recovery after
an OS purge. Use only one client per spool file. Capture debounces snapshots for 100 ms. A
serial utility worker performs full-spool encoding, validated restore and file
I/O; it keeps at most one active snapshot and one replaceable latest snapshot.
Capture maintains queue byte totals incrementally and never waits for spool I/O.
Only single-event size encoding occurs on the capture actor, bounded by the event
schema. `await rum.checkpointPersistence()` forces a checkpoint when the host is
about to suspend; events added since the debounce window began can be lost on
process termination before a checkpoint. `flush()` checkpoints the immutable
pending batch before sending and checkpoints its final state before returning.
`setConsent(rum:)`, `resetAccount()` and `stop()` are asynchronous: revoke/reset
fence the old generation and await the serial purge barrier, so an old in-flight
write cannot recreate the file after completion. Await these methods before
starting a new account's capture. Persistence failures appear in `getStats()`.

A host debug benchmark held disk writing blocked while enqueueing 4,000 events.
Four groups of 1,000 captures at queue sizes 1/1001/2001/3001 took
9.37/8.75/12.16/14.29 ms on this development host. A separate stress test submitted
1,001 snapshots during a blocked write: two snapshots were encoded/written,
with an observed maximum of two outstanding snapshots. These are repeatable
internal measurements, not physical-device performance guarantees.

Validation:

```sh
swift test --package-path sdk/ios
cd sdk/ios
xcodebuild -scheme ArtemisRUM -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
xcodebuild -scheme ArtemisRUM-Package -destination 'platform=iOS Simulator,name=iPhone 17 Pro,OS=26.1' OTHER_SWIFT_FLAGS=-strict-concurrency=complete CODE_SIGNING_ALLOWED=NO test
```

Host tests cover consent/masking, receipt sequence, immutable retries/concurrent
flushes, revocation during suspended bootstrap, queue overflow/account reset,
configuration bounds, offline spool recovery, explicit denial purge, privacy policy
change, and six malformed/tampered spool variants. Additional tests block disk writing during revoke/regrant, verify the two-snapshot
bound, check strict statuses/receipt types and measure capture scaling. Latest
host run: 22 tests pass; iPhone 17 Pro iOS 26.1 simulator: 24 tests pass
(including two UIKit cases), with complete strict-concurrency checking and no
Swift concurrency warnings. Simulator capture groups measured 6.71/6.78/10.78/9.60 ms.
The iOS-only fixture exercises UIKit notification capture and consent.

All callback adapters synchronously capture a `RUMCaptureLease` before starting
asynchronous work. The core rejects an old lease after consent changes, account
reset, or transfer from another client. UIKit's deferred-background regression
also verifies an old callback cannot flush a new account's queued events.
Display-link aggregates reset at lease changes. The weak display-link proxy
invalidates the link on its next callback when its monitor is released; call
`stop()` explicitly when backgrounding to stop immediately. Hosts with their own
asynchronous callback adapters can use `captureLease()` followed by
`addEvent(_:name:attributes:lease:)`.

The host collector executable exercises the actual RUM client, URLSession byte
transport and scoped network adapter against a real HTTPS collector:

```sh
swift build --package-path sdk/ios --product ArtemisRUMCollectorFixture
ARTEMIS_RUM_ENDPOINT=https://localhost:8443 \
ARTEMIS_RUM_PUBLIC_KEY_FILE=/private/path/public-key \
ARTEMIS_RUM_TEST_CA_FILE=/private/path/ca.crt \
ARTEMIS_RUM_BACKEND_URL=https://localhost:9443/fixture/backend \
sdk/ios/.build/debug/ArtemisRUMCollectorFixture
python3 tests/integration/rum_native.py --platform ios
```

The fixture's test CA is trusted only by its own URLSession delegate, with SSL
hostname verification and explicit certificate anchors. It does not modify global
trust. Its stdout contains only JSON `session_id`, `sent`, and `revoked`; failure
diagnostics contain static stage labels, HTTP status codes and numeric errors.
The integration run passed wrong-CA and wrong-hostname rejection before session
creation, HTTPS upload, consent/revoke, prequeue privacy,
project isolation, native request correlation to a durable backend trace,
SIGKILL recovery and durable logical erase. This is host validation, not a
physical-device or pilot result. The byte transport's per-task redirect delegate
explicitly forwards authentication challenges to any supplied scoped session
delegate, preserving custom trust evaluation while still refusing redirects.
Non-server-trust authentication challenges are canceled rather than forwarded;
custom configuration headers and credential storage are cleared. Direct delegate
regressions cover redirect refusal and Basic/Digest/client-certificate rejection.

Objective-C consumers can link the `ArtemisRUMObjC` dynamic product and import the
generated `ArtemisRUM-Swift.h` header. `ARTMClient` owns the same Swift actor core:

```objc
NSError *error = nil;
ARTMClient *rum = [[ARTMClient alloc]
    initWithEndpoint:[NSURL URLWithString:@"https://rum.example"]
    projectKey:@"PUBLIC_INGEST_PROJECT_KEY_AT_LEAST_32_BYTES"
    application:@"store" release:@"1.2" buildID:@"ci-build-42"
    allowedAttributes:@[@"cart_size"] error:&error];
[rum setRUMConsent:YES completion:^(NSError *grantError) {
    if (grantError) return;
    [rum recordView:@"/products/:product"];
    [rum recordAction:@"add_to_cart" attributes:@{@"cart_size": @2}];
    [rum flushWithCompletion:^(NSError *flushError) {
        // Flush completion means the bounded attempt finished; inspect stats for delivery outcome.
    }];
}];
```

Consent/reset/flush/stats calls return a boolean admission result. Accepted
controls complete in FIFO order on the main dispatch queue, with error code 1 for
saturation and 2 for a superseded consent/account generation. Wait for successful
grant completion before producing events. Producer calls synchronously capture
the current lease and sanitize labels/approved attributes before the bridge queue;
raw NSError details and invalid enum values are discarded. The bridge has one
driver, at most 128 queued commands and one reserved denial/reset slot. New
producer commands are dropped at saturation and counted; check a false control
admission result before retrying. Revoke/reset synchronously fence callbacks and
cancel active RUM delivery, then their completion waits for the actor's policy
transition and disk purge. `stopWithCompletion:` applies denial. Statistics use
`queuedItems`, `queuedBytes`, `dropped`, `sent`, `retries`, and `failures` keys.
Callbacks need not be on the process's original OS thread in a command-line
program using `dispatch_main`; they always execute on the main dispatch queue.

`python3 sdk/ios/Fixtures/ObjectiveC/run.py` builds the actual dynamic library,
generates its Swift interoperability header, compiles a real `.m` consumer with
clang and runs it against an internal loopback HTTP collector. It passed five
events over two sessions, ordering, masking, account reset, stop and stats. HTTP
is limited to loopback; this fixture installs no trust roots or reader credentials.
The script pins Xcode 26.1.1 when installed and resolves its macOS SDK explicitly
to avoid mixing CommandLineTools SDK and linker versions.

Host-installed React Native/Flutter bridges can choose
`RUMOptions.platform = .reactNative` or `.flutter` before constructing their one
authoritative native client (default `.ios`). Bootstrap and persistence bind the
platform. Ordered language bridges use `beginBridgeTransition()` synchronously
at admission, execute `applyBridgeConsent`/`applyBridgeAccountReset` FIFO, then
await `completeBridgeTransition(ticket)`. The opaque ticket holds native capture
and delivery through asynchronous disk work; only the latest ticket can reopen
them. A superseded denial/reset still purges, even when its completion is stale.
The Objective-C and React Native drivers reserve a purge slot under saturation.
Direct native consent/reset invalidates older bridge controls. A direct native
grant that overtakes pending bridge transitions first purges the old context, so
it cannot skip a queued denial's account boundary.
`pauseCaptureForBridge()` is a lower-level transient cancellation/lease fence;
it neither purges nor protects a queue of subsequent consent controls. Use the
same client instance for bridge and native adapters rather than another session.

The checked-in `Fixtures/iOSApp/ArtemisRUMFixture.xcodeproj` is a runnable UIKit
application with a SwiftUI route. It uses the actual Swift SDK and a fixture-only
bounded collector substitute; the separate HTTPS collector fixture remains the
proof of actual service transport. Its XCUITest passed on iPhone 17 Pro / iOS 26.1
with Xcode 26.1.1 (21.0 seconds): default denial, typed private input, UIKit and
SwiftUI navigation/actions, account rotation to a second native session, actual
home/foreground lifecycle, payload privacy audit and revoke. It captures no
renderer snapshots and explicitly labels replay unavailable.

```sh
python3 sdk/ios/Fixtures/iOSApp/generate_project.py
xcodebuild -project sdk/ios/Fixtures/iOSApp/ArtemisRUMFixture.xcodeproj \
  -scheme ArtemisRUMFixture \
  -destination 'platform=iOS Simulator,name=iPhone 17 Pro,OS=26.1' \
  -derivedDataPath /tmp/artemis-ios-app CODE_SIGNING_ALLOWED=NO test
```

The project has no external generator dependency; its Python generator is
idempotent. The simulator candidate minimum is iOS 15, compiled with SDK 26.1;
this is not evidence from an iOS 15 runtime or physical device. The UI test awaits
an actual foreground-ready witness and taps Audit using its current frame center
to avoid a stale XCTest activation point during return from the app switcher.
Latest strict SDK run has 26 simulator cases in
`artifacts/rum-native/ios-simulator-tests.log` and 24 host cases in
`/tmp/artemis-ios-host-tests.log`. Additional evidence:
`/tmp/artemis-objc-fixture.log` (clang/runtime), `/tmp/artemis-ios-app.log` (app UI)
and `/tmp/artemis-ios-concurrency.log` (host complete-concurrency build).

Open release gates: native crash stack collection, matching dSYMs and historical
session linkage; MetricKit diagnostic delivery on physical release devices;
hang/hitch calibration and performance budgets on physical devices; iOS 15
runtime compatibility testing; renderer replay and shared native codec; SwiftUI
renderer fixtures. Replay is not implemented or advertised. No deployment or
pilot is performed by this package.
