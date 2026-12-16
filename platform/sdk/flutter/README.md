# Artemis Flutter RUM

Internal Flutter 3.50.1 / Dart 3.14 package for Android (API 26+) and iOS (15+).
The host installs one configured Kotlin/Swift client before the Flutter engine
registers the plugin. Dart and native events use that same session, queue,
persistence policy and uploader. Dart receives an opaque capture lease and
bounded static label/numeric-key policy, without project credentials or ingest
capabilities. Consent starts denied.

Android calls `ArtemisFlutter.install(client, ArtemisFlutter.Policy(labels,
metricKeys))`; include the native core as `:artemis-rum-core`. Set its
`RumConfig.platform` to `flutter`. iOS calls `FlutterHost(client:labels:metricKeys:).install()`
and sets `RUMOptions.platform = .flutter`. The plugin pod depends on the shared
`ArtemisRUMCore` pod; add that pod from `sdk/ios`. See the example native hosts.
Current iOS integration uses CocoaPods and project-local Flutter configuration;
Swift Package Manager plugin integration remains open.

```dart
final rum = await ArtemisRum.connect();
await rum.setConsent(true); // Only after the application's consent decision.
await rum.screen('Home');
await rum.action('tap');
await rum.resetAccount(); // Await at every account boundary.
await rum.setConsent(false);
rum.dispose();
```

The host must approve static labels and numeric keys. Error APIs accept static
codes. No raw error descriptions, stacks, route arguments, URLs, headers, request
bodies or response bodies enter the channel. Approved metrics must be finite.
Unapproved hook codes/network route labels are discarded before adapter retention.
Dart limits producer calls to 64 outstanding (configurable 1–256), 16 controls
plus one reserved denial/reset, and 32 attached resources. Swift has an ordered
128-command queue and a reserved denial/reset slot. Native denial/account fences
reject old asynchronous callback leases. Controls synchronously detach Dart error
and timing hooks; create fresh adapters after a new grant. A rejected/superseded
control returns false and leaves the Dart connection fenced.

Optional adapters:

- `navigator()` observes Navigator push/pop/replace using host-approved route
  names, without route arguments. Supply it as a Navigator observer.
- `httpClient(inner, route: '/orders/{id}')` and
  `dioInterceptor(route: '/orders/{id}')` measure request completion metadata.
  They preserve application requests, responses and errors; `http` duration ends
  when response headers arrive. Set `nativeNetwork: true` in the native host to
  suppress duplicate Dart network events. Closing the HTTP wrapper closes its
  supplied inner client.
- `frameworkErrors()` preserves the previous FlutterError handler.
  `asyncErrors()` preserves PlatformDispatcher's handler and return value.
  `isolateErrors(isolate)` attaches an explicit isolate error listener, discards
  raw messages/stacks and removes the listener on detach. These hooks do not
  claim crash recovery, symbolication or Dart source-map integration.
- `lifecycle()` explicitly observes resumed/paused callbacks using approved
  foreground/background labels and detaches on consent/account changes.
- `frameTimings()` records actual engine build/raster durations, averaging up to
  120 frames per engine callback. Approve `flutter.build_ms` and
  `flutter.raster_ms`. Debug timings include engine/framework debug overhead;
  physical profile/release measurements are required for performance budgets.

## Replay capture foundation

`rum.replayController()` starts with separate replay consent denied. Mount
`ArtemisReplayBoundary(controller: replay, child: app)` around the region to
inspect, then call `replay.setConsent(true)` after the application's replay
consent decision. RUM consent must also be enabled. `takeFrames()` drains the
bounded local queue; this foundation does not upload replay frames. Native
consent/account operations dispose the controller and purge its retained frames.
Create a new controller after each consent/account boundary.

Checkpoints use `codec: artemis.mobile@1`, `renderer: flutter`, monotonic
sequence/time, viewport and parented geometry nodes. No raw text, editable values,
image pixels, URLs or runtime widget names are retained. Text/input/image nodes
are privacy placeholders; platform views and custom painting are unsupported
placeholders. Layout boxes preserve geometry; ColoredBox preserves its numeric
background color. This is a masked structural representation, with no text shape,
font, clipping, transform, image, animation or custom-painted visual fidelity.
It is not an rrweb stream.

