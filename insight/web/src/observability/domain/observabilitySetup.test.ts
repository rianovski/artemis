import assert from "node:assert/strict";
import { MOBILE_INTAKE, RUM_INTAKE, SDK_COORDINATE, androidSteps, appSlug, iosSteps, environmentOf, keyRequest, originsOf, reactNativeSteps, registeredApp, webSteps } from "./observabilitySetup.ts";

const ws = { cluster: "aks-orders", project: "orders" };

assert.equal(appSlug("  Orders Android!! ", "android"), "orders-android", "a typed name becomes a service name");
assert.equal(appSlug("", "android"), "my-app-android", "an empty name keeps a placeholder");
assert.equal(appSlug("___", "web"), "my-app-web");

assert.deepEqual(originsOf("orders.example.com, https://orders-dev.example.com/login?x=1\nhttps://orders.example.com"),
  ["https://orders.example.com", "https://orders-dev.example.com"], "addresses keep scheme and host only, once each");
assert.deepEqual(originsOf("localhost nothing javascript:alert(1)"), [], "anything that is not a site address is dropped");

const android = androidSteps("orders-android", ws);
const androidText = android.map((s) => s.code ?? "").join("\n");
assert.ok(androidText.includes(`id("com.example.artemis") version "0.6.0"`) && androidText.includes(SDK_COORDINATE), "installed by the plugin and the library");
assert.ok(androidText.includes(`maven("https://insight.example.com/api/public/sdk/maven")`) && !androidText.includes("tfs.example.com"), "the SDK comes from Artemis Insight, no git");
assert.ok(!androidText.includes("artemis-r8-mapping") && android.some((s) => s.text.includes("uploads its R8 mapping")), "the plugin uploads the R8 mapping; no pipeline step");
assert.ok(!androidText.includes("ArtemisMobile.init") && !androidText.includes("interceptor()"), "no code to start it");
assert.ok(!androidText.includes(MOBILE_INTAKE), "the default intake is not repeated");
assert.ok(androidText.includes(`appKey = "<app key>"`) && !androidText.includes("ARTEMIS_FEED_TOKEN"), "the key sits in the build file; no token");
assert.ok(android[0].code?.includes("Workspace: aks-orders / orders"), "the key request names the workspace");

const npm = webSteps("orders-web", ws, ["https://orders.example.com"], "npm");
const npmText = npm.map((s) => s.code ?? "").join("\n");
assert.ok(npmText.includes(RUM_INTAKE) && npmText.includes(`name: "orders-web"`));
assert.ok(npmText.includes("propagateTraceHeaderCorsUrls: [/^https:\\/\\/api\\.example\\.example\\.com\\//]"), "the regex survives the template");
assert.ok(npm[0].code?.includes("Site addresses: https://orders.example.com"));
const html = webSteps("orders-web", ws, [], "script").map((s) => s.code ?? "").join("\n");
assert.ok(html.includes("GrafanaFaroWebSdk.initializeFaro(") && html.includes("faro-web-tracing.iife.js"));
assert.ok(!html.includes("import "), "the plain HTML variant has no module imports");
assert.ok(keyRequest("web", "x", ws).includes("<https://your-site.example.com>"), "no address typed yet keeps a placeholder");

{
  const project = { cluster: "mobile", project: "demo-workshop", registered: true, kind: "mobile", project_name: "STAR Workshop" };
  assert.equal(registeredApp("android", project), "demo-workshop", "a mobile project already has its name");
  assert.equal(registeredApp("web", project), null, "not a web project");
  assert.equal(registeredApp("android", { cluster: "demo-shop-dev", project: "demo-shop-dev", registered: true, kind: "agent" }), null);
  assert.equal(registeredApp("android", { cluster: "mobile", project: "x" }), null, "an unregistered pair still asks");
  const message = keyRequest("android", "demo-workshop", project);
  assert.ok(message.includes("STAR Workshop (mobile/demo-workshop)") && !message.includes("register"), message);
}

