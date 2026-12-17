// The install steps an empty Mobile or RUM page shows. On a mobile or web
// project the app's name is the project's, so nothing is typed; elsewhere the
// app's name (and a web app's address) is typed once and every snippet below
// is ready to paste.
import { createContext, useContext, useState, type ReactNode } from "react";
import type { ObsWorkspace } from "../api/observability.ts";
import { androidSteps, appSlug, iosSteps, managedSteps, originsOf, reactNativeSteps, registeredApp, webSteps, type SetupPlatform, type WebInstall } from "../domain/observabilitySetup.ts";
import { Tabs } from "./observabilityKit.tsx";
import { CopyBlock, EmptyCard, EmptyState } from "./observabilityShared.tsx";
import { setupLink, type SetupItemId } from "../domain/observabilitySetupCatalog.ts";

/** Whether the viewer may open Manage Observability (administrators): Setup lives there. */
export const ObsCanManage = createContext(false);

/** Where a data source is set up: a link to Manage Observability › Setup for administrators, a note for everyone else. */
export function SetupPointer({ item, workspace, label = "Set it up", extra, children }: { item: SetupItemId; workspace?: { cluster: string; project: string }; label?: string; extra?: Record<string, string>; children?: ReactNode }) {
  const canManage = useContext(ObsCanManage);
  return <p className="obs-setup-pointer">
    {children}{children ? " " : null}
    {canManage
      ? <a className="btn btn-primary obs-btn-sm" href={setupLink(item, workspace, extra)}>{label}</a>
      : <span className="muted">An administrator sets it up in Manage Observability › Setup.</span>}
  </p>;
}

/** managed: shown in Manage Observability › Setup, where the key is made, so the guide does not ask for one;
 * appKey: a key made a moment ago, written into the snippets. */
export function SetupGuide({ platform, workspace, managed = false, appKey, sites: knownSites }: { platform: SetupPlatform; workspace: ObsWorkspace; managed?: boolean; appKey?: string; sites?: string[] }) {
  const [name, setName] = useState("");
  const [sites, setSites] = useState("");
  const [install, setInstall] = useState<WebInstall>("npm");
  const own = registeredApp(platform, workspace);
  // Until a name is typed, the workspace's project names the app, so the message and snippets are ready as they stand.
  const suggested = appSlug(`${workspace.project}-${platform === "react-native" ? "mobile" : platform}`, platform);
  const app = own ?? (name.trim() ? appSlug(name, platform) : suggested);
  const all = platform === "android" ? androidSteps(app, workspace)
    : platform === "ios" ? iosSteps(app, workspace)
    : platform === "react-native" ? reactNativeSteps(app, workspace)
    : webSteps(app, workspace, knownSites ?? originsOf(sites), install);
  const steps = managed ? managedSteps(all, appKey) : all;
  return <div className="obs-setup-guide">
    <div className="obs-setup-fields">
      {!own && <label className="obs-inline-label"><span>App name</span>
        <input type="text" value={name} placeholder={suggested} maxLength={64} spellCheck={false} onChange={(e) => setName(e.target.value)} />
      </label>}
      {platform === "web" && !knownSites && <label className="obs-inline-label"><span>Site address</span>
        <input type="text" value={sites} placeholder="https://orders.example.com" spellCheck={false} onChange={(e) => setSites(e.target.value)} />
      </label>}
    </div>
    {platform === "web" && <Tabs value={install} onChange={setInstall} label="How the site is built" tabs={[["npm", "With a bundler (npm)"], ["script", "Plain HTML"], ["helm", "Helm chart"]]} />}
    <ol className="obs-setup-guide-steps">
      {steps.map((step) => <li key={step.title}>
        <strong>{step.title}</strong>
        <p>{step.text}</p>
        {step.code && <CopyBlock code={step.code} label={step.label} />}
      </li>)}
    </ol>
  </div>;
}

// RUM comes from the users' browsers, which no agent sees: an empty RUM page
// means the app's developers have not added the browser SDK yet, not a fault.
export function RumSetup({ workspace }: { workspace: ObsWorkspace }) {
  return <EmptyCard icon="globe" title="No browser data in this range">
    <small className="muted obs-block">RUM is measured in your users' browsers, so the agent cannot collect it by itself: the site sends it once the browser SDK is added. A quiet app may only show over the 7d range.</small>
    <SetupPointer item="web-rum" workspace={workspace} label="Set up web RUM" />
  </EmptyCard>;
}

type MobilePlatform = "android" | "ios" | "react-native";

/** The mobile install steps with a switch between Android, iOS and React Native. */
export function MobileGuide({ workspace, managed, appKey }: { workspace: ObsWorkspace; managed?: boolean; appKey?: string }) {
  const [platform, setPlatform] = useState<MobilePlatform>("android");
  return <>
    <Tabs value={platform} onChange={setPlatform} label="App platform" tabs={[["android", "Android"], ["ios", "iOS"], ["react-native", "React Native"]]} />
    <SetupGuide key={platform} platform={platform} workspace={workspace} managed={managed} appKey={appKey} />
    <p className="muted obs-setup-other">Flutter: the OpenTelemetry SDK gets everything except replay, ANRs and frame timings; ask an administrator for its guide.</p>
  </>;
}

export function MobileSetup({ workspace }: { workspace: ObsWorkspace }) {
  return <EmptyState kind="not-collected" what="Crashes, hangs, slow screens and failing calls happen on your users' devices, so the agent cannot see them by itself: the app sends them once the Artemis Mobile SDK is added.">
    <SetupPointer item="mobile" workspace={workspace} label="Set up a mobile app" />
  </EmptyState>;
}

