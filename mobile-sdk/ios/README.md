# Artemis Mobile (iOS)

RUM, crashes, hangs, network calls (REST and GraphQL) and a wireframe session replay for
Artemis Insight › Digital Experience › Mobile. Pure Swift, no dependencies,
iOS 13+. It sends OpenTelemetry logs (OTLP/JSON, gzip) to the Artemis mobile intake, the
same intake and the same page as the Android SDK. There is no Datadog or other vendor
SDK inside.

The full developer guide is `docs/mobile-monitoring.md` in the console repository.

## Use it in an app

1. Ask Lab for an **app key**. They add a *Mobile* project in Manage Observability ›
   Workspaces and copy the key, which is shown to them once. The key only allows sending
   data for that app.
2. Add the package (Xcode › File › Add Package Dependencies, or `Package.swift`). No
   account or token: Artemis Insight serves it read-only.

   ```swift
   .package(url: "https://sdk.example.com/ios/artemis-mobile-ios.git", from: "0.6.0")
   ```

   With CocoaPods (since 0.6.0; React Native apps use the `artemis-mobile-react-native` package,
   which depends on these pods). The pods are not on trunk, so name the git source:

   ```ruby
   pod 'ArtemisAutoStart', :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => '0.6.0'
   pod 'ArtemisMobile',    :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => '0.6.0'
   ```

3. Set the keys in Info.plist. **No code**: the SDK starts itself when the app launches
   (as Sentry and Datadog do).

   ```xml
   <key>ArtemisAppKey</key>      <string>the app key</string>
   <key>ArtemisEnvironment</key> <string>prod</string>
   ```

   The key is not a secret: it only allows sending for this app, and any IPA can be
   unpacked. Only Release builds send (`ArtemisDebug` = `YES` for Debug too), so a
   developer's runs send nothing. Optional keys:
   `ArtemisEndpoint` (the public intake by default), `ArtemisFirstPartyHosts` (array: hosts
   whose requests carry `traceparent`), `ArtemisTextPrivacy` (`mask_all` default,
   `mask_all_inputs`, `mask_sensitive_inputs`), `ArtemisTrackingConsent` (`NO` for apps that
   ask first, then `ArtemisMobile.setTrackingConsent(true)`), `ArtemisService`.

   Calling `ArtemisMobile.start(ArtemisConfig(...))` in `didFinishLaunching` still works and
   wins over Info.plist; `ArtemisAutoStart = NO` turns the automatic start off.

4. Upload the dSYMs, so crash stacks read with function, file and line: Target › Build
   Phases › + › New Run Script Phase, last in the list:

   ```sh
   "${BUILD_DIR%/Build/*}/SourcePackages/checkouts/artemis-mobile-ios/Scripts/artemis-upload-dsyms.sh"
   ```

   with these Input Files, so Xcode runs it once the dSYM is written and lets it read
   Info.plist under User Script Sandboxing:

   ```
   $(DWARF_DSYM_FOLDER_PATH)/$(DWARF_DSYM_FILE_NAME)/Contents/Resources/DWARF/$(EXECUTABLE_NAME)
   $(TARGET_BUILD_DIR)/$(INFOPLIST_PATH)
   ```

   Release builds upload with the app key; Debug builds skip it (`ARTEMIS_UPLOAD_DEBUG = YES`
   to upload them too). A failed upload is a build warning, never a failed build. The
   dSYMs are matched to crashes by the binary's UUID, so no build id is needed.

Nothing else is needed for screens, taps, requests through `URLSession` (Alamofire and
Apollo included), crashes and hangs.

## What it collects

| Event | How |
|---|---|
| Sessions | 15 minutes idle or 4 hours ends one; sampled with `sessionSampleRate` |
| App start | cold/warm, from process start to the first screen |
| Screens | every `UIViewController` shown; SwiftUI screens with `.artemisView("Name")` |
| Slow and frozen frames | per screen, from `CADisplayLink` |
| Taps | the tapped control's accessibility identifier or label; rage taps and taps followed by an error |
| Requests | every `URLSession` task: method, route (ids replaced), status, duration, GraphQL operation and errors; `traceparent` only to `firstPartyHosts` |
| Crashes | Objective-C exceptions and signals, sent on the next start |
| Hangs | main thread blocked 5 s (`app.anr`), then how long it stayed blocked (`app.freeze`) |
| Device | model, OS, resolution, locale, time zone, network type, country; city only if the app already has location permission |
| Vitals | memory, battery, thermal state every 5 minutes, memory warnings |
| Replay | the view tree as wireframes (never screenshots), masked as configured |

The SDK never uses `URLProtocol`, so an app's certificate pinning and session delegates
are untouched.

## Calls

