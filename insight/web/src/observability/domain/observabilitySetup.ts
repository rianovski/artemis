// The copy-paste install steps on the Mobile and RUM pages' empty states.
// Everything an app team pastes is generated here from the app name (and, for
// a web app, its address), so the page and its tests read the same text.
// docs/mobile-monitoring.md and docs/web-rum.md are the long versions.

export type SetupPlatform = "android" | "ios" | "react-native" | "web";
export type WebInstall = "npm" | "script" | "helm";

export interface SetupStep {
  title: string;
  text: string;
  code?: string;
  label?: string;
}

/** The public address mobile apps send to when the server names none
 * (core-api's ARTEMIS_MOBILE_PUBLIC_URL sets it; see mobileIntakeOf). It is
 * for mobile apps only: web RUM keeps its own address below. */
export const MOBILE_PUBLIC_INTAKE = "https://intake.example.com/artemis";
export const MOBILE_INTAKE = `${MOBILE_PUBLIC_INTAKE}/mobile`;
/** Browser RUM goes to the same public edge as mobile: browsers on the internet
 * send it, so an address that resolves only inside the network (platform)
 * is refused by them. A fixed address: a workspace's mobile_intake never moves it. */
export const RUM_INTAKE = `${MOBILE_PUBLIC_INTAKE}/rum/v1/collect`;
/** The generic-service Helm chart that puts Faro into Node frontends' pages. */
export const RUM_CHART = "generic-service";

/** The mobile intake address for a workspace's guide. */
export function mobileIntakeOf(workspace: SetupWorkspace): string {
  const base = workspace.mobile_intake?.replace(/\/+$/, "");
  return base ? `${base}/mobile` : MOBILE_INTAKE;
}
/** Artemis Insight serves the SDKs read-only with no login (/api/public/sdk/,
 * the SDK mirror), so app teams need no git account: the address is this app's own. */
export const SDK_HOST = typeof window !== "undefined" && window.location?.origin ? window.location.origin : "https://insight.example.com";
export const SDK_REPO = `${SDK_HOST}/api/public/sdk/maven`;
export const SDK_VERSION = "0.6.0";
export const SDK_COORDINATE = `com.example.artemis:artemis-mobile:${SDK_VERSION}`;
export const SDK_PLUGIN = "com.example.artemis";
export const IOS_PACKAGE = `${SDK_HOST}/api/public/sdk/ios/artemis-mobile-ios.git`;
export const IOS_VERSION = "0.6.0";
/** React Native: a package wrapping both SDKs, installed from git through the same mirror. */
export const RN_PACKAGE = `${SDK_HOST}/api/public/sdk/react-native/artemis-mobile-react-native.git`;
export const RN_VERSION = "0.6.0";
export const FARO_VERSION = "2.12.1";

/** A service name the intake and the page accept: lower case, digits and dashes. */
export function appSlug(name: string, platform: SetupPlatform): string {
  const slug = name.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 48);
  return slug || `my-app-${platform}`;
}

