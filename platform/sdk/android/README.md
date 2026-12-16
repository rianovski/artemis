# Artemis Android RUM

Internal development SDK, API 26+. This implements RUM collection/transport; it is not a completed phase 15 or a release candidate. No pilot is authorized before all platform gates in the project plan.

Three SDK modules are independently consumable: `core` (Kotlin/JVM transport and privacy), `lifecycle` (Android AAR lifecycle/frame/OS-exit adapters), and `okhttp` (explicit network interceptor). The `collector-fixture` Java executable and `device-fixture` Android Views/Compose app are internal verification applications. All use Kotlin 2.2.21/JDK 17; Android builds use AGP 8.11.0, compile SDK 36 and minimum SDK 26, pinned Gradle 8.13 with distribution SHA-256. Kotlin emits Java 17 bytecode; Android Gradle performs normal D8 desugaring. Consumer applications must use a compatible Android build toolchain.

```kotlin
val rum = ArtemisRum(RumConfig(
    endpoint = URI("https://rum.example.com"),
    publicProjectKey = "<public project ingest key, at least 32 printable bytes>",
    application = "shop", release = "1.0.0", buildId = "android-100",
    labels = setOf("Home", "Checkout", "purchase", "payment_failed", "/orders/{id}", "foreground", "background", "frames", "startup"),
    metricKeys = setOf("frame.duration_ms", "frame.dropped_reports", "startup.duration_ms"),
    traceHosts = setOf("api.example.com"),
))
// After application-owned consent UI has granted RUM:
rum.setConsent(true)
val lifecycle = ActivityRum.install(application, rum,
    mapOf(HomeActivity::class.java to "Home"), "foreground", "background")
val frames = WindowFrames(window, rum, "frames")
rum.screen("Checkout")
rum.action("purchase")
rum.error("payment_failed") // predefined error code; never pass a Throwable message.
rum.metric("startup", "startup.duration_ms", measuredStartupMs)
val http = OkHttpClient.Builder().addNetworkInterceptor(RumInterceptor(rum) { url ->
    if (url.host == "api.example.com" && url.encodedPath.startsWith("/orders/")) "/orders/{id}" else null
}).build()
// Logout/account switch closes adapters and drops all queued data; reattach adapters if appropriate.
rum.resetSession()
// Revocation cancels the active collector call, future retries, and attached producers.
rum.setConsentAsync(false) // completion confirms disk/key purge; never block the UI with get().
rum.closeAsync()
```

Never configure a reader/CI credential in the SDK. Only a public project ingest key is used. Endpoint must be HTTPS with no userinfo, query, fragment, or path. Labels and metadata are static application-controlled allowlists, not data values. Application/release/build accept only bounded ASCII build identifiers. Metric attributes are allowlisted finite numbers. There is no free-text attribute, user ID, error message, stack, URL, body, header, clipboard, or view-text API. The route resolver is application code and must return a static registered template. Unknown labels/metrics are rejected before buffering. Caller-defined allowlists remain a privacy responsibility; a secret deliberately put in a static allowlist is not detected by a PII classifier.

`RumInterceptor` **must be installed using `addNetworkInterceptor`**, not `addInterceptor`: each redirect destination must pass the HTTPS exact-host allowlist. Each recorded request gets a fresh trace/span only when that destination is allowlisted. Generated trace headers inherited by a redirect are removed and recalculated. Existing application traceparent headers are preserved; the SDK does not claim their IDs as correlation. No baggage/header/body copying or global HTTP instrumentation. Resolver failure and telemetry failure do not consume the response body or replace the application request outcome. Application trace configuration remains responsible for redirects of headers it supplied itself. Network duration ends at response headers and is not a full response-download timing.

All producers begin explicitly after consent. Activity names, Intent extras, and saved instance state are never read; applications supply the class-to-screen map. Compose screens can call `screen`/`action` explicitly. `WindowFrames` reports numeric `TOTAL_DURATION` and dropped callback count on a private HandlerThread, not frame screenshots. Close a frame listener when its window is destroyed. Reset/revoke closes attached adapters; install fresh ones after a later grant/reset. Callback leases prevent requests/frame callbacks started before revoke from entering a new consent generation.

`ExitDiagnostics.collect` optionally reads up to 16 historical `ApplicationExitInfo` records on API 30+ after consent. It reads only reason/timestamp and emits OS-confirmed ANR, JVM crash, or native crash provenance with `error.previous_process: true`. Such records describe a **previous process**, not the current session; no original-session linkage or native stack is claimed. It never reads descriptions, trace streams, process names or PID. The application stores the returned timestamp to avoid duplicate historical reporting, and must choose its consent/account boundary for historical records. API 26–29 returns `supported: false`. There is no unsafe default uncaught-exception handler or signal handler.