{
  const ios = iosSteps("orders-ios", ws);
  assert.ok(!ios.some((s) => s.code?.includes("ArtemisMobile.start")), "no code to start it");
  assert.ok(ios.some((s) => s.code?.includes("<key>ArtemisAppKey</key>")), "the key is in Info.plist");
  assert.ok(!ios.some((s) => s.code?.includes("ArtemisEndpoint")), "the default intake needs no setting");
  assert.ok(iosSteps("orders-ios", { ...ws, mobile_intake: "https://intake2.example.com/artemis" }).some((s) => s.code?.includes("<string>https://intake2.example.com/artemis/mobile</string>")), "a moved intake is named in Info.plist");
  assert.ok(ios.some((s) => s.code?.includes("SourcePackages/checkouts/artemis-mobile-ios/Scripts/artemis-upload-dsyms.sh") && s.code.includes("$(DWARF_DSYM_FOLDER_PATH)/$(DWARF_DSYM_FILE_NAME)/Contents/Resources/DWARF/$(EXECUTABLE_NAME)")), "one build phase uploads the dSYMs, after dsymutil");
  assert.ok(!ios.some((s) => s.code?.includes("artemis-dsym") || s.code?.includes("ArtemisBuild")), "no pipeline artifact and no build id: dSYMs are matched by UUID");
  assert.ok(ios.some((s) => s.code?.includes(".package(url: \"https://insight.example.com/api/public/sdk/ios/artemis-mobile-ios.git\", from: \"0.6.0\")")), "the package comes from Artemis Insight");
  assert.ok(!ios.some((s) => s.code?.includes("extraheader") || s.code?.includes("xcconfig")), "no pipeline token step");
  assert.ok(keyRequest("ios", "orders-ios", ws).includes("an iOS app"), "the iOS key request names the platform");
  assert.equal(appSlug("", "ios"), "my-app-ios");
  const project = { ...ws, registered: true, kind: "mobile", project: "orders-ios" };
  assert.equal(registeredApp("ios", project), "orders-ios", "a mobile project is an iOS app's project too");
}

{
  const moved = { cluster: "mobile", project: "orders-android", mobile_intake: "https://intake2.example.com/artemis/" };
  assert.ok(androidSteps("orders-android", moved).some((s) => s.code?.includes(`endpoint = "https://intake2.example.com/artemis/mobile"`)), "the server's mobile address reaches the guide");
  const web = webSteps("orders-web", { cluster: "web", project: "orders-web", mobile_intake: "https://intake2.example.com/artemis" }, [], "npm");
  assert.ok(web.some((s) => s.code?.includes(RUM_INTAKE)) && !web.some((s) => s.code?.includes("intake2.example.com")), "web RUM never takes the mobile address");
}

{
  const rn = reactNativeSteps("orders-rn", ws);
  const text = rn.map((s) => s.code ?? "").join("\n");
  assert.ok(text.includes("npm install git+https://insight.example.com/api/public/sdk/react-native/artemis-mobile-react-native.git#0.6.0"), "the package comes from Artemis Insight, pinned");
  assert.ok(text.includes("pod 'ArtemisMobile',    :git => 'https://insight.example.com/api/public/sdk/ios/artemis-mobile-ios.git', :tag => '0.6.0'") && text.includes("pod 'ArtemisAutoStart'"), "both pods, from Artemis Insight");
  assert.ok(text.includes('classpath("com.example.artemis:artemis-gradle-plugin:0.6.0")') && text.includes('url "https://insight.example.com/api/public/sdk/maven"'), "the Android plugin from Artemis Insight");
  assert.ok(!text.includes("tfs.example.com") && !text.includes("ARTEMIS_FEED_TOKEN"), "no git, no token");
  assert.ok(text.includes("coreLibraryDesugaringEnabled true"), "desugaring, which the SDK needs");
  assert.ok(text.includes("trackNavigation(navigationRef)"), "screens are named from the navigator");
  assert.ok(!text.includes(MOBILE_INTAKE) && !text.includes("ArtemisEndpoint") && !text.includes("endpoint ="), "the default intake is not repeated");
  const moved = reactNativeSteps("orders-rn", { ...ws, mobile_intake: "https://intake2.example.com/artemis" }).map((s) => s.code ?? "").join("\n");
  assert.ok(moved.includes("<string>https://intake2.example.com/artemis/mobile</string>") && moved.includes('endpoint = "https://intake2.example.com/artemis/mobile"'), "a moved intake is named on both platforms");
  assert.ok(keyRequest("react-native", "orders-rn", ws).includes("a React Native app (Android and iOS)"), "one key for both platforms");
  assert.equal(registeredApp("react-native", { ...ws, registered: true, kind: "mobile", project: "orders-rn" }), "orders-rn", "a mobile project is a React Native app's project too");
}

