# Artemis Mobile for React Native

Sessions, screens, taps, network calls, crashes, JavaScript errors and the wireframe
session replay of a React Native app, on Artemis Insight › Digital Experience ›
Mobile. It wraps the native SDKs (`artemis-mobile-ios`, `artemis-mobile-android`, 0.6.0+),
which record everything native; this package adds what only JavaScript knows: which screen
is showing, and JavaScript errors with their JavaScript stack.

React Native 0.73+, New Architecture or old, iOS 13.4+, Android minSdk 24.

## Install

1. Get an **app key**: an administrator adds a *Mobile app* to a workspace in Manage
   Observability › Workspaces and copies the key, which is shown once.

2. Add the package. Artemis Insight serves it read-only, with no account or token:

   ```sh
   npm install git+https://sdk.example.com/react-native/artemis-mobile-react-native.git#0.6.0
   ```

3. **iOS.** The SDK pods are not on CocoaPods trunk, so name their source in
   `ios/Podfile`, inside the app target, then `pod install`:

   ```ruby
   pod 'ArtemisAutoStart', :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => '0.6.0'
   pod 'ArtemisMobile',    :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => '0.6.0'
   ```

   Then the keys in `Info.plist` (all keys: the iOS SDK's README):

   ```xml
   <key>ArtemisAppKey</key>      <string>the app key</string>
   <key>ArtemisEnvironment</key> <string>prod</string>
   ```

4. **Android.** In `android/build.gradle`, the Artemis feed and the Gradle plugin:

   ```groovy
   buildscript {
       repositories { maven { url "https://maven.example.com/releases" } }
       dependencies { classpath("com.example.artemis:artemis-gradle-plugin:0.6.0") }
   }
   allprojects {
       repositories { maven { url "https://maven.example.com/releases" } }
   }
   ```

   In `android/app/build.gradle`:

   ```groovy
   apply plugin: "com.example.artemis"

   artemis {
       appKey = "the app key"
       environment = "prod"
   }

   android {
       compileOptions { coreLibraryDesugaringEnabled true } // the SDK needs it
   }

   dependencies {
       coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.0.4")
   }
   ```

5. **Screens.** React Native has one view controller / Activity, so the SDK cannot tell
   screens apart on its own. With React Navigation:

   ```tsx
   import { createNavigationContainerRef, NavigationContainer } from '@react-navigation/native';
   import { trackNavigation } from 'artemis-mobile-react-native';

   const navigationRef = createNavigationContainerRef();

   <NavigationContainer ref={navigationRef} onReady={() => trackNavigation(navigationRef)}>
   ```

   Without it, name the screen in the screen component: `useArtemisScreen('OrderDetail')`.

The SDK starts itself when the app launches, as a native app's does: there is no `init` call.
Only release builds send (`ArtemisDebug` = `YES` in Info.plist / `debug = true` in the
plugin for debug builds too).

## What is recorded

| | |
|---|---|
| Sessions, app start, taps (named by `testID`), network calls, crashes, ANRs/hangs | native SDK |
| Replay: text, colours, borders, corner radii, images (as boxes), inputs (masked) | native SDK, with React Native's views read since 0.6.0 |
| Screen names | `trackNavigation` / `useArtemisScreen` |
| Uncaught JavaScript errors, with the JavaScript stack | this package, from the moment it is imported |

A fatal JavaScript error is written to disk before React Native's own handler ends the
app, and sent on the next launch together with the native crash that follows.

## Calls

```ts
import { Artemis } from 'artemis-mobile-react-native';

Artemis.setUser({ id: '12345', name: 'Budi', email: 'budi@example.com' }); // after login
Artemis.clearUser();                                                      // on logout
Artemis.setAttribute('region', 'JKT');           // on every later event; codes, not personal data
Artemis.setFeatureFlag('new_checkout', 'on');
Artemis.addError(error, { 'order.id': id });     // a handled error worth seeing
Artemis.event('checkout.submit', { outcome: 'failure', 'error.type': 'Timeout', duration_ms: 1200 });
Artemis.reportFullyDrawn();                      // the screen has its content, not just a skeleton
Artemis.setTrackingConsent(true);                // apps that ask first (ArtemisTrackingConsent = NO)
const id = await Artemis.sessionId();            // link a support ticket to its replay
```

## Privacy

- Text is masked by the native setting (`ArtemisTextPrivacy` / `textPrivacy`; all text by
  default). Password fields are always masked.
- A view whose `testID` starts with `artemis-hidden` is recorded as a grey box:
  `<View testID="artemis-hidden-card">`.

## Limits

- JavaScript stacks are sent as Hermes prints them (bundle offsets in release builds);
  source maps are not uploaded or applied yet.
- Unhandled promise rejections are not reported.
- Per-side border colours and widths: the top edge is used. Text with several colours: the
  first character's colour.
- The native module is a legacy module, run through React Native's interop layer on the
  New Architecture (tested on 0.81, Fabric + bridgeless).