Transport/session behavior:

- Cryptographically random 128-bit session/stream/event/batch IDs; a separate random 256-bit capability. Idempotent bootstrap uses both `X-Artemis-Session-Id` and `Authorization: Bearer`, plus the public key. Ambiguous bootstrap reuses identical metadata and credentials; no public-key-only resumption.
- Immutable retry bodies and batch IDs until a receipt matches batch ID and first/last sequence. Sequence only advances on a matching receipt. Invalid/oversize receipts do not advance. Terminal 400/401/403/404/409/410/413/422 drops that identity; no automatic retry into an erased/forbidden session.
- Consent starts off; replay consent remains false. A single daemon worker performs bootstrap/encoding/upload. Flush calls coalesce to avoid an unbounded worker-task queue. Automatic retries use a configurable attempt budget, bounded jitter and Retry-After; exhaustion pauses until an explicit flush. Dedicated collector OkHttp has no cookies, redirects, cache, application interceptors, or transparent connection retry; default connect/read/write/total-call timeout is 5 seconds, response limit 8 KiB.
- Default queue 512 events or 512 KiB; batch at most 256 events/64 KiB; hard batch configuration cap 200 KB below service body cap. Default monotonic queue TTL 5 minutes. Drop new events under pressure; never alter an inflight batch. TTL/session-capability expiry abandons the whole stream to avoid a sequence gap. Stats expose queued events/bytes, cumulative drops, sent events, retry/failure counts, paused state and spool failures. A separate expiry task also expires queues while retries are paused. Session reset, TTL expiry, and consent revoke erase the memory queue.
- Optional `RumSpool` persistence runs on the worker and retains one pending snapshot. `EncryptedFileSpool` stores AES-GCM ciphertext in Android `noBackupFilesDir` using a non-exportable Android Keystore key; hardware backing depends on the device. Pass it as the collector's `spool` argument, grant consent, then await `restore()` before installing producers. Restore checks project/policy binding, TTL, event types/IDs/allowed metadata, byte limits and immutable pending payloads. Explicit denial, reset and close immediately invalidate the generation, cancel transport/producers, and clear memory. Their `setConsentAsync(false)`, `resetSessionAsync()` and `closeAsync()` futures finish after worker-ordered disk/key purge; use these before transferring spool ownership or completing an account boundary. Their synchronous wrappers return immediately. A process crash can recover the last completed snapshot. Worker/file failures remain best effort and are not a substitute for the server receipt contract. Snapshot encoding/validation and all disk/Keystore calls run off the application thread. A blocked disk write does not hold the capture lock. One coalesced pending persistence update, restore future and purge barrier bound worker backlog. Worker FIFO plus generation fences discard stale writes/loads across revoke/regrant. A single SDK instance owns each spool; do not share it between live instances. Java/Android immutable objects can remain reachable in an in-flight cancelled operation until it returns; this does not authorize a subsequent upload. Temporary snapshot byte arrays are cleared after use.

Build and test from this directory:

```sh
# Use an installed JDK 17 and an Android SDK containing platforms;android-36.
export JAVA_HOME=/path/to/jdk17
printf 'sdk.dir=/absolute/path/to/android-sdk\n' > local.properties
./gradlew :core:test :okhttp:test :lifecycle:assembleRelease :lifecycle:lintRelease
```

`local.properties`, Gradle build outputs, and local tool caches are ignored. The AAR is `lifecycle/build/outputs/aar/lifecycle-release.aar`; core and optional HTTP adapter are JVM JARs with normal Gradle dependencies, not fat AARs. No Maven publication is configured yet.

Verified on this host 2026-11-20: JDK `/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home` (17.0.21; existing installation ~305 MiB), existing Android SDK `/Users/cstmohfe0105/Library/Android/sdk` (~8.7 GiB), API 36; no JDK/SDK download or global configuration change. AGP reports an SDK metadata XML-version warning; AAR and lint still pass. Twenty-one JVM tests cover default-off consent, secret sentinels, immutable retries, bad receipt, TTL/count caps, generation/late-ack cancellation, lease tracing, terminal reset, caller-mutation safety, real collector response/deadline/cookie/redirect bounds, HTTPS cross-host redirects and response preservation. See local Gradle XML/HTML test reports. A preexisting API 36 ARM emulator (`artemis_spike`, serial `emulator-5580`) was booted headlessly with `-read-only -no-snapshot`; no user AVD image was modified. Emulator evidence is distinct from physical-device support.

Additional review tests cover retry exhaustion and explicit resume, identical ambiguous batch recovery, initial-denial purge and tampered-spool rejection. Queue stats include sent events, retry/failure counts and paused state. Latch-controlled tests block storage while capture, revoke and regrant complete; check a 2,000-event burst coalesces writes; and fence a delayed restore across an account boundary. Per-event capture overhead still needs measured device validation.

