# Artemis React Native RUM

Internal SDK foundation for React Native 0.88.1 / React 19.3.0, Hermes and the
New Architecture. JavaScript and native instrumentation share one host-owned
Kotlin/Swift RUM client, session, queue and uploader. No project credentials,
session capabilities or offline upload queue are exposed to JavaScript.
This is not yet a complete phase 16 release; see the open gates below.

## Host setup

Android installs `ArtemisReactNative.install(client, policy)` before React Native
starts. The `client` is the existing `ArtemisRum` configured for platform
`react_native`. iOS installs `ReactNativeHost(client:labels:metricKeys:...).install()`
with a `RUMClient` whose `RUMOptions.platform` is `.reactNative`. The checked-in
fixture shows both host installations. Autolinking registers the Codegen
TurboModule. iOS also needs the local `ArtemisRUMCore` pod from `sdk/ios`; the
bridge pod depends on that same module rather than compiling another SDK copy.

Hosts set bounded static label, numeric metric-key and trace-host allowlists.
The default is consent off. Native instrumentation and bridge calls both pass
the core's consent/account lease checks. Runtime reload creates another bridge
connection to the same native client; it does not create another session.

```ts
import {connect} from '@artemis/rum-react-native';

const rum = await connect();
await rum.setConsent(true); // After the application receives the user's choice.
await rum.screen('Home');
await rum.action('tap');
await rum.resetAccount();   // Rotate before another account uses the application.
await rum.setConsent(false);
```

Labels must already be in the host policy. Error APIs accept static codes, and
metrics accept only allowed finite numbers. Raw messages, stacks, route params,
network URLs/bodies/headers and arbitrary objects are not retained by this
bridge. JS has at most 64 pending sanitized producer calls by default (maximum
256). The Swift bridge admits 128 queued operations plus one reserved denial or
reset; saturation returns a rejected completion and leaves capture fenced.

Consent/reset synchronously fence JS callbacks. Swift holds native capture and
delivery across its ordered async transitions; stale grants cannot reopen the
latest fence. Accepted denials/resets always execute, even if their replies have
been superseded. Callback leases and invalidated runtime connections cannot
cross an account boundary. Android applies memory consent synchronously and
returns the core's asynchronous persistence-purge barrier.

## Optional adapters

`navigation` reads a static React Navigation route name, never route params.
`errors` installs explicit runtime hooks while retaining the application's
existing handler and uses static error codes unless a host-approved mapper is
provided. `hermesRejections` installs the Hermes Promise rejection tracker in
release builds, where React Native's development tracker is absent. The host
must supply its existing tracker options, including React Native's options in
development, and give this adapter ownership until it stops. Hermes has no
tracker getter; the adapter chains supplied callbacks and restores those exact
options on reset/revoke. Its optional final `approvedMapper` classifies rejection
values into static host-allowlisted codes; mapper failures retain the generic
code and unapproved outputs are dropped before the bridge. No raw value or stack
is sent. `fetchMetadata` wraps an explicitly supplied fetch, uses an approved
route template and records only duration/status. It preserves the request body,
response and error, and suppresses JS network events when the host owns native
network instrumentation. `jsStalls` measures JS timer delay; `animationFrames`
automatically samples JS animation callback intervals and records their maximum
per bounded sample window. `uiTiming` accepts an explicit frame measurement.
Adapters detach when consent/account state is
fenced. They must be explicitly reattached after a new grant.

For native fetch tracing, Android installs `ReactNativeNetworkInterceptor` with
`addNetworkInterceptor` on the host-owned React Native OkHttp client before RN
starts, then sets bridge policy `nativeNetwork: true`. iOS supplies a host-owned
`URLSession` as `ReactNativeHost(..., nativeNetwork: true, networkSession: ...)`.
Codegen registers the explicit HTTP request handler. The host configures the
native client's HTTPS trace-host allowlist; bridge `traceHosts` alone does not
enable propagation. `fetchMetadata` routes approved static labels through these
native adapters. Both internal route and opaque runtime-lease headers are
removed before the wire. Native code creates trace context, fences requests
started in an old account, preserves an existing application `traceparent`, and
strips SDK-generated context on redirects. JS never receives trace IDs or
native session capabilities. Transport selection remains consistent during
consent denial; native lease validation gates capture.

Without an installed native transport (`nativeNetwork: false`), the same wrapper
records JS duration/status metadata and injects no headers. iOS native fetch
currently uses the core's generic `http_request` event name. The iOS handler is
for ordinary buffered RN fetch: incremental XHR progress and streaming response
coverage remain open. Automatic native UI-frame collection is also open work;
JS callback intervals do not diagnose a native hang or measure GPU rendering.