assert.equal(environmentOf({ cluster: "demo-shop-dev", project: "demo-shop-dev" }), "dev", "a dev workspace reports dev, not prod");
assert.equal(environmentOf({ cluster: "aks-prod", project: "orders-uat" }), "uat", "the project's name wins over the cluster's");
assert.equal(environmentOf({ cluster: "aks-orders", project: "orders" }), "prod", "a name that says nothing stays prod");
assert.equal(environmentOf({ cluster: "x", project: "shop-platform" }), "prod", "dev inside another word is not an environment");
assert.ok(webSteps("demo-shop-dev-web", { cluster: "demo-shop-dev", project: "demo-shop-dev" }, [], "npm").some((s) => s.code?.includes('environment: "dev"')), "the web snippet carries it");

const devWs = { cluster: "demo-shop-dev", project: "demo-shop-dev" };
assert.ok(androidSteps("a", devWs).some((s) => s.code?.includes("debug = true")), "a dev workspace's Android guide sends from debug builds");
assert.ok(iosSteps("a", devWs).some((s) => s.code?.includes("<key>ArtemisDebug</key>")), "and its iOS guide");
assert.ok(!androidSteps("a", ws).some((s) => s.code?.includes("debug = true")), "a production guide leaves debug builds silent");
assert.ok(!iosSteps("a", ws).some((s) => s.code?.includes("ArtemisDebug")));
assert.ok(reactNativeSteps("a", devWs).filter((s) => s.code?.includes("debug = true") || s.code?.includes("ArtemisDebug")).length === 2, "React Native sets both platforms");

{
  const { managedSteps } = await import("./observabilitySetup.ts");
  const w = { cluster: "web", project: "demo-shop-web", registered: true, kind: "web" };
  const steps = webSteps("demo-shop-web", w, ["https://a.example.com"], "npm");
  const managed = managedSteps(steps, "aem_secretvalue");
  assert.ok(!managed.some((s) => s.title === "Get an app key"), "Setup makes the key itself");
  assert.ok(managed.some((s) => s.code?.includes('apiKey: "aem_secretvalue"')), "a fresh key is filled in");
  assert.ok(managedSteps(steps).some((s) => s.code?.includes("<app key>")), "no key: the placeholder stays");
}

// The Helm way: values only, with the app name and the key placeholder that Setup fills in.
{
  const helm = webSteps("demo-shopv2-fe-web", ws, [], "helm");
  const values = helm.find((s) => s.label === "values.yaml")?.code ?? "";
  assert.ok(values.includes("enabled: true") && values.includes("app: demo-shopv2-fe-web") && values.includes('key: "<app key>"'));
  assert.ok(values.includes("replay:\n    enabled: true"));
  assert.ok(!helm.some((s) => s.code?.includes("npm install")), "the chart needs no package");
}
assert.ok(RUM_INTAKE.startsWith("https://intake.example.com/"), "browsers on the internet reach the RUM intake");