Capture runs after application-rendered frames, capped at two checkpoints per
second, 4,096 visited elements, 64 element levels, 1,024 nodes, 256 KiB per frame, 60 retained frames and
2 MiB retained encoded content. Defaults are 512 nodes/30 frames. Overflow drops
oldest frames, and truncated node traversal is explicit in the frame. Three real
Widget/RenderObject tests cover privacy placeholders, finite geometry, default
denial, queue/node bounds, account/background purge and editable-value exclusion. A safe checkpoint generated by the actual test renderer is saved as `artifacts/replay-checkpoint.json`.

Safe distributed tracing uses `tracingHttpClient(route: ..., client: httpClient)`
or `dio.httpClientAdapter = rum.tracingDioAdapter(route: ..., client: httpClient)`.
Approve the exact HTTPS origin (including any nondefault port) in the native
host's trace origin policy. These adapters control redirect handling and remove
trace context before every redirect. Existing application trace context is
preserved on the initial request and is not attributed to Artemis. The older
`httpClient` wrapper and `dioInterceptor` remain metadata adapters.

## Internal verification

Twenty Dart tests cover default denial, pre-channel privacy, producer saturation,
account-stale Navigator/HTTP work, HTTP/Dio behavior, framework/async handlers,
an actual isolate listener, actual lifecycle consent detachment, FrameTiming duration calculation and Navigator
observation. Five Swift tests with complete concurrency checking cover ordered
superseded denial, reset/grant, a reserved denial under saturation, direct
native consent overriding stale bridge controls, and one-shot network context ownership.

```sh
# Use the pinned Flutter executable without changing global Flutter settings.
flutter --suppress-analytics test
flutter --suppress-analytics analyze
swift test --package-path sdk/flutter -Xswiftc -strict-concurrency=complete
# From sdk/flutter/example:
flutter --suppress-analytics build apk --release
flutter --suppress-analytics build ios --simulator --debug
```

The example is an internal offline-transport fixture. Its automatic assertions
check default denial, native+Flutter queue ownership, safe capture, private-label
rejection, account rotation, old-connection rejection and revocation purge.
`ARTEMIS_FLUTTER_FIXTURE` reports only boolean assertions. Its Android release
uses development signing. The offline transport is not collector delivery proof.

Both installed apps also passed the real collector harness: five Flutter/native
view/action/error/network events uploaded over HTTPS; scoped CA and hostname
rejection; indexed session summary and timeline; the native HTTPS request linked
to a durable OTLP backend trace; collector SIGKILL recovery and durable logical
erase. Android ran the release APK on API 36. iOS ran the simulator debug app on
iOS 26.1 with Xcode 26.1.1; Flutter does not support simulator release builds.
The unsigned iPhoneOS release app also compiled successfully (13.6 MB); it was
not installed on a physical device. This proves native trace instrumentation through the one shared client, while
the Dart HTTP/Dio transport implementations additionally passed Android HTTPS
collector proofs with redirect trace stripping and immutable ambiguous-delivery retry.
iOS Dart transport proofs remain pending until their own reports are recorded. The fixture installs no global trust roots
and removes temporary configuration and adb forwarding when it finishes.

```sh
python3 sdk/flutter/example/runtime_check.py --platform android
python3 sdk/flutter/example/runtime_check.py --platform ios --ios-device <udid>
python3 sdk/flutter/example/collector_check.py --platform android
python3 sdk/flutter/example/collector_check.py --platform ios --ios-device <udid>
```

Evidence is in `sdk/flutter/artifacts`: per-platform collector/offline JSON
reports and app runtime logs, analyzer output, Dart/Swift test logs and native
build logs. The pinned toolchain archive SHA-256 is
`872883d49965e0cc1d8e477d2d87f2f45930d13f94b34889e53783586f04c715`.
The Android fixture uses JDK 21, AGP 9.2.1, Gradle 9.4.1 and NDK 27.1.12297006;
Flutter warns those Gradle/AGP versions will need updating in a future release.
iOS builds use the existing local Ruby 3.3.12/CocoaPods 1.15.2 bundle without
changing global settings. These are internal validation results.

Open release gates: iOS collector validation of Dart HTTP/Dio trace propagation, build-matched
Dart/native symbolication, Swift Package Manager integration, minimum-OS and
physical-device coverage, performance budgets, expanded navigation/library
matrices and complete Flutter renderer replay upload/playback. No full replay release or pilot is claimed.