// Phase 17.0, line of code: an error frame opens its file and line at the
// commit that ran. Three things must hold; the guide says which deploy path
// gives the commit, since the app's code never changes.
type LocPath = "own" | "chart";
interface LocStep { title: string; text: string; code?: string; label?: string }

// "own" works for any deploy, so it comes first; the generic-service chart is
// standard only in some projects. DemoShop's Fullcycle pipeline was the pilot
// and is just one project that already passes source.* to that chart.
const LOC_STEPS: Record<LocPath, LocStep[]> = {
  chart: [
    { title: "Check out the app in the deploy job", text: "The repository resource's version is fixed for the whole run, so this is the commit that was built.", code: "- checkout: app\n  path: app-vcs\n  fetchDepth: 1", label: "azure-pipelines.yml" },
    { title: "Pass the commit to the chart", text: "The generic-service chart (lab.helm, feature/generic-chart) turns source.* into the pod annotations and the tracer's environment: OTEL_RESOURCE_ATTRIBUTES with artemisTracing, DD_GIT_* with datadog.", code: "APP=\"$(Pipeline.Workspace)/app-vcs\"\nCOMMIT=\"$(git -C \"$APP\" rev-parse HEAD)\"\nREPO=\"$(git -C \"$APP\" remote get-url origin | sed -E 's#^(https://)[^@/]*@#\\1#; s#\\.git$##')\"\nhelm upgrade --install <release> ./generic-service -f values.yaml \\\n  --set-string source.commit=\"$COMMIT\" \\\n  --set-string source.repository=\"$REPO\"", label: "Deploy step" },
    { title: "Keep the tracer on", text: "artemisTracing: true (OpenTelemetry in the image) or datadog.enabled: true (dd-trace). A commit that is not 7 to 40 hex characters, or a repository that is not https, is ignored." },
    { title: "Check the release log", text: "Some project pipelines already pass source.* for you (DemoShop's Fullcycle does). Either way, the deploy step prints the commit it set; a warning \"No commit/repository\" means this release has no line of code, but it still deploys.", code: "Source: https://git.example.com/<project>/_git/<repo> @ <commit>", label: "Helm deploy step" },
  ],
  own: [
    { title: "Annotate the pod template", text: "The Artemis Sensor (0.18.3 or later) adds these to every span the pod sends, and the APM webhook hands them to the tracer it injects. A value the tracer sets itself wins.", code: "spec:\n  template:\n    metadata:\n      annotations:\n        artemis.example.com/commit: \"<commit sha>\"\n        artemis.example.com/repository: \"https://git.example.com/<project>/_git/<repo>\"", label: "Deployment" },
    { title: "Or set the tracer's environment", text: "Either one is enough. In OTEL_RESOURCE_ATTRIBUTES, write , and = inside the URL as %2C and %3D, and join any attributes you already set with a comma.", code: "# OpenTelemetry\nOTEL_RESOURCE_ATTRIBUTES=vcs.ref.head.revision=<commit>,vcs.repository.url.full=<repository url>\n\n# Datadog dd-trace\nDD_GIT_COMMIT_SHA=<commit>\nDD_GIT_REPOSITORY_URL=<repository url>", label: "Container env" },
  ],
};

const LOC_TROUBLE: Array<[string, string]> = [
  ["Errors have no stack", "The service is only seen through eBPF. Turn on a tracer inside the app: OpenTelemetry, dd-trace or APM auto-instrumentation."],
  ["A stack, but no Code button", "Its spans carry no commit. Check the pod's artemis.example.com/commit annotations after the next release."],
  ["A link, but no lines of code", "Artemis Insight cannot read that git project, or the repository is not on a configured git host. Give the source token read access to it."],
  ["One frame never opens", "It is a library (a jar, an npm package, a shared repository such as com.example.commerce.core). Only files in the service's own repository open."],
  ["The file is not found", "The container path is unusual. /app/, /src/, /usr/src/app/ and Java packages (src/main/java/…) are recognised; a monorepo is matched by the end of the path."],
  ["Frontend frames stay minified", "Web sourcemaps per release are not supported yet."],
];

/** How to give a service's errors their line of code. */
export function LineOfCodeGuide() {
  const [path, setPath] = useState<LocPath>("own");
  return <div className="obs-setup-guide obs-loc-guide">
    <p className="muted">A frame opens at its file and line when three things hold. The application's code does not change.</p>
    <ol className="obs-steps">
      <li><strong>A tracer inside the app</strong> sends stack traces (OpenTelemetry, dd-trace or APM auto-instrumentation). eBPF spans carry no stack.</li>
      <li><strong>The commit and repository</strong> are on its spans, set by the deploy, never guessed from a branch.</li>
      <li><strong>The repository is on a configured git host</strong> and Artemis Insight can read it, to show the lines around each frame.</li>
    </ol>
    <Tabs value={path} onChange={setPath} label="How the service is deployed" tabs={[["own", "Any chart or manifest"], ["chart", "generic-service chart"]]} />
    <ol className="obs-setup-guide-steps">
      {LOC_STEPS[path].map((step) => <li key={step.title}>
        <strong>{step.title}</strong>
        <p>{step.text}</p>
        {step.code && <CopyBlock code={step.code} label={step.label} />}
      </li>)}
    </ol>
    <h5 className="obs-subhead">Check it</h5>
    <CopyBlock label="Spans with a commit (Explore Traces or Tempo)" code={'{ resource.service.name = "<service>" && resource.vcs.ref.head.revision != nil }'} />
    <h5 className="obs-subhead">If it does not show</h5>
    <dl className="obs-loc-trouble">{LOC_TROUBLE.map(([sign, why]) => <div key={sign}><dt>{sign}</dt><dd className="muted">{why}</dd></div>)}</dl>
  </div>;
}