Remaining gates: physical API 26/current devices and Views/Compose fixtures; native runtime/R8 validation and symbol pipeline; original-session crash linkage and raw native crash capture; foreground hang detection and startup instrumentation; physical-device encrypted spool/relaunch validation; release-device performance/energy/thermal measurements; full Views/Compose replay; runtime deletion/restore propagation; package publication/signing/SBOM; end-to-end collector/backend trace evidence. Frame/OS-exit adapters remain unvalidated on physical devices. Keystore and the Views/Compose smoke fixture have emulator coverage only. These gaps keep phases 15/17/18 incomplete.

Dependency sources: [AGP 8.11 compatibility](https://developer.android.com/build/releases/agp-8-11-0-release-notes), [Kotlin Gradle compatibility](https://kotlinlang.org/docs/gradle-configure-project.html), [OkHttp interceptors](https://square.github.io/okhttp/features/interceptors/), [Activity lifecycle callbacks](https://developer.android.com/reference/android/app/Application.ActivityLifecycleCallbacks), [frame metrics](https://developer.android.com/reference/android/view/Window.OnFrameMetricsAvailableListener), [process exit diagnostics](https://developer.android.com/reference/android/app/ApplicationExitInfo). Pinning does not constitute a current dependency/security audit; that remains a release gate. Dependencies retain upstream Apache-2.0 licenses; Kotlin/serialization Apache-2.0, OkHttp Apache-2.0.


The Java collector fixture uses the production SDK transport with ordinary JVM TLS verification and no embedded reader credential:

```sh
./gradlew :collector-fixture:installDist
export ARTEMIS_RUM_ENDPOINT=https://localhost:9020
export ARTEMIS_RUM_PUBLIC_KEY_FILE=/private/path/public-project-key.txt
# Optional: make an actual HTTPS backend request with host-allowlisted trace propagation.
export ARTEMIS_RUM_BACKEND_URL=https://localhost:9443/fixture
# For an internal CA, import its PEM certificate with keytool into a private JVM truststore.
# Keep certificate checks enabled; configure trust via JAVA_OPTS for this fixture process only.
export JAVA_OPTS='-Djavax.net.ssl.trustStore=/private/path/truststore.p12 -Djavax.net.ssl.trustStorePassword=fixture-password'
collector-fixture/build/install/collector-fixture/bin/collector-fixture
```

It prints one JSON line with session ID, acknowledged event count, whether a real backend request was made, and revocation result. It sends synthetic static screen/action/error/startup events; the startup value is fixture data, not a benchmark. The optional backend request uses the actual OkHttp adapter. Query authorization and trace-backend assertions belong to the root integration runner; the fixture never reads a reader token or prints capabilities.

Run emulator checks against an already-running internal emulator:

```sh
export ARTEMIS_ANDROID_SERIAL=emulator-5580
export ARTEMIS_ANDROID_ADB=/absolute/path/to/android-sdk/platform-tools/adb
scripts/verify-emulator.sh
```

The script builds the release AAR/APK, runs JVM tests and Android lint, then executes Keystore and Views/Compose instrumentation. It runs `ProcessSpoolTest` twice with explicit seed/recover modes and force-stops only the synthetic `io.artemis.rum.android.test` process between them. Recovery compares the exact ambiguous batch hash across separate processes before revoking and purging. Ordinary connected tests intentionally skip this two-invocation test; the script requires both explicit invocations to report `OK (1 test)`.

`device-fixture` shows native Views, a password field, a Compose area and deliberate secret canaries. Its default transport is offline and it records only allowlisted screen/action/error/frame metadata. It starts with consent off; granting consent attaches lifecycle/frame adapters, and revoking it clears the queue. The Compose UI smoke test clicks both native and Compose controls before and after revocation. This is RUM fixture coverage, not Views/Compose replay support. Launch the debug APK with `adb shell am start -n io.artemis.rum.fixture/.FixtureActivity`. Release APK output is unsigned; R8/minimum-OS/physical-device gates remain open.

Concrete emulator evidence on 2026-11-20: Keystore instrumentation passed three tests (roundtrip/tamper/permissions/bounds, revoke purge, stale lifecycle callback); the ordinary process-boundary test was skipped by design, then explicit seed and post-force-stop recover invocations each passed one test. The Views/Compose UI instrumentation passed one test and its unsigned release APK built. `verification/emulator-api36.txt` records the checked commands and report paths. Gradle heap is set project-locally to 2 GiB with two workers because the default 512 MiB heap exhausted memory during Compose D8 merging. Lint has zero errors and dependency-update warnings; Compose's packaged graphics library could not be stripped, which does not imply it has been native-symbol validated.