Hosts can explicitly sample native display callbacks without using the JS
thread. Android calls `ArtemisReactNative.sampleNativeFrames(view, "timing", 120)`
on the UI thread; iOS calls `host.sampleNativeFrames(view: view, label: "timing",
samples: 120)` on the main actor. Both require a visible host view, granted
consent, an allowlisted label and `ui.frame_interval_max_ms` in both native core
and bridge metric allowlists. They emit one maximum interval after 2–600 samples
and stop. The returned handle's `stop()` cancels early. Native account/consent
leases reject old samples; window focus loss, detach, or app/scene deactivation
ends sampling so a background pause is not reported as a foreground stall.
Android uses Choreographer and iOS uses CADisplayLink. These measure native
display callback intervals, independently of JS callbacks; GPU frame duration
and OS-confirmed ANR detection remain open.

## Verified internal fixtures

On 24 November 2026:

- Eleven TypeScript privacy/order/navigation/error/fetch/timing tests pass.
- Six Swift bridge/network tests pass with complete concurrency checking: superseded
  denial, reset followed by grant, reserved denial under queue saturation,
  direct native consent superseding queued JS controls, request marker removal,
  denied capture and old-account fetch fencing.
- Three Android native network tests verify route/lease marker removal,
  redirect host checks, revocation and old-account request fencing.
- Android native ownership instrumentation passes on API 36; native and bridge
  events use one queue, account rotation rejects old leases, and bridge reload
  keeps native ownership.
- A second Android instrumentation test and an iOS release fixture exercise real
  native display callbacks, denial, label rejection, bounded capture and account
  fencing. Their standalone fixture avoids concurrent JS event producers.
- Release Android APK and iOS simulator app build and run. Actual JS execution
  reports Hermes/Fabric enabled, real React Navigation 7.5.2 / StackRouter 7.6.6
  state transitions, an actual unhandled Promise rejection through the Hermes
  release tracker, and measured JS animation callbacks. Eight events are in the native queue before reset,
  and an empty queue after revocation. Android uses API 36; iOS uses iOS 26.1 /
  Xcode 26.1.1. The runtime audit uses an offline native transport.

```sh
npm --prefix sdk/react-native ci
npm --prefix sdk/react-native test
swift test --package-path sdk/react-native -Xswiftc -strict-concurrency=complete
# From sdk/react-native/fixture/android, with JDK 17 and Android SDK configured:
./gradlew --no-daemon :app:assembleRelease :app:connectedDebugAndroidTest
# From sdk/react-native/fixture/ios, after local bundle/pod install:
xcodebuild -workspace ArtemisRumRNFixture.xcworkspace -scheme ArtemisRumRNFixture \
  -configuration Release -sdk iphonesimulator \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath DerivedData \
  CODE_SIGNING_ALLOWED=NO build
```

Runtime checks are in `fixture/App.tsx`; each asserts default denial, permitted
capture, rejection of an unapproved private label, account fencing and purge.
Successful runs print `ARTEMIS_RN_FIXTURE` plus structured results. The iOS
fixture forwards only that result prefix to stdout; it does not change production
SDK logging. Local evidence lives in `artifacts/rum-native/react-native-*`.
After building, run the same automatic runtime check on both apps:

```sh
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
python3 sdk/react-native/fixture/runtime_check.py --ios-device <simulator-udid>
```

It installs only the fixture apps, preserves an already-running iOS simulator,
and shuts down a simulator it booted itself. Use `--platform android` or `ios`
for one platform. The report explicitly records the offline transport.

The Android release fixture uses the template development signing key and is
not a publishable application.

The collector integration driver uses fixture-only native configuration and
per-transport test CA trust with normal hostname verification. It checks actual
JS events uploaded by the host-owned native client, an actual JS HTTPS fetch
through that client's native networking adapter, and durable backend trace
correlation. A committed collector response is deliberately lost; the native
retry must use identical bytes and store exactly nine events. Android stores
configuration in the fixture's external-files directory, uses temporary `adb
reverse` mappings and removes both afterward. iOS uses a simulator process
environment variable pointing to a temporary configuration. Neither fixture
changes OS trust or exposes project keys to JS.
The driver updates the platform's `react-native-*-collector.json` artifact with
running, failure, or passing status; `--report` selects another output file.

```sh
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
python3 tests/integration/rum_react_native.py --platform android
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
python3 tests/integration/rum_react_native.py --platform ios --ios-device <simulator-udid> --redirect-probe
# Bounded CADisplayLink sampler in the same iOS release app:
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
python3 sdk/react-native/fixture/native_frames_check.py --ios-device <simulator-udid>
```

Remaining: Hermes release source maps and semantic errors, automatic native performance
coverage, navigation/library compatibility matrices, custom native components,
minimum-OS/physical-device measurements and replay's Fabric adapter. No pilot
has run.