| Call | Use |
|---|---|
| `ArtemisMobile.setUser(id:name:email:)` | after login: who the session belongs to, shown and filterable on the Mobile page (an administrator can have the hub keep only a hash) |
| `ArtemisMobile.clearUser()` | on logout |
| `ArtemisMobile.setAttribute("region", value)` | a value of the app's own on every later event: a breakdown and filter on the page (up to 20 keys; codes, not personal data) |
| `ArtemisMobile.setFeatureFlag("new_checkout", "on")` / `clearFeatureFlags()` | a feature flag or experiment the run is under, on every later event (sent as `flag.new_checkout`; up to 20, value up to 64 characters; `nil`/`null` removes one): a breakdown and filter on the page |
| `ArtemisMobile.addError(_:attributes:)` | a handled error worth seeing |
| `ArtemisMobile.event("checkout.submit", attributes: ["outcome": "failure", "error.type": "Timeout", "duration_ms": 1200])` | an event of the app's own (sent as `custom.checkout.submit`); other keys become its attributes |
| `ArtemisMobile.startView(_:)` / `stopView()` | screens that are not view controllers |
| `ArtemisMobile.reportFullyDrawn()` | the screen's content has loaded (time to full display) |
| `ArtemisMobile.hide(_:)` | a view never shown in the replay |
| `ArtemisMobile.setTrackingConsent(_:)` | apps that ask people first (start with `trackingConsent: false`) |
| `.artemisView("Name")` | name a SwiftUI screen |

## Limits

- SwiftUI text is drawn without `UILabel`, so the replay shows SwiftUI screens as boxes.
- No client spans: a request's `trace_id` links it to its backend trace.

## Develop

```bash
swift build
xcodebuild test -scheme ArtemisMobile -destination "platform=iOS Simulator,name=iPhone 17 Pro"
cd Example && xcodegen && open ArtemisDemo.xcodeproj   # demo app: ARTEMIS_APP_KEY=… ARTEMIS_ENDPOINT=… as build settings
```

The repository itself (`https://git.example.com/observability/artemis-mobile-ios`, with
a PAT) still works; Artemis Insight reads from it, so a new tag is served at once.

## Remove it

Delete the package, the `Artemis*` Info.plist keys and the upload build phase. An app that uses only the
automatic start has no line of code naming the SDK, so nothing else changes. Calls the
app added itself (`setUser`, `event`, …) go with it. To stop data without a new build,
use the kill switch in Manage Observability › Workspaces › Keys & settings.

## React Native and CocoaPods (0.6.0)

- **CocoaPods**: `ArtemisMobile.podspec` and `ArtemisAutoStart.podspec`. A static pod link
  drops the C constructor, so the pod also has an Objective-C `+load` that starts the SDK;
  starting twice does nothing.
- **React Native screens**: text (`RCTParagraphComponentView`, old `RCTTextView`), Fabric's
  image-drawn borders and corner radii are now in the replay. React Native has one view
  controller, so screens come from JavaScript (`startView`, done by `artemis-mobile-react-native`).
- `addError(type:message:stack:attributes:)` takes another runtime's error with its own
  stack (JavaScript, Dart). `flush()` now writes to disk before it returns.

## Starting without code (0.4.0)

A C constructor in the package (target `ArtemisAutoStart`) runs when the app loads it
and arms the start from Info.plist; the SDK starts when launching finishes, or at the
app's first call (`setUser` in `didFinishLaunching`), whichever comes first.

## dSYMs (0.3.1, uploaded since 0.5.0)

A crash stack ends with the app's binary images (load address, name, UUID). Since 0.5.0
the build phase above uploads the build's dSYMs (`Scripts/artemis-upload-dsyms.sh`, under
`ArtemisBuild` when set, else the binary's UUID), and Artemis Insight finds them by the
UUIDs a crash names; the Mobile page then shows function, file and line for every frame,
inlined functions included. Publishing the archive's `dSYMs` folder as pipeline artifact
`artemis-dsym` with a CI build id (`ArtemisBuild` = `$(BUILD_BUILDID)`) still works.

## Crash context (0.3.0)

A crash, ANR or native crash carries the run's user, attributes and feature flags as they
were when it happened, so a crash read on the page names who and under which flags even
when it is sent on the next launch.

## Remote config (0.2.0)

Every 15 minutes the SDK reads `<endpoint>/v1/config` with its key and keeps the answer
on the device, so it holds before the network is up. Set in Artemis Insight (Manage
Observability › Workspaces › Keys & settings), with no new build: stop sending (kill
switch), session and replay sample rates, masking all replay text (only ever stricter),
a send interval, the hosts that get `traceparent`, and intake addresses to try first.

## From 0.1.0

- `setUser(id:attributes:)` still works; the id is no longer hashed on the device (the
  project setting does that in the hub).
- `setAttribute` and `event` names are sent under `custom.` (`team.code` becomes
  `custom.team_code`).