/** Scheme and host of each address typed, one per line or comma; anything else is dropped. */
export function originsOf(text: string): string[] {
  const out: string[] = [];
  for (const part of text.split(/[\s,]+/)) {
    if (!part) continue;
    try {
      const url = new URL(/^https?:\/\//i.test(part) ? part : `https://${part}`);
      if ((url.protocol === "https:" || url.protocol === "http:") && url.hostname.includes(".") && !out.includes(url.origin)) out.push(url.origin);
    } catch {
      // not an address
    }
  }
  return out;
}

/** Where a guide is opened: a mobile or web project registered in a workspace
 * already has its name (its slug), so the guide asks for nothing. */
export interface SetupWorkspace {
  cluster: string;
  project: string;
  registered?: boolean;
  kind?: string;
  project_name?: string;
  /** The mobile apps' public intake base the server names (ARTEMIS_MOBILE_PUBLIC_URL). */
  mobile_intake?: string;
}

/** Words in a workspace's project or cluster name that say which environment it is, and the name an SDK reports for it. */
const ENV_WORDS: Array<[RegExp, string]> = [
  [/^(prod|prd|production|live)$/, "prod"], [/^(uat)$/, "uat"], [/^(sit)$/, "sit"], [/^(stg|stag|staging|preprod)$/, "staging"],
  [/^(qa|test|testing)$/, "test"], [/^(dev|develop|development)$/, "dev"],
];

/** The environment a guide fills in: read from the project's name, then the cluster's ("demo-shop-dev" → dev); "prod" when neither says. */
export function environmentOf(workspace: Pick<SetupWorkspace, "cluster" | "project">): string {
  for (const name of [workspace.project, workspace.cluster]) {
    const words = (name ?? "").toLowerCase().split(/[^a-z0-9]+/).filter(Boolean);
    for (const word of words.reverse()) {
      const hit = ENV_WORDS.find(([pattern]) => pattern.test(word));
      if (hit) return hit[1];
    }
  }
  return "prod";
}

/** The app name a registered project of this platform already has, else null. */
export function registeredApp(platform: SetupPlatform, workspace: SetupWorkspace): string | null {
  return workspace.registered && workspace.kind === (platform === "web" ? "web" : "mobile") ? workspace.project : null;
}

export function keyRequest(platform: SetupPlatform, app: string, workspace: SetupWorkspace, origins: string[] = []): string {
  if (registeredApp(platform, workspace)) {
    const lines = [
      `Hi, please send me the Artemis app key for ${workspace.project_name || app} (${workspace.cluster}/${workspace.project}).`,
    ];
    if (platform === "web") lines.push("", `Site addresses: ${origins.length ? origins.join(", ") : "<https://your-site.example.com>"}`);
    return lines.join("\n");
  }
  const lines = [
    `Hi, please register ${platform === "android" ? "an Android app" : platform === "ios" ? "an iOS app" : platform === "react-native" ? "a React Native app (Android and iOS)" : "a web app"} for Observability and send me its Artemis app key.`,
    "",
    `App name: ${app}`,
    `Workspace: ${workspace.cluster} / ${workspace.project}`,
  ];
  if (platform === "web") lines.push(`Site addresses: ${origins.length ? origins.join(", ") : "<https://your-site.example.com>"}`);
  return lines.join("\n");
}

/** The SDKs' default intake is the public one: a moved intake is named, else nothing. */
function movedIntake(workspace: SetupWorkspace): string | null {
  const intake = mobileIntakeOf(workspace);
  return intake === MOBILE_INTAKE ? null : intake;
}

const SAY_WHO = "Optional, after login, so sessions can be found and filtered by user. Your own values and business steps go under attributes and events; each shows on this page without any change here. Everything else is collected without code.";

const KEY_BASE = "The key only allows sending data for this app and any app package can be unpacked, so it is not a secret and sits in the build file.";
/** What the key note says about debug builds: a non-production workspace turns them on, since that is where a team tests. */
const keyNote = (workspace: SetupWorkspace) => sendsDebug(workspace)
  ? `${KEY_BASE} This workspace is not production, so debug builds send too (the debug switch below); leave it out of the production app.`
  : `${KEY_BASE} Only release builds get it; a developer's runs send nothing.`;
/** A guide for a non-production workspace sends from debug builds, where its testers run the app. */
export const sendsDebug = (workspace: SetupWorkspace) => environmentOf(workspace) !== "prod";
const debugGradle = (workspace: SetupWorkspace) => (sendsDebug(workspace) ? "\n    debug = true   // not production: debug builds send too" : "");
const debugPlist = (workspace: SetupWorkspace) => (sendsDebug(workspace) ? "\n<key>ArtemisDebug</key>\n<true/>" : "");

export function androidSteps(app: string, workspace: SetupWorkspace): SetupStep[] {
  const moved = movedIntake(workspace);
  return [
    {
      title: "Get an app key",
      text: "Send this to an Artemis Insight administrator. They add the app in Artemis Insight and send its key.",
      code: keyRequest("android", app, workspace),
      label: "Message",
    },
    {
      title: "Add the SDK's repository",
      text: "In settings.gradle.kts. No account or token is needed.",
      code: `pluginManagement { repositories { maven("${SDK_REPO}"); google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { maven("${SDK_REPO}"); google(); mavenCentral() } }`,
      label: "settings.gradle.kts",
    },
    {
      title: "Apply the plugin with the key",
      text: `In the app module. That is the whole install, no code: the SDK starts itself, and every OkHttp client (yours, Retrofit's, Apollo's) reports its calls, GraphQL errors and backend traces, and a minified build uploads its R8 mapping right after R8, so crash stacks read with class, method and line. ${keyNote(workspace)}`,
      code: `plugins {
    id("com.android.application")
    id("${SDK_PLUGIN}") version "${SDK_VERSION}"
}

artemis {
    appKey = "<app key>"
    environment = "${environmentOf(workspace)}"${debugGradle(workspace)}
    firstPartyHosts = listOf("api.example.example.com")   // optional: your APIs join backend traces${moved ? `
    endpoint = "${moved}"` : ""}
}

dependencies {
    implementation("${SDK_COORDINATE}")
}`,
      label: "app/build.gradle.kts",
    },
    {
      title: "Say who is using it",
      text: SAY_WHO,
      code: `ArtemisMobile.setUser(user.id, user.name, user.email)   // clearUser() on logout
ArtemisMobile.setAttribute("region", user.region)
ArtemisMobile.event("checkout.submit", mapOf("outcome" to "success"))`,
      label: "Kotlin",
    },
    {
      title: "Release and check",
      text: "Open a few screens and send the app to the background to flush. Sessions, screens, taps, calls, crashes, ANRs and the replay show on this page within minutes.",
    },
    {
      title: "To remove it",
      text: "Delete the plugin line, the artemis { } block and the dependency (and any optional calls you added). To stop data without a new build, an administrator turns on the app's kill switch.",
    },
  ];
}

export function iosSteps(app: string, workspace: SetupWorkspace): SetupStep[] {
  const moved = movedIntake(workspace);
  return [
    {
      title: "Get an app key",
      text: "Send this to an Artemis Insight administrator. They add the app in Artemis Insight and send its key.",
      code: keyRequest("ios", app, workspace),
      label: "Message",
    },
    {
      title: "Add the package",
      text: "Xcode › File › Add Package Dependencies, or in Package.swift. No account or token is needed.",
      code: `.package(url: "${IOS_PACKAGE}", from: "${IOS_VERSION}")`,
      label: "Package.swift",
    },
    {
      title: "Set the keys in Info.plist",
      text: `That is the whole install, no code: the SDK starts itself when the app launches and collects screens, taps, URLSession calls (Alamofire and Apollo included), crashes, hangs and the replay. ${keyNote(workspace)} Name SwiftUI screens with .artemisView("Checkout").`,
      code: `<key>ArtemisAppKey</key>
<string><app key></string>
<key>ArtemisEnvironment</key>
<string>${environmentOf(workspace)}</string>${debugPlist(workspace)}
<key>ArtemisFirstPartyHosts</key>
<array><string>api.example.example.com</string></array>${moved ? `
<key>ArtemisEndpoint</key>
<string>${moved}</string>` : ""}`,
      label: "Info.plist",
    },
    {
      title: "Say who is using it",
      text: SAY_WHO,
      code: `import ArtemisMobile

ArtemisMobile.setUser(id: user.id, name: user.name, email: user.email)   // clearUser() on logout
ArtemisMobile.setAttribute("region", user.region)
ArtemisMobile.event("checkout.submit", attributes: ["outcome": "success"])`,
      label: "Swift",
    },
    {
      title: "Upload the dSYMs",
      text: "Target › Build Phases › + › New Run Script Phase, last in the list, with the input files below (they let it run under User Script Sandboxing). Release builds then upload their dSYMs, so crash stacks show function, file and line; Debug builds upload nothing. Release builds already make dSYMs (Debug Information Format = DWARF with dSYM File).",
      code: `"\${BUILD_DIR%/Build/*}/SourcePackages/checkouts/artemis-mobile-ios/Scripts/artemis-upload-dsyms.sh"

Input Files:
$(DWARF_DSYM_FOLDER_PATH)/$(DWARF_DSYM_FILE_NAME)/Contents/Resources/DWARF/$(EXECUTABLE_NAME)
$(TARGET_BUILD_DIR)/$(INFOPLIST_PATH)`,
      label: "Run Script",
    },
    {
      title: "Release and check",
      text: "Open a few screens and send the app to the background to flush. Sessions, screens, taps, requests, crashes, hangs and the replay show on this page within minutes.",
    },
    {
      title: "To remove it",
      text: "Delete the package, the Artemis keys in Info.plist and the upload build phase (and any optional calls you added). To stop data without a new build, an administrator turns on the app's kill switch.",
    },
  ];
}

export function reactNativeSteps(app: string, workspace: SetupWorkspace): SetupStep[] {
  const moved = movedIntake(workspace);
  return [
    {
      title: "Get an app key",
      text: "Send this to an Artemis Insight administrator. They add the app in Artemis Insight and send its key; Android and iOS use the same key.",
      code: keyRequest("react-native", app, workspace),
      label: "Message",
    },
    {
      title: "Add the package",
      text: "It wraps the Android and iOS SDKs and adds what only JavaScript knows: screen names and JavaScript errors with their stack. No account or token is needed.",
      code: `npm install git+${RN_PACKAGE}#${RN_VERSION}`,
      label: "Terminal",
    },
    {
      title: "iOS: the SDK pods and the key",
      text: `The pods are not on CocoaPods trunk, so the Podfile names their source; then pod install. The SDK starts itself from Info.plist, no code. ${keyNote(workspace)}`,
      code: `# ios/Podfile, inside the app target
pod 'ArtemisAutoStart', :git => '${IOS_PACKAGE}', :tag => '${IOS_VERSION}'
pod 'ArtemisMobile',    :git => '${IOS_PACKAGE}', :tag => '${IOS_VERSION}'

<!-- ios/<App>/Info.plist -->
<key>ArtemisAppKey</key>
<string><app key></string>
<key>ArtemisEnvironment</key>
<string>${environmentOf(workspace)}</string>${debugPlist(workspace)}${moved ? `
<key>ArtemisEndpoint</key>
<string>${moved}</string>` : ""}`,
      label: "Podfile, Info.plist",
    },
    {
      title: "Android: the plugin and the key",
      text: "The plugin writes the key into release builds, reports every OkHttp call and uploads the R8 mapping. The SDK needs core library desugaring.",
      code: `// android/build.gradle
buildscript {
    repositories { maven { url "${SDK_REPO}" } }
    dependencies { classpath("com.example.artemis:artemis-gradle-plugin:${SDK_VERSION}") }
}
allprojects { repositories { maven { url "${SDK_REPO}" } } }

// android/app/build.gradle
apply plugin: "${SDK_PLUGIN}"

artemis {
    appKey = "<app key>"
    environment = "${environmentOf(workspace)}"${debugGradle(workspace)}${moved ? `
    endpoint = "${moved}"` : ""}
}

android {
    compileOptions { coreLibraryDesugaringEnabled true }
}

dependencies {
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.0.4")
}`,
      label: "Gradle",
    },
    {
      title: "Name the screens",
      text: "React Native shows every screen in one view controller and one Activity, so the SDK needs the navigator to name them. Without React Navigation, call useArtemisScreen(\"Checkout\") in each screen.",
      code: `import { createNavigationContainerRef, NavigationContainer } from "@react-navigation/native";
import { trackNavigation } from "artemis-mobile-react-native";

const navigationRef = createNavigationContainerRef();

<NavigationContainer ref={navigationRef} onReady={() => trackNavigation(navigationRef)}>`,
      label: "App.tsx",
    },
    {
      title: "Say who is using it",
      text: SAY_WHO,
      code: `import { Artemis } from "artemis-mobile-react-native";

Artemis.setUser({ id: user.id, name: user.name, email: user.email });   // clearUser() on logout
Artemis.setAttribute("region", user.region);
Artemis.event("checkout.submit", { outcome: "success" });`,
      label: "TypeScript",
    },
    {
      title: "Release and check",
      text: "Open a few screens and send the app to the background to flush. Sessions, screens, taps (named by testID), calls, crashes, JavaScript errors and the replay show on this page within minutes. A view with testID starting artemis-hidden is recorded as a grey box.",
    },
    {
      title: "To remove it",
      text: "Uninstall the package, delete the two pods, the Artemis keys in Info.plist, the plugin lines and the artemis { } block. To stop data without a new build, an administrator turns on the app's kill switch.",
    },
  ];
}

export function webSteps(app: string, workspace: SetupWorkspace, origins: string[], install: WebInstall): SetupStep[] {
  const init = `{
  url: "${RUM_INTAKE}",
  apiKey: "<app key>",
  app: { name: "${app}", version: "1.0.0", release: "<build id>", environment: "${environmentOf(workspace)}" },`;
  const steps: SetupStep[] = [
    {
      title: "Get an app key",
      text: "Send this to an Artemis Insight administrator. They add the site in Artemis Insight and send its key, which is shown to them only once. The key is accepted only from the addresses listed, so list every one the site runs on.",
      code: keyRequest("web", app, workspace, origins),
      label: "Message",
    },
  ];
  if (install === "helm") {
    steps.push(
      {
        title: "Turn it on in the values",
        text: `For a Node frontend (Next.js, Nuxt, Express) deployed with the ${RUM_CHART} chart: the chart adds Faro to the <head> of every HTML page the server sends. No change to the app's code or image.`,
        code: `rum:
  enabled: true
  key: "<app key>"
  app: ${app}
  environment: ${environmentOf(workspace)}
  replay:
    enabled: true        # session replay (rrweb); typed input is masked
    sampleRate: 1        # share of sessions recorded, 0 to 1
  # traceUrls: ["^https://api\\.example\\.example\\.com/"]   # links page calls to backend traces`,
        label: "values.yaml",
      },
      {
        title: "Deploy",
        text: "The next deploy of the service carries it; the pod restarts once. rum.enabled: false takes it out again; rum.replay.enabled: false keeps RUM but stops recording replays. The key is public by design: browsers send it, and it is accepted only from the sites listed.",
      },
    );
  } else if (install === "npm") {
    steps.push(
      {
        title: "Install the SDK",
        text: "Grafana Faro, open source. No account or other vendor is involved.",
        code: `npm install @grafana/faro-web-sdk@${FARO_VERSION} @grafana/faro-web-tracing@${FARO_VERSION}`,
        label: "Terminal",
      },
      {
        title: "Start it",
        text: "Once, in the app's entry file before rendering. List your own API addresses so page requests link to backend traces (the API must allow the traceparent header).",
        code: `import { getWebInstrumentations, initializeFaro } from "@grafana/faro-web-sdk";
import { TracingInstrumentation } from "@grafana/faro-web-tracing";

initializeFaro(${init}
  instrumentations: [
    ...getWebInstrumentations(),
    new TracingInstrumentation({
      instrumentationOptions: { propagateTraceHeaderCorsUrls: [/^https:\\/\\/api\\.example\\.example\\.com\\//] },
    }),
  ],
});`,
        label: "main.ts",
      },
    );
  } else {
    steps.push({
      title: "Add it to the page",
      text: "In <head>, before the app's own scripts.",
      code: `<script src="https://unpkg.com/@grafana/faro-web-sdk@${FARO_VERSION}/dist/bundle/faro-web-sdk.iife.js"></script>
<script src="https://unpkg.com/@grafana/faro-web-tracing@${FARO_VERSION}/dist/bundle/faro-web-tracing.iife.js"></script>
<script>
  GrafanaFaroWebSdk.initializeFaro(${init.replace(/\n/g, "\n  ")}
    instrumentations: [
      ...GrafanaFaroWebSdk.getWebInstrumentations(),
      new GrafanaFaroWebTracing.TracingInstrumentation(),
    ],
  });
</script>`,
      label: "index.html",
    });
  }
  steps.push({
    title: "Deploy and check",
    text: "Requests to /rum/v1/collect in the browser's network tab answer 202. A 403 means the page's address is not registered for the key. Sessions, page views, Web Vitals and errors show here within minutes.",
  });
  return steps;
}

/** The steps as Manage Observability › Setup shows them: the administrator makes the key there, so the
 * "ask an administrator" step goes, and a key made a moment ago is written into the snippets. */
export function managedSteps(steps: SetupStep[], appKey?: string): SetupStep[] {
  return steps.filter((s) => s.title !== "Get an app key")
    .map((s) => (appKey && s.code ? { ...s, code: s.code.split("<app key>").join(appKey) } : s));
}
