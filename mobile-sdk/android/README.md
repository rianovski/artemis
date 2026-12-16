# Artemis Mobile (Android)

RUM, crashes, ANRs, network calls (GraphQL and REST) and a wireframe session replay for
Artemis Insight › Digital Experience › Mobile. It sends OpenTelemetry (OTLP)
to the Artemis mobile intake; there is no Datadog or other vendor SDK inside.

The full developer guide (what it collects, every call, privacy settings, R8 mappings)
is `docs/mobile-monitoring.md` in the console repository.

## Use it in an app

1. Ask Lab for an **app key** (one per app) and give them the app name.
2. Add the SDK's repository in `settings.gradle.kts`, in both blocks. No account or token:
   Artemis Insight serves the SDK read-only.

   ```kotlin
   pluginManagement { repositories { maven("https://sdk.example.com/maven"); google(); mavenCentral(); gradlePluginPortal() } }
   dependencyResolutionManagement { repositories { maven("https://sdk.example.com/maven"); google(); mavenCentral() } }
   ```

3. Apply the plugin and set the key in the app module's `build.gradle.kts`. **No code**:
   the SDK starts itself before `Application.onCreate`, and every OkHttp client (the
   app's, Retrofit's, Apollo's) reports its requests (as Sentry and Datadog do):

   ```kotlin
   plugins {
       id("com.android.application")
       id("com.example.artemis") version "0.6.0"
   }

   artemis {
       appKey = "<the app key>"   // only allows sending; debug builds never get it
       environment = "prod"
       firstPartyHosts = listOf("api.orders.example.com")             // optional: requests that join backend traces
   }

   dependencies {
       implementation("com.example.artemis:artemis-mobile:0.6.0")
   }
   ```

   The intake address defaults to `https://intake.example.com/artemis/mobile`
   (`endpoint = …` to change it). Since 0.5.0 a minified build uploads its R8 mapping
   right after R8 (task `artemisUpload<Variant>Mapping`, with the app key), so crash stacks
   read with class, method and line and no pipeline step publishes it; a failed upload is
   a warning, never a failed build. The build id that ties a crash to its mapping is Azure
   DevOps' `BUILD_BUILDID`, else one the plugin makes. `uploadMapping = false` turns the
   upload off (then publish `mapping.txt` as pipeline artifact `artemis-r8-mapping`).
   Optional: `textPrivacy` (`mask_all` default,
   `mask_all_inputs`, `mask_sensitive_inputs`), `trackingConsent = false` for apps that
   ask first, `service`, `okhttp = false` to leave OkHttp clients alone, and `debug = true`
   to send from debug builds too. Only non-debug builds get the key and without it the SDK
   does nothing, so a developer's runs send nothing. The key is not a secret: it only
   allows sending for this app, and any APK can be unpacked.

   Without the plugin: put the same values in `res/values/artemis.xml`
   (`<string name="artemis_app_key">…</string>`, `artemis_endpoint`, `artemis_environment`,
   `artemis_build`, …) and add `ArtemisMobile.interceptor()` to each OkHttp client by hand.
   `ArtemisMobile.init(...)` in code still works when no `artemis_app_key` is set
   (or with `artemis_auto_start` = `false`).

## Remove it

Delete the plugin line, the `artemis { }` block and the dependency. An app that uses only
the automatic start has no line of code naming the SDK, so nothing else changes. Calls the
app added itself (`setUser`, `event`, …) go with it. To stop data without a new build, use
the kill switch in Manage Observability › Workspaces › Keys & settings.

## Publishing (Lab)

Releases still go to the Lab feed (`./gradlew :artemis-mobile:publish
:artemis-gradle-plugin:publish`, below); Artemis Insight reads them from there, so a
published version is served at once. The feed itself (with a PAT) still works for anyone
who prefers it.

## Starting without code (0.4.0)

`ArtemisInitProvider` (declared in the library's manifest) starts the SDK from the string
resources `artemis_*`, else `<meta-data android:name="com.example.artemis.*">`. The plugin
writes those resources from `artemis { }` and rewrites `okhttp3.OkHttpClient(Builder)`
(AGP class instrumentation) to call `ArtemisOkHttp.instrument`, which adds the interceptor
once; a client that already has it keeps one.

## Calls

| Call | Use |
|---|---|
| `ArtemisMobile.setUser(id, name, email)` | after login: who the session belongs to, shown and filterable on the Mobile page (an administrator can have the hub keep only a hash) |
| `ArtemisMobile.clearUser()` | on logout |
| `ArtemisMobile.setAttribute("region", value)` | a value of the app's own on every later event: a breakdown and filter on the page (up to 20 keys; codes, not personal data) |
| `ArtemisMobile.setFeatureFlag("new_checkout", "on")` / `clearFeatureFlags()` | a feature flag or experiment the run is under, on every later event (sent as `flag.new_checkout`; up to 20, value up to 64 characters; `nil`/`null` removes one): a breakdown and filter on the page |
| `ArtemisMobile.event("checkout.submit", mapOf("outcome" to "failure", "error.type" to "Timeout", "duration_ms" to 1200))` | an event of the app's own (sent as `custom.checkout.submit`); other keys become its attributes |

## React Native (0.6.0)

- React Native screens are in the replay: `CompositeBackgroundDrawable`/`CSSBackgroundDrawable`
  fills, borders and corner radii (read by class name, no React Native dependency), text
  colour and size from spans, and a view's `testID` as the tap target name. A `testID`
  starting with `artemis-hidden` keeps the view out of the replay.
- Built with Kotlin 2.1 language/API and kotlin-stdlib 2.1.20, so apps on Kotlin 2.1
  (React Native 0.81) can compile against it. 0.5.0 required Kotlin 2.3.
- `addError(type, message, stack)` takes another runtime's error with its own stack;
  `flush()` sends what is waiting before an exit the SDK cannot see.
- React Native apps use the `artemis-mobile-react-native` package (screen names from JavaScript,
  JavaScript errors).

## Crash context (0.3.0)

A crash, ANR or native crash carries the run's user, attributes and feature flags as they
were when it happened, so a crash read on the page names who and under which flags even
when it is sent on the next launch.

## Remote config (0.2.0)

Every 15 minutes the SDK reads `<endpoint>/v1/config` with its key and keeps the answer
on the device, so it holds even before the network is up. Set in Artemis Insight
(Manage Observability › Workspaces › Keys & settings), with no new build:
stop sending (kill switch), session and replay sample rates, masking all replay text
(only ever stricter), a send interval, the hosts that get `traceparent`, and intake
addresses to try before the built-in one.

## From 0.1.0

- `setUser(id, attributes)` still works; the id is no longer hashed on the device
  (the project setting does that in the hub).
- `setAttribute` and `event` names are sent under `custom.` (`team.code` becomes
  `custom.team_code`).

The app brings OkHttp 4 (and Compose or Fragments if it uses them); the SDK never forces
them on an app.

## Release

```bash
./gradlew :artemis-mobile:testReleaseUnitTest
# raise artemisVersion in gradle.properties: the feed refuses a version twice
ARTEMIS_FEED_TOKEN=<PAT with Packaging read & write> ./gradlew :artemis-mobile:publish :artemis-gradle-plugin:publish
```

Group `com.example.artemis`, artifact `artemis-mobile`. JDK 21 and an Android SDK with
platform 36 are needed to build.
