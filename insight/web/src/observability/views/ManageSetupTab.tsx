// Manage Observability › Setup: every way to send data to Artemis in one place,
// per workspace, with what it already sends. Each item opens one flow: where
// (the project, made here with its key or install command), how (the guide with
// real values) and check (first data). docs/observability/OBSERVABILITY_SETUP_PLAN.md
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { Icon, type IconName } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAgentApm, ObsAgentCluster, ObsManagedDatabase, ObsSyntheticChecksState, ObsProject, ObsRegisteredWorkspace, ObsRegistry, ObsWorkspace, ObservabilityApi } from "../api/observability.ts";
import { SETUP_GROUPS, SETUP_ITEMS, addedStatus, apmCoverage, apmStatus, hostsStatus, inWorkspace, isSetupItem, setupStatus, workspaceForLink, type SetupItem, type SetupItemId } from "../domain/observabilitySetupCatalog.ts";
import { appKeyState, appKeysOf, takesMobile, takesWebRum, workspaceKey, isHostProject, projectKindLabel } from "../domain/observabilityWorkspaces.ts";
import { ApmTab } from "./ManageApmTab.tsx";
import { DatabaseDialog, ManageDatabases } from "./ObservabilityDatabasesManage.tsx";
import { ManageChecks } from "./ObservabilitySyntheticsManage.tsx";
import { InstrumentTab } from "./ObservabilityInstrument.tsx";
import { LineOfCodeGuide, MobileGuide, SetupGuide } from "./ObservabilitySetupGuide.tsx";
import { AddProjectDialog, HostInstallDialog, KeysDialog } from "./ObservabilityWorkspacesAdmin.tsx";
import { SidePanel } from "./observabilityKit.tsx";
import { poolApmLine } from "../domain/observabilityHost.ts";
import { CopyBlock } from "./observabilityShared.tsx";
import { HostApmPanel } from "./ManageHostApm.tsx";
import { isHostGroup } from "../domain/observabilityHosts.ts";
import { AzureFlow } from "./ManageAzureSetup.tsx";
import { azureStatus } from "../domain/observabilityAzureSetup.ts";

type HostOs = "linux" | "windows";

const ICON: Record<SetupItemId, IconName> = {
  kubernetes: "nodes", hosts: "host", "apm-auto": "pulse", "apm-sdk": "service", "line-of-code": "command", "web-rum": "globe",
  mobile: "grid", databases: "database", uptime: "clock", azure: "topology",
};
const TONE_CLASS = { ok: "is-installed", warn: "is-paused", none: "", info: "is-removed" } as const;

function readParam(name: string): string | null {
  return typeof window === "undefined" ? null : new URLSearchParams(window.location.search).get(name);
}
function writeParams(values: Record<string, string | null>, push = false) {
  const url = new URL(window.location.href);
  for (const [k, v] of Object.entries(values)) { if (v === null) url.searchParams.delete(k); else url.searchParams.set(k, v); }
  if (`${url.pathname}${url.search}` === `${window.location.pathname}${window.location.search}`) return;
  // Opening a card is a step Back undoes; switching workspace or closing replaces.
  if (push) window.history.pushState(window.history.state, "", `${url.pathname}${url.search}`);
  else window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}`);
}

/** "1 web app reporting" next to six frontends on the User Experience page: say how many send data. */
function withFrontends<T extends { text: string }>(status: T, frontends: number | undefined): T {
  return frontends && frontends > 1 && status.text.includes("reporting") ? { ...status, text: `${status.text} · ${frontends} frontends` } : status;
}

const liveKey = (p: ObsProject, app: "web" | "mobile") => appKeysOf(p, app).some((k) => { const s = appKeyState(k); return s === "active" || s === "expiring"; });

/** The project as the setup guides read a workspace. */
function guideWorkspace(p: ObsProject, mobileIntake?: string): ObsWorkspace {
  return { cluster: p.cluster, project: p.project, registered: true, kind: p.kind, project_name: p.name, mobile_intake: mobileIntake,
    namespaces: [], pods: 0, services: 0, hosts: 0 };
}

/** A page of the Observability view, opened on a project of this workspace. */
function pageHref(p: { cluster: string; project: string }, view: string): string {
  return `/observability?${new URLSearchParams({ menu: "observability", ws: workspaceKey(p), view }).toString()}`;
}

function Step({ n, title, children }: { n: number; title: string; children: ReactNode }) {
  return <section className="obs-setup-step">
    <h4><span className="obs-instrument-num" aria-hidden="true">{n}</span>{title}</h4>
    {children}
  </section>;
}

/** Setup › VMs and Windows Servers: pick the kind, then each host project of the workspace with its servers. */
function HostsFlow({ api, workspace, clusters, onAdd, onReload }: { api: ObservabilityApi; workspace: ObsRegisteredWorkspace; clusters: ObsAgentCluster[] | null; onAdd: (os: HostOs) => void; onReload: () => void }) {
  const [installFor, setInstallFor] = useState<ObsProject | null>(null);
  const projects = workspace.projects.filter(isHostProject);
  const now = Date.now();
  return <>
    <Step n={1} title="Choose what to monitor">
      <p>Each choice makes an application in {workspace.name} and gives one install line with the token filled in. Run it on every server of that group; they report within a minute.</p>
      <div className="obs-host-choices">
        {HOST_CHOICES.map((c) => <div key={c.os} className="obs-host-choice">
          <div className="obs-host-choice-head"><span className="obs-setup-card-icon" aria-hidden="true"><Icon name="host" /></span><strong>{c.title}</strong></div>
          <p className="muted">{c.text}</p>
          <p className="obs-host-choice-run"><small>{c.run}</small></p>
          <button type="button" className="btn btn-primary" onClick={() => onAdd(c.os)}><Icon name="plus" />{c.button}</button>
        </div>)}
      </div>
    </Step>
    <Step n={2} title={`Servers in ${workspace.name}`}>
      {!projects.length ? <p className="muted">No VM or Windows Server application yet: choose one above.</p>
        : <ul className="obs-host-projects">{projects.map((p) => {
          const hosts = (clusters ?? []).filter((c) => c.platform === "hosts" && c.cluster === p.cluster).flatMap((c) => c.hosts ?? []);
          const live = hosts.filter((h) => h.last_seen_at && now - Date.parse(h.last_seen_at) < 10 * 60_000);
          const state = !clusters ? { tone: "", text: "Checking" } : !hosts.length ? { tone: "is-waiting", text: "Waiting for the first server" }
            : live.length === hosts.length ? { tone: "is-installed", text: `${live.length} reporting` } : { tone: "is-bad", text: `${live.length} of ${hosts.length} reporting` };
          return <li key={p.id}>
            <div className="obs-host-project-head">
              <strong>{p.name}</strong><span className="muted">{projectKindLabel(p)}</span>
              <span className={`agent-install-state ${state.tone}`}>{state.text}</span>
            </div>
            {hosts.length > 0 && <p className="obs-host-project-hosts">{hosts.map((h) => <span key={h.name} className={live.includes(h) ? "is-live" : "is-stale"} title={h.last_seen_at ? `Last seen ${new Date(h.last_seen_at).toLocaleString()}` : "Not seen yet"}>{h.name}{h.version ? <small> · {h.version}</small> : null}</span>)}</p>}
            <div className="obs-host-project-actions">
              <button type="button" className="btn btn-secondary" onClick={() => setInstallFor(p)}>Install line</button>
              <a className="btn btn-secondary" href={`/observability?${new URLSearchParams({ ws: workspaceKey(p), view: "hosts" }).toString()}`}>Open Hosts</a>
            </div>
          </li>;
        })}</ul>}
    </Step>
    <Step n={3} title="Trace the applications (optional)">
      {(() => {
        const groups = (clusters ?? []).filter((c) => isHostGroup(c) && projects.some((p) => p.cluster === c.cluster) && c.desired_state !== "removed");
        return groups.length ? <HostApmPanel api={api} groups={groups} onChanged={onReload} />
          : <p className="muted">The applications show here once a server reports; new servers can also turn it on with <strong>Also trace</strong> under the install line.</p>;
      })()}
      <details className="obs-host-apm-manual">
        <summary>On the server instead</summary>
        <p><strong>Windows Server (IIS, .NET Framework 4.6.2+ or .NET 6+)</strong>: every pool that serves an application, or one pool; only those pools are recycled.</p>
        <CopyBlock code={'& "C:\\ProgramData\\Artemis\\bin\\artemis-sensor.exe" host-apm enable --all --recycle'} label="PowerShell, as administrator: every pool" />
        <CopyBlock code={poolApmLine("YourAppPool")} label="or one pool" />
        <p><strong>Linux VM (systemd service: Java, Node.js, Python 3.10+ or .NET)</strong>: the service restarts with the tracer.</p>
        <CopyBlock code={"sudo artemis-sensor host-apm enable --unit orders.service --lang java --restart"} label="Shell, as root" />
        <p className="muted"><code>host-apm status</code> lists what is traced; <code>host-apm disable</code> turns it off.</p>
      </details>
    </Step>
    {installFor && <HostInstallDialog api={api} project={installFor} onClose={() => setInstallFor(null)} />}
  </>;
}

const HOST_CHOICES: Array<{ os: HostOs; title: string; text: string; run: string; button: string }> = [
  { os: "windows", title: "Windows Server", text: "IIS sites and application pools, Windows services, the Event Log and IIS request logs, CPU, memory and disks.", run: "Install: PowerShell as administrator", button: "Add Windows Servers" },
  { os: "linux", title: "Linux VM", text: "Processes and Docker containers, the journal and log files, CPU, memory, disks and installed packages.", run: "Install: shell as root", button: "Add Linux VMs" },
];

function DataState({ live }: { live: boolean | null }) {
  if (live === null) return <span className="agent-install-state is-waiting"><span className="obs-spinner" aria-hidden="true" />Checking for data</span>;
  return live
    ? <span className="agent-install-state is-installed">Reporting</span>
    : <span className="agent-install-state is-waiting"><span className="obs-spinner" aria-hidden="true" />Waiting for first data</span>;
}

const WEB_TROUBLE: Array<[string, string]> = [
  ["202", "Accepted."],
  ["401", "The key is wrong or revoked: make a new one under Keys & sites."],
  ["403", "The page's address is not one of the application's sites: add it under Keys & sites."],
  ["429", "Too much at once: an event per frame or keystroke."],
  ["CORS error", "The address is not a site of the application, or a proxy strips the headers."],
];

/** Web RUM and mobile apps: pick or add the project, then its guide with the real key, then first data. */
function AppFlow({ api, item, workspace, workspaces, reporting, mobileIntake, onRegistry, controlPlane }: {
  api: ObservabilityApi; item: SetupItem; controlPlane: boolean; workspace: ObsRegisteredWorkspace; workspaces: ObsRegisteredWorkspace[];
  /** Pairs with browser (web) or app (mobile) data in the last 24 hours; null while it is read. */
  reporting: ReadonlySet<string> | null; mobileIntake?: string; onRegistry: (r: ObsRegistry) => void;
}) {
  const kind = item.kind as "web" | "mobile";
  const liveOf = (p: { cluster: string; project: string }) => reporting ? reporting.has(workspaceKey(p)) : null;
  // An app lives in a project of its own or joined to a cluster project (the add dialog asks which).
  const projects = workspace.projects.filter((p) => kind === "web" ? takesWebRum(p) : takesMobile(p));
  const [chosen, setChosen] = useState<number | null>(projects[0]?.id ?? null);
  const [adding, setAdding] = useState(false);
  const [keysId, setKeysId] = useState<number | null>(null);
  const keysFor = projects.find((p) => p.id === keysId);
  const [fresh, setFresh] = useState<{ id: number; key: string } | null>(null);
  const project = projects.find((p) => p.id === chosen) ?? projects[0];
  const noun = kind === "web" ? "web app" : "mobile app";
  return <>
    <Step n={1} title={kind === "web" ? "The site" : "The app"}>
      {projects.length ? <div className="table-wrap"><table>
        <thead><tr><th>{kind === "web" ? "Web app" : "App"}</th>{kind === "web" && <th>Sites</th>}<th>Key</th><th>Data</th><th aria-label="Actions" /></tr></thead>
        <tbody>{projects.map((p) => <tr key={p.id} className={p.id === project?.id ? "is-selected" : undefined}>
          <td><label className="obs-setup-pick"><input type="radio" name="setup-project" checked={p.id === project?.id} onChange={() => setChosen(p.id)} />{p.name}</label>
            <small className="muted obs-block">{p.kind === "agent" ? `With cluster ${workspaceKey(p)}` : "Its own application"}</small></td>
          {kind === "web" && <td>{(p.origins ?? []).length ? (p.origins ?? []).map((o) => <code key={o} className="obs-block">{o}</code>) : <span className="agent-install-state is-bad">No site</span>}</td>}
          <td>{liveKey(p, kind) ? <span className="agent-install-state is-installed">Active</span> : <span className="agent-install-state is-bad">No key</span>}</td>
          <td><DataState live={liveOf(p)} /></td>
          <td className="obs-registry-actions">{controlPlane && <button type="button" className="btn btn-secondary" onClick={() => setKeysId(p.id)}>{kind === "web" ? "Keys & sites" : "Keys & settings"}</button>}</td>
        </tr>)}</tbody>
      </table></div> : <p className="muted">{workspace.name} has no {noun} yet.</p>}
      {controlPlane ? <button type="button" className="btn btn-primary" onClick={() => setAdding(true)}><Icon name="plus" />Add a {noun}</button>
        : <p className="notice">App keys and sites are made on the control-plane instance; an application made there shows here with its steps.</p>}
    </Step>
    {project && <Step n={2} title={kind === "web" ? "Add the browser SDK" : "Add the Artemis Mobile SDK"}>
      {fresh?.id === project.id
        ? <p className="notice" role="status">The new key is written into the steps below. Copy them now: it is not shown again.</p>
        : <p className="muted">Use the key you were shown when it was made.{controlPlane ? " Under Keys & sites you can make a new one (the old one keeps working as long as you choose)." : " A new key is made on the control-plane instance."}</p>}
      {kind === "web"
        ? <SetupGuide platform="web" workspace={guideWorkspace(project, mobileIntake)} managed appKey={fresh?.id === project.id ? fresh.key : undefined} sites={project.origins ?? []} />
        : <MobileGuide workspace={guideWorkspace(project, mobileIntake)} managed appKey={fresh?.id === project.id ? fresh.key : undefined} />}
    </Step>}
    {project && <Step n={3} title="Check">
      <p><DataState live={liveOf(project)} /> <a className="obs-link" href={pageHref(project, kind === "web" ? "rum" : "mobile")}>Open {kind === "web" ? "Web Apps" : "Mobile Apps"} for {project.name}</a></p>
      {kind === "web" && <dl className="obs-loc-trouble">{WEB_TROUBLE.map(([code, why]) => <div key={code}><dt><code>{code}</code></dt><dd className="muted">{why}</dd></div>)}</dl>}
      {kind === "web" && <p className="muted">The answers are those of <code>/rum/v1/collect</code> in the browser's network tab. A quiet site may only show over the 7d range.</p>}
    </Step>}
    {adding && <AddProjectDialog api={api} workspace={workspace} workspaces={workspaces} controlPlane={controlPlane} initialKind={kind} onSaved={onRegistry}
      onCreated={({ project: made, key }) => { setChosen(made.id); if (key) setFresh({ id: made.id, key }); }}
      onClose={() => setAdding(false)} />}
    {keysFor && <KeysDialog api={api} project={keysFor} app={kind} vitals={[]} clusters={workspace.projects}
      onSaved={(r) => { onRegistry(r); if (r.key) setFresh({ id: keysFor.id, key: r.key }); }}
      onClose={() => setKeysId(null)} />}
  </>;
}

function ClusterFlow({ api, workspace, workspaces, reporting, onRegistry, onTab, controlPlane, clusterNamespaces }: {
  api: ObservabilityApi; controlPlane: boolean; workspace: ObsRegisteredWorkspace; workspaces: ObsRegisteredWorkspace[];
  clusterNamespaces?: ObsRegistry["cluster_namespaces"];
  reporting: ReadonlySet<string>; onRegistry: (r: ObsRegistry) => void; onTab: (tab: "apm" | "clusters") => void;
}) {
  const [adding, setAdding] = useState(false);
  const clusters = workspace.projects.filter((p) => p.kind === "agent" && !isHostProject(p));
  return <>
    <Step n={1} title="Install the agent">
      {clusters.length > 0 && <div className="table-wrap"><table>
        <thead><tr><th>Application</th><th>Reports as</th><th>Data</th></tr></thead>
        <tbody>{clusters.map((p) => <tr key={p.id}><td><a href={pageHref(p, "overview")}>{p.name}</a></td><td><code>{workspaceKey(p)}</code></td><td><DataState live={reporting.has(workspaceKey(p))} /></td></tr>)}</tbody>
      </table></div>}
      <p className="muted">{controlPlane ? "Adding a cluster makes its one-time helm command (the token is shown once). An agent already installed there is added the same way with the command turned off." : "Install commands are made in Artemis Insight while it is the control plane; a cluster that already reports is added here to group it."}</p>
      <button type="button" className="btn btn-primary" onClick={() => setAdding(true)}><Icon name="plus" />Add a cluster</button>
    </Step>
    {controlPlane && <Step n={2} title="Then">
      <ul className="obs-setup-next">
        <li>Choose which namespaces send data: <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => onTab("clusters")}>Clusters</button>.</li>
        <li>Turn on tracing with exceptions per namespace: <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => onTab("apm")}>APM</button>.</li>
      </ul>
    </Step>}
    {adding && <AddProjectDialog api={api} workspace={workspace} workspaces={workspaces} controlPlane={controlPlane} initialKind="agent" clusterNamespaces={clusterNamespaces} onSaved={onRegistry} onClose={() => setAdding(false)} />}
  </>;
}

/** Databases and uptime checks belong to one cluster of the workspace (its agent probes or connects):
 * pick it, then add and edit them here; the page shows the data. */
function ClusterScopedFlow({ api, workspace, item, onAdded }: { api: ObservabilityApi; workspace: ObsRegisteredWorkspace; item: "databases" | "uptime"; onAdded: () => void }) {
  const agents = workspace.projects.filter((p) => p.kind === "agent");
  const [pick, setPick] = useState(() => agents[0] ? workspaceKey(agents[0]) : "");
  const [adding, setAdding] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [notice, setNotice] = useState("");
  const target = agents.find((p) => workspaceKey(p) === pick) ?? agents[0];
  if (!target) return <Step n={1} title="Where"><p className="notice">{workspace.name} has no cluster yet: add one under Kubernetes cluster first.</p></Step>;
  const pair = { cluster: target.cluster, project: target.project };
  const changed = () => { setRefresh((n) => n + 1); onAdded(); };
  return <>
    <Step n={1} title="Where">
      <p>{item === "databases"
        ? "The cluster's agent connects to each database with the monitoring user: PostgreSQL, MySQL or SQL Server. The DBA makes that user from the setup SQL shown in Add database."
        : "Gatus probes each address from PDC and DRC; failures and response times show on the workspace's Uptime page. A Gatus the team already runs can be connected below."}</p>
      {agents.length > 1 && <label className="obs-inline-label"><span>Cluster</span>
        <select value={pick} onChange={(e) => setPick(e.target.value)}>{agents.map((p) => <option key={p.id} value={workspaceKey(p)}>{p.name}</option>)}</select>
      </label>}
    </Step>
    <Step n={2} title={item === "databases" ? "Databases" : "Checks"}>
      {item === "databases"
        ? <ManageDatabases inline api={api} workspace={pair} refresh={refresh} notice={notice} onAdd={() => setAdding(true)} onClose={() => undefined} onChanged={changed} />
        : <ManageChecks inline api={api} workspace={pair} onClose={() => undefined} onChanged={changed} />}
    </Step>
    <Step n={3} title="Check">
      <p>{item === "databases" ? "Within a minute or two each database shows connected; its load, query samples and plans then fill the Databases page." : "Within a minute each check runs; its results fill the Uptime page."}</p>
      <a className="btn btn-secondary" href={pageHref(target, item === "databases" ? "databases" : "synthetics")}>Open {item === "databases" ? "Databases" : "Uptime"} on {target.name}</a>
    </Step>
    {adding && <DatabaseDialog api={api} workspace={pair} onClose={() => setAdding(false)} onSaved={(d) => {
      setAdding(false); changed();
      setNotice(d.admin_user ? `${d.name} is added. The agent sets artemis_monitor up and starts monitoring it within a minute or two.` : `${d.name} is added. The agent starts monitoring it within a minute or two.`);
    }} />}
  </>;
}

export function SetupTab({ api, tick, onTab, controlPlane = true }: { api: ObservabilityApi; tick: number; onTab: (tab: "apm" | "clusters" | "hosts") => void; controlPlane?: boolean }) {
  const [registry, setRegistry] = useState<ObsRegistry | null>(null);
  const [reporting, setReporting] = useState<Set<string>>(new Set());
  const [mobileIntake, setMobileIntake] = useState<string | undefined>();
  // The agent clusters and their APM reports: read only where Artemis Insight is the control plane.
  const [agentClusters, setAgentClusters] = useState<ObsAgentCluster[] | null>(null);
  const [addingHosts, setAddingHosts] = useState<"linux" | "windows" | null>(null);
  const [apm, setApm] = useState<Record<string, ObsAgentApm | null>>({});
  // Databases and uptime checks added from Artemis Insight (null: not readable here); `counted` reloads them.
  const [databases, setDatabases] = useState<ObsManagedDatabase[] | null>(null);
  const [checks, setChecks] = useState<ObsSyntheticChecksState | null>(null);
  const [counted, setCounted] = useState(0);
  // How many Azure resources the workspace monitors (null: unread or Azure not connected).
  const [azureCount, setAzureCount] = useState<number | null>(null);
  const [azureDirty, setAzureDirty] = useState(false);
  const [error, setError] = useState("");
  const [chosenWs, setChosenWs] = useState<string | null>(() => readParam("workspace"));
  const [item, setItem] = useState<SetupItemId | null>(() => { const v = readParam("item"); return isSetupItem(v) ? v : null; });

  const load = useCallback(async () => {
    const [reg, list] = await Promise.all([api.registry(), api.workspaces().catch(() => null)]);
    setRegistry(reg);
    if (list) {
      setReporting(new Set(list.workspaces.filter((w) => w.reporting).map(workspaceKey)));
      setMobileIntake(list.mobile_intake);
    }
    setError("");
  }, [api]);
  useEffect(() => { load().catch((e: Error) => setError(e.message)); }, [load, tick]);
  useEffect(() => {
    api.managedDatabases().then((r) => setDatabases(r.databases), () => setDatabases(null));
    api.syntheticChecks().then(setChecks, () => setChecks(null));
  }, [api, tick, counted]);
  useEffect(() => {
    if (!controlPlane) return;
    api.agentClusters().then((r) => setAgentClusters(r.clusters), () => setAgentClusters(null));
  }, [api, controlPlane, tick]);

  const workspaces = useMemo(() => registry?.workspaces ?? [], [registry]);
  const workspace = workspaceForLink(workspaces, chosenWs, readParam("ws")) ?? workspaces[0];
  useEffect(() => {
    if (!workspace) return;
    let alive = true;
    setAzureCount(null);
    api.azureSelection(workspace.id).then((s) => { if (alive) setAzureCount(s.resources.length); }, () => undefined);
    return () => { alive = false; };
  }, [api, workspace?.id, tick]);
  // Browser and app data per project over the last 24 hours. A web or mobile app joined to a
  // cluster project shares its pair, so the pair reporting (the agent) says nothing about the app.
  const [appLive, setAppLive] = useState<{ web: Set<string>; mobile: Set<string>; frontends?: number } | null>(null);
  const appBeat = Math.floor(tick / 12);
  useEffect(() => {
    if (!workspace) return;
    let alive = true;
    const has = <T,>(pairs: Array<{ cluster: string; project: string }>, read: (p: { cluster: string; project: string }) => Promise<T>, live: (r: T) => boolean) =>
      Promise.all(pairs.map((p) => read(p).then((r) => (live(r) ? workspaceKey(p) : ""), () => ""))).then((keys) => new Set(keys.filter(Boolean)));
    // One web project's key can serve several frontends: they are counted from the same reads.
    const frontends = new Set<string>();
    Promise.all([
      has(workspace.projects.filter(takesWebRum), (p) => api.rum(p.cluster, p.project, "24h").then((r) => { for (const a of r.apps ?? []) frontends.add(`${workspaceKey(p)}/${a}`); return r; }), (r) => r.counts.some((c) => c.count > 0)),
      has(workspace.projects.filter(takesMobile), (p) => api.mobileCounts(p.cluster, p.project, "24h"), (r) => (r.current.sessions ?? 0) > 0),
    ]).then(([web, mobile]) => { if (alive) setAppLive({ web, mobile, frontends: frontends.size }); });
    return () => { alive = false; };
  }, [api, workspace?.id, appBeat]);
  useEffect(() => { setAppLive(null); }, [workspace?.id]);
  // The workspace's clusters that run the agent: auto-instrumentation is set on them.
  const wsClusters = useMemo(() => {
    const names = new Set((workspace?.projects ?? []).filter((p) => p.kind === "agent").map((p) => p.cluster));
    return (agentClusters ?? []).filter((c) => names.has(c.cluster) && !isHostGroup(c));
  }, [agentClusters, workspace]);
  // The workspace's VM and Windows Server groups: APM per application.
  const wsHostGroups = useMemo(() => {
    const names = new Set((workspace?.projects ?? []).filter(isHostProject).map((p) => p.cluster));
    return (agentClusters ?? []).filter((c) => names.has(c.cluster) && isHostGroup(c) && c.desired_state !== "removed");
  }, [agentClusters, workspace]);
  const clusterNames = wsClusters.map((c) => c.cluster).join(",");
  useEffect(() => {
    if (!clusterNames) return;
    let live = true;
    Promise.all(clusterNames.split(",").map((c) => api.agentApm(c).then((r) => [c, r] as const, () => [c, null] as const)))
      .then((pairs) => { if (live) setApm((prev) => ({ ...prev, ...Object.fromEntries(pairs) })); });
    return () => { live = false; };
  }, [api, clusterNames, tick]);
  const apmReports = wsClusters.map((c) => apm[c.cluster]).filter((r): r is ObsAgentApm => !!r);
  const coverage = controlPlane && agentClusters && (!wsClusters.length || apmReports.length) ? apmCoverage(apmReports) : null;

  function pickWorkspace(id: string) {
    setChosenWs(id);
    writeParams({ workspace: id, ws: null });
  }
  // Back closes an open card (and Forward opens it again).
  useEffect(() => {
    const onPop = () => { const v = readParam("item"); setItem(isSetupItem(v) ? v : null); const w = readParam("workspace"); if (w) setChosenWs(w); };
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  function open(next: SetupItemId | null) {
    if (next === null && azureDirty && !window.confirm("Azure checks are not saved. Close and lose them?")) return;
    setItem(next);
    // The workspace a ?ws= link resolved to is pinned by id: the URL dropped ws for workspace=id
    // but the state kept the old null, so the page fell back to the first workspace.
    if (workspace) setChosenWs(String(workspace.id));
    writeParams({ item: next, ...(workspace ? { workspace: String(workspace.id), ws: null } : {}) }, next !== null && item === null);
  }

  if (!registry) return error ? <div className="notice error">{error}</div> : <Skeleton lines={6} />;
  if (!workspace) return <div className="agent-install-card"><h2>Setup</h2><p>Create a workspace first under <strong>Workspaces</strong>: everything set up here belongs to one.</p></div>;
  const current = SETUP_ITEMS.find((i) => i.id === item);

  return <section className="obs-setup" aria-label="Setup">
    {error && <div className="notice error">{error}</div>}
    <div className="agent-install-card obs-setup-head">
      <div>
        <h2>Setup</h2>
        <p className="muted">Everything that sends data to Artemis, for one workspace: add it, follow the steps with real values, see the first data arrive.</p>
      </div>
      <label className="obs-inline-label"><span>Workspace</span>
        <select value={workspace.id} onChange={(e) => pickWorkspace(e.target.value)}>
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select>
      </label>
    </div>
    {SETUP_GROUPS.map((group) => <section key={group} className="obs-setup-group" aria-label={group}>
      <h3>{group}</h3>
      <div className="obs-setup-grid">{SETUP_ITEMS.filter((i) => i.group === group).map((i) => {
        const status = i.id === "apm-auto" ? apmStatus(coverage)
          : i.id === "hosts" ? hostsStatus(controlPlane ? agentClusters : null, workspace)
          : i.id === "databases" ? addedStatus("databases", databases && inWorkspace(databases, workspace).length)
          : i.id === "azure" ? azureStatus(azureCount)
          : i.id === "uptime" ? addedStatus("uptime", checks && inWorkspace(checks.checks, workspace).length, checks ? inWorkspace(checks.sources, workspace).length : 0)
          : (i.kind === "web" || i.kind === "mobile") && !appLive ? { tone: "info" as const, text: "Checking for data" }
          : withFrontends(setupStatus(i, workspace, i.kind === "web" ? appLive!.web : i.kind === "mobile" ? appLive!.mobile : reporting), i.kind === "web" ? appLive!.frontends : undefined);
        return <button key={i.id} type="button" className={`obs-setup-card is-${status.tone}`} onClick={() => open(i.id)}>
          <span className="obs-setup-card-icon" aria-hidden="true"><Icon name={ICON[i.id]} /></span>
          <span className="obs-setup-card-body">
            <strong>{i.label}</strong>
            <small className="muted">{i.hint}</small>
            <span className={`agent-install-state ${TONE_CLASS[status.tone]}`}>{status.text}</span>
          </span>
        </button>;
      })}</div>
    </section>)}

    {current && <SidePanel label={current.label} onClose={() => open(null)}
      header={<div><small className="muted">Setup · {workspace.name}</small><h3 className="obs-panel-title">{current.label}</h3></div>}>
      <div className="obs-setup-flow">
        {(current.id === "web-rum" || current.id === "mobile") && <AppFlow key={`${current.id}-${workspace.id}`} api={api} item={current} workspace={workspace} workspaces={workspaces} reporting={appLive ? (current.id === "web-rum" ? appLive.web : appLive.mobile) : null} mobileIntake={mobileIntake} onRegistry={setRegistry} controlPlane={controlPlane} />}
        {current.id === "kubernetes" && <ClusterFlow clusterNamespaces={registry.cluster_namespaces} api={api} workspace={workspace} workspaces={workspaces} reporting={reporting} onRegistry={setRegistry} controlPlane={controlPlane} onTab={(tab) => { open(null); onTab(tab); }} />}
        {current.id === "hosts" && !controlPlane && <p className="notice">Hosts are added in Artemis Insight while it is the control plane.</p>}
        {current.id === "hosts" && controlPlane && <HostsFlow api={api} workspace={workspace} clusters={agentClusters} onAdd={setAddingHosts} onReload={() => { api.agentClusters().then((r) => setAgentClusters(r.clusters), () => undefined); }} />}
        {current.id === "apm-auto" && !controlPlane && <p className="notice">Namespaces are turned on in Artemis Insight while it is the control plane.</p>}
        {current.id === "apm-auto" && controlPlane && <>
          <Step n={1} title="Per namespace, no image change">
            <p>The agent's webhook adds the OpenTelemetry agent to new pods of the namespaces you turn on, in the language it detects; pods that already run dd-trace are pointed at the agent instead. A workload is traced once its pods restart.</p>
            {!wsClusters.length && <><p className="muted">{agentClusters ? "This workspace has no cluster running the agent yet." : "The cluster list could not be read."}</p>
              <button type="button" className="btn btn-primary" onClick={() => open("kubernetes")}><Icon name="plus" />Add a cluster</button></>}
          </Step>
          {wsClusters.length > 0 && <Step n={2} title="Namespaces and restarts">
            <ApmTab api={api} clusters={wsClusters} tick={tick} />
          </Step>}
          {wsHostGroups.length > 0 && <Step n={wsClusters.length ? 3 : 2} title="VMs and Windows Servers">
            <HostApmPanel api={api} groups={wsHostGroups} onChanged={() => { api.agentClusters().then((r) => setAgentClusters(r.clusters), () => undefined); }} />
          </Step>}
        </>}
        {current.id === "apm-sdk" && <InstrumentTab />}
        {current.id === "line-of-code" && <LineOfCodeGuide />}
        {(current.id === "databases" || current.id === "uptime") && <ClusterScopedFlow key={`${current.id}-${workspace.id}`} api={api} workspace={workspace} item={current.id} onAdded={() => setCounted((n) => n + 1)} />}
        {current.id === "azure" && <AzureFlow key={workspace.id} api={api} workspace={workspace} onSaved={(count) => { setAzureCount(count); void load(); }} onDirty={setAzureDirty} />}
      </div>
    </SidePanel>}
    {addingHosts && <AddProjectDialog api={api} workspace={workspace} workspaces={workspaces} controlPlane={controlPlane} initialKind="agent" initialRuns={addingHosts} onSaved={setRegistry}
      onCreated={() => { api.agentClusters().then((r) => setAgentClusters(r.clusters), () => undefined); }} onClose={() => setAddingHosts(null)} />}
  </section>;
}
