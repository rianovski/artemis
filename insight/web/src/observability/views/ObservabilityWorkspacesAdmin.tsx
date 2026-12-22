// Manage Observability › Workspaces: an administrator creates workspaces and
// puts projects in them (a cluster, a mobile app, a web app). A project is one
// cluster/project pair and opens on the Observability page before it sends
// anything; teams are granted workspaces under Team access.
// docs/OBSERVABILITY_WORKSPACES_PLAN.md
import { useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { observabilityApi, type ObsAgentCluster, type ObsNamespacePolicy, type ObsMobileSettings, type ObsMobileVitalDef, type ObsProject, type ObsProjectKind, type ObsRegisteredWorkspace, type ObsRegistry, type ObsReportedNamespace, type ObsWorkspace, type ObservabilityApi } from "../api/observability.ts";
import { originsOf } from "../domain/observabilitySetup.ts";
import { bandInputsOf, bandsFromInputs, emptyConfig, journeysFromText, journeysToText, linesOf, rateOf, rateText, type BandInputs } from "../domain/observabilityMobileSettings.ts";
import { agentProjectId, appKeyState, appKeysOf, clusterProjectTree, coversText, GRACE_CHOICES, hubAppsLine, isHostProject, KIND_LABEL, namespaceChoices, projectKindLabel, projectPair, setupViewFor, takesMobile, takesWebRum, workspaceKey, type AppKeyState, type NamespaceChoice, type NamespaceOwner } from "../domain/observabilityWorkspaces.ts";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";
import { ClusterNamespacesDialog } from "./ClusterNamespacesDialog.tsx";
import { isSent, policyOf } from "../domain/observabilityNamespaces.ts";
import { AgentFeatures, agentInstallCommand, CommandBlock, DEFAULT_FEATURES, VALIDITY_DAYS } from "./AgentInstallView.tsx";
import { withBase } from "../../app/basePath.ts";
import { HostInstallCommands } from "./ManageHostsTab.tsx";

const KIND_HINT: Record<ObsProjectKind, string> = {
  agent: "A Kubernetes cluster with the Artemis Sensor: all of it, or some of its namespaces.",
  mobile: "An Android or iOS app that sends data with the Artemis Mobile SDK.",
  web: "A website that sends browser RUM.",
  azure: "Azure resources only (App Services, VMs, databases), checked under Setup › Azure. No agent to install.",
};

function pageLink(p: { cluster: string; project: string; kind: ObsProjectKind }): string {
  const view = setupViewFor(p.kind);
  const params = new URLSearchParams({ menu: "observability", ws: workspaceKey(p) });
  if (view) params.set("view", view);
  return withBase(`/observability?${params.toString()}`);
}

type Created = { project: ObsProject; command?: string; key?: string; joined?: boolean; hosts?: { token: string; env: string; os: HostOs } };
type HostOs = "linux" | "windows";
/** Where a cluster project's agent runs: a Kubernetes cluster, or a group of Linux VMs or of Windows Servers. */
export type AgentRuns = "kubernetes" | HostOs;
/** "What is it?": the agent's three places, then the two apps. */
const CHOICES: ReadonlyArray<{ kind: ObsProjectKind; runs?: AgentRuns; label: string; hint: string }> = [
  { kind: "agent", runs: "kubernetes", label: "Kubernetes cluster", hint: KIND_HINT.agent },
  { kind: "agent", runs: "linux", label: "Linux VM", hint: "Linux servers with or without Docker: host metrics, journal and file logs, containers, services. One line on each VM." },
  { kind: "agent", runs: "windows", label: "Windows Server", hint: "Windows Servers with IIS: host metrics, IIS sites and request logs, the Event Log, services. One line on each server." },
  { kind: "mobile", label: KIND_LABEL.mobile, hint: KIND_HINT.mobile },
  { kind: "web", label: KIND_LABEL.web, hint: KIND_HINT.web },
];

const hasKeys = (kind: ObsProjectKind) => kind === "mobile" || kind === "web";
/** A web or mobile app: what a key, a join or a split is for. */
export type AppKind = "web" | "mobile";
const isLive = (k: { expires_at?: string; revoked_at?: string }) => { const state = appKeyState(k); return state === "active" || state === "expiring"; };
/** The keys that still work, of one app when a cluster project holds both. */
const liveKeys = (p: ObsProject, app?: AppKind) => (app ? appKeysOf(p, app) : p.keys ?? []).filter(isLive);
const takesApp = (p: ObsProject, app: AppKind) => app === "web" ? takesWebRum(p) : takesMobile(p);
/** What a cluster project's dialog for one app is called. */
const APP_TITLE: Record<AppKind, string> = { web: "Web RUM", mobile: "Mobile app" };
/** The button that opens a web or mobile project's keys. */
const keysLabel = (p: ObsProject) => p.kind === "web" ? "Keys, sites & settings" : "Keys & settings";
/** The cluster projects a web or mobile app may join. A cluster reports as one
 * mobile app (its name and settings), so it takes a second only after the first left. */
export const joinableClusters = (projects: readonly ObsProject[], app: AppKind, workspaceId: number) =>
  projects.filter((c) => c.kind === "agent" && c.workspace_id === workspaceId && (app === "web" || !takesMobile(c)));

/** Where a web or mobile app's data lives, and the way to change it: join a
 * cluster project of the workspace (one project, every menu has data), take
 * the app a cluster holds out into a project of its own, or stop it there.
 * Keys move with it, so the builds already released keep working; what was
 * sent before stays where it was. */
function AppHome({ project, app, clusters, busy, onMerge, onSplit, onStop }: {
  project: ObsProject; app: AppKind; clusters: readonly ObsProject[]; busy: boolean;
  onMerge: (into: ObsProject) => void; onSplit: (name: string) => void; onStop: () => void;
}) {
  const [stopping, setStopping] = useState(false);
  const [into, setInto] = useState(clusters[0]?.id ?? 0);
  const [name, setName] = useState(`${project.name} ${app === "web" ? "web" : "app"}`);
  const target = clusters.find((c) => c.id === into);
  const what = app === "web" ? "Its keys and sites move there, so deployed pages keep working and their RUM shows" : "Its keys and settings move there, so released builds keep working and their sessions, crashes and journeys show";
  if (project.kind !== "agent") {
    return <section className="obs-registry-form" aria-label="Where its data goes">
      <h4>Where its data goes</h4>
      <p className="muted">Now its own application, <code>{workspaceKey(project)}</code>: its {app === "web" ? "Web Apps" : "Mobile"} page has data, the cluster pages are empty.</p>
      {clusters.length ? <>
        <label>Join a cluster application<select value={into} onChange={(event) => setInto(Number(event.target.value))}>
          {clusters.map((c) => <option key={c.id} value={c.id}>{c.name} ({workspaceKey(c)})</option>)}
        </select><small>{what} on that application next to its services. Data sent before stays under <code>{workspaceKey(project)}</code>. {project.name} is removed.{app === "mobile" ? " A cluster takes one mobile app: those that already have one are not listed." : ""}</small></label>
        <div><button className="btn btn-secondary" type="button" disabled={busy || !target} onClick={() => target && onMerge(target)}>Join {target?.name ?? "cluster"}</button></div>
      </> : <p className="muted">The workspace has no cluster application {app === "mobile" ? "free to take a mobile app" : "to join"}.</p>}
    </section>;
  }
  const label = app === "web" ? "web RUM" : "the mobile app";
  return <section className="obs-registry-form" aria-label="Where its data goes">
    <h4>Where its data goes</h4>
    <p className="muted">Joined to this cluster application: {app === "web" ? "its frontends' RUM shows" : "the app's data shows"} on <code>{workspaceKey(project)}</code>, next to its services.</p>
    <label>Move to its own {app} project<input value={name} onChange={(event) => setName(event.target.value)} maxLength={120} />
      <small>The {app === "web" ? "keys, sites" : "keys, settings"} and user hashing move to a new {app} application with this name; {app === "web" ? "deployed pages" : "released builds"} keep working and report there from about a minute on. Data sent before stays on this cluster.</small></label>
    <div><button className="btn btn-secondary" type="button" disabled={busy || !name.trim()} onClick={() => onSplit(name.trim())}>Move to its own application</button></div>
    <h4>Stop {label} here</h4>
    {stopping
      ? <div className="notice" role="alert">{app === "web" ? "Every web key is revoked and every site removed: browsers are refused" : "Every mobile key is revoked and the app's settings removed: the app is refused"} within about a minute. The cluster application and its services are not touched; data sent before stays.
        <div className="obs-registry-actions"><button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setStopping(false)}>Cancel</button>
          <button className="btn btn-danger" type="button" disabled={busy} onClick={onStop}>Stop {label}</button></div></div>
      : <div><button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setStopping(true)}>Stop {label}…</button></div>}
  </section>;
}

/** A new app key, shown once: the server keeps only its hash. */
function KeyReveal({ project, appKey }: { project: { name: string; kind: ObsProjectKind }; appKey: string }) {
  const [copied, setCopied] = useState(false);
  function copy() {
    void navigator.clipboard?.writeText(appKey).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    });
  }
  return <div className="agent-install-result">
    <div className="agent-install-result-head">
      <div><h3>App key for {project.name}</h3><p>Copy it now and send it to the app's developers. It is not shown again.</p></div>
      <button className="btn btn-primary" type="button" onClick={copy}><Icon name={copied ? "check" : "clipboard"} />{copied ? "Copied" : "Copy key"}</button>
    </div>
    <pre className="agent-install-command" tabIndex={0} aria-label="App key"><code>{appKey}</code></pre>
    <p className="agent-install-after">The key only lets an app send data for this {project.kind === "mobile" ? "app" : "site"}, so it can sit in the {project.kind === "mobile" ? "app" : "page"}. The hub accepts it within about a minute.</p>
  </div>;
}

const KEY_STATE_LABEL: Record<AppKeyState, { label: string; tone: string }> = {
  active: { label: "Active", tone: "is-installed" },
  expiring: { label: "Being replaced", tone: "is-paused" },
  expired: { label: "Expired", tone: "is-removed" },
  revoked: { label: "Revoked", tone: "is-removed" },
};

function formatTime(iso: string): string {
  return new Date(iso).toLocaleString("en-GB", { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** A mobile or web project's own settings; journeys, R8 and remote config are mobile only. */
const VITAL_UNIT_TEXT: Record<ObsMobileVitalDef["unit"], string> = { ms: "ms", percent: "%", s_per_hour: "s per hour", mb: "MB" };

function SettingsForm({ project, app, vitals, busy, onSave }: { project: ObsProject; app: AppKind; vitals: readonly ObsMobileVitalDef[]; busy: boolean; onSave: (settings: ObsMobileSettings) => void }) {
  const current = project.settings ?? {};
  const config = current.config ?? {};
  const mobile = app === "mobile";
  const [hash, setHash] = useState(current.hash_user_ids === true);
  const [journeys, setJourneys] = useState(journeysToText(current.journeys));
  const [r8, setR8] = useState(current.r8_project ?? "");
  const [disabled, setDisabled] = useState(config.disabled === true);
  const [sessionRate, setSessionRate] = useState(rateText(config.session_sample_rate));
  const [replayRate, setReplayRate] = useState(rateText(config.replay_sample_rate));
  const [mask, setMask] = useState(config.mask_all_text === true);
  const [batch, setBatch] = useState(config.batch_interval_seconds === undefined ? "" : String(config.batch_interval_seconds));
  const [hosts, setHosts] = useState((config.first_party_hosts ?? []).join("\n"));
  const [endpoints, setEndpoints] = useState((config.endpoints ?? []).join("\n"));
  const [bandInputs, setBandInputs] = useState<BandInputs>(bandInputsOf(current.vital_bands));
  const banded = vitals.filter((v) => v.poor !== undefined);
  const bands = bandsFromInputs(banded, bandInputs);
  const setBand = (key: string, side: "good" | "poor", value: string) =>
    setBandInputs((all) => ({ ...all, [key]: { good: all[key]?.good ?? "", poor: all[key]?.poor ?? "", [side]: value } }));
  const parsed = journeysFromText(journeys);
  const session = rateOf(sessionRate);
  const replay = rateOf(replayRate);
  const batchSeconds = batch.trim() ? Number(batch) : undefined;
  const problem = parsed.error ?? (mobile ? bands.error : undefined)
    ?? (Number.isNaN(session) || Number.isNaN(replay) ? "Sample rates are percentages from 0 to 100." : undefined)
    ?? (batchSeconds !== undefined && !(Number.isInteger(batchSeconds) && batchSeconds >= 5 && batchSeconds <= 300) ? "Send interval is 5 to 300 seconds." : undefined);

  function save(event: FormEvent) {
    event.preventDefault();
    if (problem) return;
    // A cluster project's settings serve both its apps: keep the mobile app's when saving the web one's.
    const next: ObsMobileSettings = { ...(project.kind === "agent" ? current : {}), hash_user_ids: hash || undefined };
    if (mobile) {
      next.journeys = parsed.journeys.length ? parsed.journeys : undefined;
      next.r8_project = r8.trim() || undefined;
      const c = { disabled: disabled || undefined, session_sample_rate: session, replay_sample_rate: replay, mask_all_text: mask || undefined,
        batch_interval_seconds: batchSeconds, first_party_hosts: linesOf(hosts), endpoints: linesOf(endpoints) };
      next.config = emptyConfig(c) ? undefined : c;
      next.vital_bands = bands.bands;
    }
    onSave(next);
  }

  return <form className="obs-registry-form" onSubmit={save}>
    <h4>Settings</h4>
    <label className="obs-registry-check"><input type="checkbox" checked={hash} onChange={(event) => setHash(event.target.checked)} />
      <span>Hash user id, name and email<small>The hub stores a hash instead of who the user is. Sessions of one user still group together, but the page shows no names.{project.kind === "agent" ? " On a cluster application it covers its web RUM and its mobile app alike." : ""}</small></span></label>
    {mobile && <>
      <label className="obs-registry-check"><input type="checkbox" checked={disabled} onChange={(event) => setDisabled(event.target.checked)} />
        <span>Stop sending (kill switch)<small>Apps stop sending anything within about 15 minutes, with no new build.</small></span></label>
      <div className="obs-registry-row">
        <label>Sessions recorded (%)<input inputMode="decimal" value={sessionRate} onChange={(event) => setSessionRate(event.target.value)} placeholder="as built" /></label>
        <label>Sessions with replay (%)<input inputMode="decimal" value={replayRate} onChange={(event) => setReplayRate(event.target.value)} placeholder="as built" /></label>
        <label>Send every (seconds)<input inputMode="numeric" value={batch} onChange={(event) => setBatch(event.target.value)} placeholder="as built" /></label>
      </div>
      <label className="obs-registry-check"><input type="checkbox" checked={mask} onChange={(event) => setMask(event.target.checked)} />
        <span>Mask all text in replays<small>Only makes privacy stricter: an app built to mask stays masked when this is off.</small></span></label>
      <label>Hosts that get a trace header<textarea rows={2} value={hosts} onChange={(event) => setHosts(event.target.value)} placeholder={"api.example.com\n*.example.com"} />
        <small>The app's own APIs, so a request opens its backend trace. Leave empty to keep what the app was built with.</small></label>
      <label>Intake addresses<textarea rows={2} value={endpoints} onChange={(event) => setEndpoints(event.target.value)} placeholder="https://intake.example.com/artemis" />
        <small>Tried in order before the address the app was built with, so the intake can move without a new build. https only.</small></label>
      <label>Journeys<textarea rows={4} value={journeys} onChange={(event) => setJourneys(event.target.value)} placeholder="Checkout: Add to cart = AddItem, AddItemV2 > Pay = SubmitPayment" />
        <small>One per line: the journey's name, a colon, then its steps in order separated by "&gt;". A step is "Name = Operation, Operation" or just an operation. Operations are GraphQL operation names, already on every request.</small></label>
      <label>Build pipeline (R8 mapping, dSYMs)<input value={r8} onChange={(event) => setR8(event.target.value)} placeholder="Collection/Project" />
        <small>The git project whose builds publish "artemis-r8-mapping" (Android) or "artemis-dsym" (iOS), so crash stacks of release builds are readable.</small></label>
      {banded.length > 0 && <fieldset className="obs-registry-bands">
        <legend>Vital bands</legend>
        <small>When a vital counts as good, needs work or poor for this app. Leave a value empty to keep the default shown. A start-up or screen time's poor events follow its poor value.</small>
        <div className="table-wrap"><table data-no-kit>
          <thead><tr><th>Vital</th><th>Good up to</th><th>Poor from</th></tr></thead>
          <tbody>{banded.map((v) => <tr key={v.key}>
            <td>{v.label}<small className="muted"> ({VITAL_UNIT_TEXT[v.unit]})</small></td>
            <td><input aria-label={`${v.label}: good up to`} inputMode="decimal" value={bandInputs[v.key]?.good ?? ""} placeholder={v.good === undefined ? "" : String(v.good)} onChange={(event) => setBand(v.key, "good", event.target.value)} /></td>
            <td><input aria-label={`${v.label}: poor from`} inputMode="decimal" value={bandInputs[v.key]?.poor ?? ""} placeholder={String(v.poor)} onChange={(event) => setBand(v.key, "poor", event.target.value)} /></td>
          </tr>)}</tbody>
        </table></div>
      </fieldset>}
    </>}
    {problem && <p className="notice error">{problem}</p>}
    <div><button className="btn btn-secondary" type="submit" disabled={busy || Boolean(problem)}>Save settings</button></div>
  </form>;
}

/** A mobile or web project's keys, and the sites of a web project, or one
 * app a cluster project holds (app: its web RUM or its mobile app).
 * clusters: the workspace's projects, for joining a web or mobile project to a cluster. */
export function KeysDialog({ api, project, app: appProp, vitals, clusters = [], onSaved, onClose }: {
  api: ObservabilityApi; project: ObsProject; app?: AppKind; vitals: readonly ObsMobileVitalDef[]; clusters?: readonly ObsProject[];
  onSaved: (registry: ObsRegistry) => void; onClose: () => void;
}) {
  const app: AppKind = project.kind === "agent" ? appProp ?? "web" : project.kind === "mobile" ? "mobile" : "web";
  const [grace, setGrace] = useState(GRACE_CHOICES[2]!.hours);
  const [sites, setSites] = useState((project.origins ?? []).join("\n"));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");
  const [newKey, setNewKey] = useState("");
  const keys = appKeysOf(project, app);
  const live = liveKeys(project, app);
  const web = app === "web";
  const noun = web ? "site" : "app";
  async function move(action: () => Promise<ObsRegistry>) {
    setBusy(true);
    setError("");
    try {
      onSaved(await action());
      onClose();
    } catch (err) {
      setError((err as Error).message);
      setBusy(false);
    }
  }

  async function act(action: () => Promise<ObsRegistry>, done: string) {
    setBusy(true);
    setError("");
    setSaved("");
    try {
      const registry = await action();
      onSaved(registry);
      if (registry.key) setNewKey(registry.key);
      setSaved(done);
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const typed = originsOf(sites);
  return <Dialog label={`Keys for ${project.name}`} onClose={() => { if (!busy) onClose(); }}>
    <div className="modal-header">
      <h3>{project.kind === "agent" ? APP_TITLE[app] : web ? "Keys, sites and settings" : "Keys and settings"} · {project.name}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={onClose}><Icon name="close" /></button>
    </div>
    <div className="modal-body obs-registry-form">
      {error && <div className="notice error">{error}</div>}
      {saved && !newKey && <div className="notice" role="status">{saved}</div>}
      {newKey && <KeyReveal project={{ name: project.name, kind: app }} appKey={newKey} />}
      {keys.length ? <div className="table-wrap"><table>
        <thead><tr><th>Key</th><th>State</th><th>Created</th><th aria-label="Actions" /></tr></thead>
        <tbody>{keys.map((k) => {
          const state = appKeyState(k);
          return <tr key={k.id}>
            <td><code>{k.hint}…</code></td>
            <td><span className={`agent-install-state ${KEY_STATE_LABEL[state].tone}`}>{KEY_STATE_LABEL[state].label}</span>
              {state === "expiring" && k.expires_at && <small className="muted"> until {formatTime(k.expires_at)}</small>}</td>
            <td>{formatTime(k.created_at)}{k.created_by ? <small className="muted"> · {k.created_by}</small> : null}</td>
            <td className="obs-registry-actions">{(state === "active" || state === "expiring") &&
              <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => void act(() => api.revokeAppKey(k.id), `Key ${k.hint}… revoked. Apps using it are refused within about a minute.`)}>Revoke</button>}</td>
          </tr>;
        })}</tbody>
      </table></div> : <p className="muted">{project.kind === "agent" ? (web ? "No web key yet: this cluster takes no browser RUM. Make a key and add the sites to join its frontends' RUM here." : "No mobile key yet: this cluster takes no mobile app. Make a key and build the app with it to send its data here.") : `No key yet: the ${noun} cannot send anything.`}</p>}
      <div className="obs-registry-newkey">
        {live.length > 0 && <label>Current keys<select value={grace} onChange={(event) => setGrace(Number(event.target.value))}>
          {GRACE_CHOICES.map((c) => <option key={c.hours} value={c.hours}>{c.label}</option>)}
        </select><small>Keep them working long enough for the app with the new key to be released.</small></label>}
        <button className="btn btn-primary" type="button" disabled={busy} onClick={() => { setNewKey(""); void act(() => api.createAppKey(project.id, live.length ? grace : 0, project.kind === "agent" ? app : undefined), "New key created."); }}><Icon name="plus" />New key</button>
      </div>
      {web && <form className="obs-registry-form" onSubmit={(event) => { event.preventDefault(); void act(() => api.setProjectOrigins(project.id, typed), "Sites saved."); }}>
        <label>Sites<textarea rows={3} value={sites} onChange={(event) => setSites(event.target.value)} placeholder={"https://shop.example.com\nhttps://shop-dev.example.com"} />
          <small>One address per line. Browser data is accepted only from these, with the key above.</small></label>
        <p className="muted">Saves as {typed.length ? typed.map((o) => <code key={o}>{o} </code>) : "no site: every browser request is refused"}</p>
        <div><button className="btn btn-secondary" type="submit" disabled={busy}>Save sites</button></div>
      </form>}
      <SettingsForm key={`${project.id}-${app}`} project={project} app={app} vitals={vitals} busy={busy} onSave={(settings) => void act(() => api.setMobileSettings(project.id, settings), "Settings saved. The hub applies them within about a minute; apps read theirs within about 15 minutes.")} />
      {takesApp(project, app) && <AppHome project={project} app={app} busy={busy}
        clusters={joinableClusters(clusters, app, project.workspace_id)}
        onMerge={(into) => void move(() => api.mergeProject(project.id, into.id))}
        onSplit={(name) => void move(() => api.splitProject(project.id, name, app))}
        onStop={() => void move(async () => {
          for (const k of live) await api.revokeAppKey(k.id);
          if (web) return api.setProjectOrigins(project.id, []);
          const rest = project.settings ?? {};
          return api.setMobileSettings(project.id, { hash_user_ids: appKeysOf(project, "web").some(isLive) ? rest.hash_user_ids : undefined });
        })} />}
    </div>
    <div className="modal-footer">
      <button className="btn btn-primary" type="button" disabled={busy} onClick={onClose}>Done</button>
    </div>
  </Dialog>;
}

/** A new install line for a group of hosts (a lost line, more servers): a fresh token, shown once. */
export function HostInstallDialog({ api, project, onClose }: { api: ObservabilityApi; project: ObsProject; onClose: () => void }) {
  const [validity, setValidity] = useState(VALIDITY_DAYS[0]);
  const [env, setEnv] = useState("production");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const os = project.platform === "windows" ? "windows" : "linux";
  const noun = os === "windows" ? "Windows Servers" : "VMs";
  function create() {
    setBusy(true);
    setError("");
    api.createEnrollToken(project.cluster, validity, "hosts").then((r) => setToken(r.token), (err: Error) => setError(err.message)).finally(() => setBusy(false));
  }
  return <Dialog label={`Install line for ${project.name}`} onClose={() => { if (!busy) onClose(); }}>
    <div className="modal-header">
      <h3>Install line for {project.name}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={onClose}><Icon name="close" /></button>
    </div>
    <div className="modal-body obs-registry-form">
      {token ? <HostInstallCommands api={api} os={os} group={project.cluster} token={token} project={project.project} env={env} />
        : <>
          <p>A new token for more {noun} in <code>{project.cluster}</code>. Hosts already installed keep working; earlier lines keep working until their token expires.</p>
          <label>Environment<input value={env} onChange={(event) => setEnv(event.target.value.trim())} required placeholder="production" /></label>
          <label>Certificate validity<select value={validity} onChange={(event) => setValidity(Number(event.target.value))}>
            {VALIDITY_DAYS.map((days) => <option key={days} value={days}>{days} days</option>)}
          </select></label>
          {error && <div className="notice error">{error}</div>}
        </>}
    </div>
    <div className="modal-footer">
      {token ? <button className="btn btn-primary" type="button" onClick={onClose}>Done</button> : <>
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={onClose}>Cancel</button>
        <button className="btn btn-primary" type="button" disabled={busy || !/^[A-Za-z0-9][-A-Za-z0-9_.]*$/.test(env)} onClick={create}>{busy ? "Creating…" : "Create install line"}</button>
      </>}
    </div>
  </Dialog>;
}

/** The Cluster list's "A new cluster…": no cluster name has a "+". */
const NEW_CLUSTER = "+new";

/** initialKind: Setup opens it for one kind and hides the choice; onCreated: Setup carries on with the new project (and its key). */
export function AddProjectDialog({ api, workspace, workspaces, onSaved, onClose, controlPlane, initialKind, initialRuns, onCreated, clusterNamespaces = {} }: {
  api: ObservabilityApi; workspace: ObsRegisteredWorkspace; workspaces: ObsRegisteredWorkspace[];
  onSaved: (registry: ObsRegistry) => void; onClose: () => void; controlPlane: boolean;
  initialKind?: ObsProjectKind; initialRuns?: AgentRuns; onCreated?: (created: { project: ObsProject; key?: string }) => void;
  /** Per cluster that reports: its namespaces, what a cluster project can cover. */
  clusterNamespaces?: Record<string, ObsReportedNamespace[]>;
}) {
  const [kind, setKind] = useState<ObsProjectKind>(initialKind ?? "agent");
  const [runs, setRuns] = useState<AgentRuns>(initialRuns ?? "kubernetes");
  const hostOs: HostOs | undefined = kind === "agent" && runs !== "kubernetes" ? runs : undefined;
  const onHosts = !!hostOs;
  const [env, setEnv] = useState("production");
  const [name, setName] = useState("");
  const [cluster, setCluster] = useState("");
  const [covers, setCovers] = useState<"whole" | "some">("whole");
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const allProjects = workspaces.flatMap((w) => w.projects);
  const clusterName = cluster.trim();
  const knownClusters = [...new Set([...Object.keys(clusterNamespaces), ...allProjects.filter((p) => p.kind === "agent").map((p) => p.cluster)])].sort();
  // A cluster not in the list is typed: one the agent is about to be installed on.
  const [newCluster, setNewCluster] = useState(knownClusters.length === 0 || (!!initialRuns && initialRuns !== "kubernetes"));
  // The cluster's own project (what no other project covers) exists already: a new one covers some namespaces.
  const restProject = allProjects.find((p) => p.kind === "agent" && p.cluster === clusterName && p.project === clusterName);
  const someNamespaces = (!onHosts && covers === "some") || !!restProject;
  // Agents already run where the cluster reports or has a project: nothing to install, the new project only splits it.
  const clusterRuns = !!clusterName && (clusterName in clusterNamespaces || allProjects.some((p) => p.kind === "agent" && p.cluster === clusterName));
  const draft: ObsProject = { id: 0, workspace_id: workspace.id, kind: "agent", name, cluster: clusterName, project: agentProjectId(name, clusterName, someNamespaces), created_by: "", created_at: "" };
  const [install, setInstall] = useState(true);
  const [validity, setValidity] = useState(VALIDITY_DAYS[0]);
  const [features, setFeatures] = useState(DEFAULT_FEATURES);
  const [sites, setSites] = useState("");
  // A web or mobile app's data: its own project (0) or joined to one of the workspace's cluster projects.
  const app: AppKind | undefined = kind === "web" || kind === "mobile" ? kind : undefined;
  const clusters = app ? joinableClusters(workspace.projects, app, workspace.id) : [];
  const [home, setHome] = useState(0);
  const joinTo = clusters.find((c) => c.id === home);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [created, setCreated] = useState<Created | null>(null);
  const pair = joinTo ? workspaceKey(joinTo) : kind === "agent" ? (clusterName && draft.project ? workspaceKey(draft) : "") : projectPair(kind, name);
  const taken = joinTo ? undefined : workspaces.flatMap((w) => w.projects).find((p) => workspaceKey(p) === pair);

  /** Joins the app to a cluster project: a web app's sites are added there, and a key for the app made if it has none. */
  async function join(target: ObsProject, app: AppKind) {
    const registry = app === "web" ? await api.setProjectOrigins(target.id, [...(target.origins ?? []), ...originsOf(sites)]) : await api.registry();
    onSaved(registry);
    let key: string | undefined;
    if (controlPlane && !liveKeys(target, app).length) {
      const withKey = await api.createAppKey(target.id, 0, app);
      onSaved(withKey);
      key = withKey.key;
    }
    const project = registry.workspaces.flatMap((w) => w.projects).find((p) => p.id === target.id) ?? target;
    setCreated({ project, key, joined: true });
    onCreated?.({ project, key });
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError("");
    if (joinTo && app) {
      try {
        await join(joinTo, app);
      } catch (err) {
        setError((err as Error).message);
      } finally {
        setBusy(false);
      }
      return;
    }
    try {
      const registry = await api.createProject({
        workspace_id: workspace.id, kind, name: name.trim(), cluster: clusterName,
        project: kind === "agent" ? draft.project : undefined,
        namespaces: kind === "agent" && someNamespaces && !onHosts ? [...picked].sort() : undefined,
        origins: kind === "web" ? originsOf(sites) : undefined,
        platform: hostOs,
      });
      onSaved(registry);
      const project = registry.workspaces.flatMap((w) => w.projects).find((p) => workspaceKey(p) === pair);
      if (!project) throw new Error("The application was saved but is not in the list. Reload the page.");
      let command: string | undefined;
      let key: string | undefined;
      let hosts: Created["hosts"];
      if (controlPlane && onHosts && install) {
        const result = await api.createEnrollToken(project.cluster, validity, "hosts");
        hosts = { token: result.token, env, os: hostOs! };
      } else if (controlPlane && kind === "agent" && install && !clusterRuns) {
        const result = await api.createEnrollToken(project.cluster, validity);
        // The agent's own project is the cluster's: what no project covers goes there.
        command = agentInstallCommand(project.cluster, result.token, features, project.cluster);
      }
      if (controlPlane && hasKeys(kind)) {
        const withKey = await api.createAppKey(project.id, 0);
        onSaved(withKey);
        key = withKey.key;
      }
      setCreated({ project, command, key, hosts });
      onCreated?.({ project, key });
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return <Dialog label={`Add an application to ${workspace.name}`} onClose={() => { if (!busy) onClose(); }}>
    <div className="modal-header">
      <h3>Add an application to {workspace.name}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={onClose}><Icon name="close" /></button>
    </div>
    {created ? <div className="modal-body">
      {created.joined
        ? <p role="status">The {kind === "mobile" ? "mobile" : "web"} app now reports to <strong>{created.project.name}</strong> (<code>{workspaceKey(created.project)}</code>), next to its services.</p>
        : <p role="status"><strong>{created.project.name}</strong> is in {workspace.name}. The teams of this workspace can open it now.</p>}
      {created.joined
        ? <>
          {created.key ? <KeyReveal project={{ name: created.project.name, kind: app ?? "web" }} appKey={created.key} />
            : <p>It uses the cluster's existing {kind === "mobile" ? "mobile" : "web RUM"} key: give the developers that one ({kind === "mobile" ? "Mobile app" : "Web RUM"} on the application makes a new one if it is lost).</p>}
          <p>{onCreated ? "Its setup steps are filled in behind this dialog." : kind === "mobile" ? "The developers follow the Mobile steps in Manage Observability › Setup." : "The developers follow the Web RUM steps in Manage Observability › Setup. Give each frontend its own app name so they can be told apart."}</p>
        </>
        : created.hosts
        ? <HostInstallCommands api={api} os={created.hosts.os} group={created.project.cluster} token={created.hosts.token} project={created.project.project} env={created.hosts.env} />
        : created.command
        ? <CommandBlock cluster={created.project.cluster} command={created.command} />
        : created.project.kind === "azure"
        ? <p>Nothing to install. Check its App Services and other Azure resources in <a className="obs-link" href={setupLink("azure", created.project)}>Setup › Azure</a>; this application shows only its Azure page.</p>
        : created.project.kind === "agent"
          ? (created.project.namespaces ?? []).length
            ? <p>Nothing to install: the agents already on <code>{created.project.cluster}</code> send what is new from {created.project.namespaces!.join(", ")} to this application within about a minute. What was sent before stays where it was.</p>
            : <p>Its data shows as soon as an agent on cluster <code>{created.project.cluster}</code> reports.</p>
          : <>
            {created.key && <KeyReveal project={created.project} appKey={created.key} />}
            <p>{onCreated ? "Its setup steps are filled in with this key behind this dialog." : `The app's developers follow its setup steps in Manage Observability › Setup, with this key.`}</p>
          </>}
      <div className="modal-footer">
        <a className="btn btn-secondary" href={pageLink(created.project)}>Open the application</a>
        <button className="btn btn-primary" type="button" onClick={onClose}>Done</button>
      </div>
    </div>
    : <form onSubmit={save}>
      <div className="modal-body obs-registry-form">
        {error && <div className="notice error">{error}</div>}
        {!initialKind && <fieldset className="obs-registry-kinds">
          <legend>What is it?</legend>
          {CHOICES.map((c) => <label key={c.runs ?? c.kind}>
            <input type="radio" name="project-kind" checked={kind === c.kind && (c.kind !== "agent" || runs === c.runs)}
              onChange={() => {
                const next = c.runs ?? "kubernetes";
                if (c.kind === "agent" && next !== runs) { setCluster(""); setPicked(new Set()); setNewCluster(next !== "kubernetes" || knownClusters.length === 0); }
                setKind(c.kind); setRuns(next);
              }} />
            <span><strong>{c.label}</strong><small>{c.hint}</small></span>
          </label>)}
        </fieldset>}
        {!joinTo && <label>Name<input value={name} onChange={(event) => setName(event.target.value)} maxLength={120} required placeholder={hostOs === "windows" ? "DemoShop IIS" : hostOs === "linux" ? "DemoShop VMs" : kind === "agent" ? "DemoShop dev" : kind === "mobile" ? "DemoShop Android" : "DemoShop web"} /></label>}
        {onHosts && <>
          <label>Host group<input value={cluster} onChange={(event) => setCluster(event.target.value.trim().toLowerCase())} pattern="[a-z0-9]([\-a-z0-9]*[a-z0-9])?" maxLength={63} required placeholder={hostOs === "windows" ? "demo-shop-iis" : "demo-shop-vm"} />
            <small>Lowercase letters, digits and hyphens. The hosts report under it as a cluster does; one group can hold any number of hosts.</small></label>
          <label>Environment<input value={env} onChange={(event) => setEnv(event.target.value.trim())} pattern="[A-Za-z0-9][\-A-Za-z0-9_.]*" required placeholder="production" /></label>
          {controlPlane && <label className="obs-registry-check"><input type="checkbox" checked={install} onChange={(event) => setInstall(event.target.checked)} />
            <span>Create the install line for {hostOs === "windows" ? "these servers" : "these VMs"}<small>Leave it off when the agent already runs on them.</small></span></label>}
          {controlPlane && install && <label>Certificate validity<select value={validity} onChange={(event) => setValidity(Number(event.target.value))}>
            {VALIDITY_DAYS.map((days) => <option key={days} value={days}>{days} days</option>)}
          </select><small>Each host renews its certificate by itself, 30 days before it expires.</small></label>}
        </>}
        {kind === "agent" && !onHosts && <>
          {knownClusters.length > 0 && <label>Cluster<select value={newCluster ? NEW_CLUSTER : cluster} required
            onChange={(event) => { const v = event.target.value; setNewCluster(v === NEW_CLUSTER); setCluster(v === NEW_CLUSTER ? "" : v); setPicked(new Set()); }}>
            <option value="" disabled>Choose a cluster</option>
            {knownClusters.map((c) => <option key={c} value={c}>{c}</option>)}
            <option value={NEW_CLUSTER}>A new cluster…</option>
          </select><small>{newCluster ? "Type its name below; the install command is made for it." : "A cluster whose agents already report."}</small></label>}
          {newCluster && <label>{knownClusters.length ? "New cluster's name" : "Cluster"}<input value={cluster} onChange={(event) => { setCluster(event.target.value); setPicked(new Set()); }} pattern="[a-z0-9]([\-a-z0-9]*[a-z0-9])?" maxLength={63} required placeholder="demo-shop-dev" autoFocus={knownClusters.length > 0} />
            <small>Lowercase letters, digits and hyphens: the name the agent reports as.</small></label>}
          {clusterName && <fieldset className="obs-registry-kinds">
            <legend>What does this application cover?</legend>
            <label>
              <input type="radio" name="project-covers" checked={!someNamespaces} disabled={!!restProject} onChange={() => setCovers("whole")} />
              <span><strong>The whole cluster</strong><small>{restProject ? <>Taken: {restProject.name} already gets what this cluster sends and no other application takes.</> : "Every namespace this cluster sends, except those another application of it takes."}</small></span>
            </label>
            <label>
              <input type="radio" name="project-covers" checked={someNamespaces} onChange={() => setCovers("some")} />
              <span><strong>Only some namespaces</strong><small>Tick them below. One namespace belongs to one application.</small></span>
            </label>
          </fieldset>}
          {clusterName && someNamespaces && <NamespacePicker cluster={clusterName} choices={namespaceChoices(draft, allProjects, clusterNamespaces[clusterName])} picked={picked} onChange={setPicked} disabled={busy} />}
          {clusterRuns && <p className="muted">The agent already runs on {clusterName}: nothing to install.</p>}
          {controlPlane && !clusterRuns && <label className="obs-registry-check"><input type="checkbox" checked={install} onChange={(event) => setInstall(event.target.checked)} />
            <span>Create the install command for this cluster<small>Leave it off when the agent is already installed there.</small></span></label>}
          {controlPlane && install && !clusterRuns && <>
            <label>Certificate validity<select value={validity} onChange={(event) => setValidity(Number(event.target.value))}>
              {VALIDITY_DAYS.map((days) => <option key={days} value={days}>{days} days</option>)}
            </select><small>The agent renews its certificate by itself, 30 days before it expires, for this long each time.</small></label>
            <AgentFeatures value={features} onChange={setFeatures} />
          </>}
        </>}
        {kind === "web" && <label>Sites<textarea rows={3} value={sites} onChange={(event) => setSites(event.target.value)} placeholder={"https://shop.example.com\nhttps://shop-dev.example.com"} />
          <small>One address per line: browser data is accepted only from these. You can change them later.</small></label>}
        {hasKeys(kind) && <p className="muted">{joinTo && app ? (liveKeys(joinTo, app).length ? `The cluster's existing ${app === "web" ? "web RUM" : "mobile"} key is used.` : `An app key is made for the cluster's ${app === "web" ? "web RUM" : "mobile app"} and shown once.`) : "An app key is created with the application and shown once."}</p>}
        <p className="muted">{kind === "agent" ? "Its data shows as" : "Reports as"} <code>{pair || "…"}</code>{taken && <> — already an application{workspace.projects.some((p) => p.id === taken.id) ? " here" : " in another workspace"}: choose another name</>}</p>
      </div>
      <div className="modal-footer">
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={onClose}>Cancel</button>
        {joinTo && kind === "web" && !originsOf(sites).length && <p className="muted">Add the site's address: the cluster accepts browser RUM only from its sites.</p>}
        {kind === "agent" && !onHosts && someNamespaces && !picked.size && clusterName && <p className="muted">Tick at least one namespace.</p>}
        <button className="btn btn-primary" type="submit" disabled={busy || !pair || !!taken || (!!joinTo && kind === "web" && !originsOf(sites).length) || (kind === "agent" && !onHosts && someNamespaces && !picked.size)}>{busy ? "Adding…" : joinTo ? `Add to ${joinTo.name}` : "Add application"}</button>
      </div>
    </form>}
  </Dialog>;
}

const NS_LABEL = "artemis.example.com/project";

/** Namespaces of a cluster to tick: the ones another project of the cluster
 * holds, or whose own label names a project, are shown but locked. */
function NamespacePicker({ choices, picked, onChange, disabled, cluster }: {
  choices: readonly NamespaceChoice[]; picked: ReadonlySet<string>; onChange: (next: Set<string>) => void; disabled?: boolean; cluster: string;
}) {
  const [filter, setFilter] = useState("");
  const [typed, setTyped] = useState("");
  const [note, setNote] = useState("");
  const rows = [...choices, ...[...picked].filter((n) => !choices.some((c) => c.name === n)).map((name): NamespaceChoice => ({ name, pods: 0, state: "free" }))]
    .sort((a, b) => a.name.localeCompare(b.name))
    .filter((c) => !filter.trim() || c.name.includes(filter.trim().toLowerCase()));
  const toggle = (name: string, on: boolean) => { const next = new Set(picked); if (on) next.add(name); else next.delete(name); onChange(next); };
  const add = () => {
    const name = typed.trim().toLowerCase();
    if (!/^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/.test(name)) { setNote(`${typed.trim()} is not a namespace name.`); return; }
    const row = choices.find((c) => c.name === name);
    if (row && (row.state === "other" || row.state === "label")) { setNote(`${name} is already in ${row.owner}.`); return; }
    setNote("");
    toggle(name, true);
    setTyped("");
  };
  return <div className="obs-ns-picker">
    {choices.length > 8 && <div className="agent-ns-tools">
      <input type="search" aria-label="Filter namespaces" placeholder="Filter namespaces" value={filter} onChange={(event) => setFilter(event.target.value)} />
      <span className="muted">{picked.size} ticked</span>
    </div>}
    {rows.length ? <ul className="agent-ns-list" aria-label={`Namespaces of ${cluster}`}>
      {rows.map((c) => {
        const locked = c.state === "other" || c.state === "label";
        return <li key={c.name} className={locked ? "is-system" : undefined}>
          <label><input type="checkbox" disabled={locked || disabled} checked={!locked && picked.has(c.name)} onChange={(event) => toggle(c.name, event.target.checked)} />{c.name}</label>
          <span className="muted">{c.pods ? `${c.pods} pod${c.pods === 1 ? "" : "s"}` : "not seen yet"}</span>
          <small className="muted">{locked ? `In ${c.owner}` : ""}</small>
        </li>;
      })}
    </ul> : <p className="muted">{choices.length ? "No namespace matches." : `The agents on ${cluster || "this cluster"} have not reported their namespaces yet: type them below.`}</p>}
    {note && <p className="notice error" role="alert">{note}</p>}
    <div className="agent-ns-add">
      <input aria-label="Add a namespace by name" placeholder="Add a namespace by name" value={typed} onChange={(event) => setTyped(event.target.value)}
        onKeyDown={(event) => { if (event.key === "Enter") { event.preventDefault(); add(); } }} maxLength={63} disabled={disabled} />
      <button className="btn btn-secondary" type="button" disabled={disabled || !typed.trim()} onClick={add}>Add</button>
    </div>
  </div>;
}

/** A project's namespaces in a line: the first few, the rest behind "and N more". */
function NamespaceLine({ list }: { list: NamespaceOwner[] }) {
  if (!list.length) return <span className="muted">No namespace yet</span>;
  const name = (n: NamespaceOwner) => <span key={n.name} title={n.pods ? `${n.pods} pod${n.pods === 1 ? "" : "s"}` : "Not seen by the agents yet"}>
    {n.name}{n.by === "label" && <small> (label)</small>}</span>;
  const join = (items: NamespaceOwner[]) => items.flatMap((n, i) => i ? [", ", name(n)] : [name(n)]);
  const FEW = 4;
  if (list.length <= FEW) return <span className="obs-ns-line">{join(list)}</span>;
  return <details className="obs-ns-line">
    <summary>{join(list.slice(0, FEW))} <span className="obs-ns-more">and {list.length - FEW} more</span></summary>
    <span>{join(list.slice(FEW))}</span>
  </details>;
}

/** Cluster › project › namespaces: where each namespace's data goes. */
function ClusterProjectsCard({ projects, seen, policies, busy, onEdit }: {
  projects: readonly ObsProject[]; seen: Record<string, ObsReportedNamespace[]>;
  /** What each cluster sends; a cluster without one is taken to send every namespace. */
  policies: Record<string, ObsNamespacePolicy>;
  busy: boolean; onEdit: (project: ObsProject) => void;
}) {
  const tree = clusterProjectTree(projects, seen).filter((c) => c.projects.length > 1 || c.projects.some((p) => (p.project.namespaces ?? []).length > 0) || c.unregistered.length > 0);
  const pods = (list: NamespaceOwner[]) => list.reduce((sum, n) => sum + n.pods, 0);
  const counts = (list: NamespaceOwner[]) => `${list.length} namespace${list.length === 1 ? "" : "s"} · ${pods(list).toLocaleString("en-GB")} pods`;
  return <div className="agent-install-card">
    <h3>Clusters and their applications</h3>
    <p>A cluster can hold several applications, each taking some of the namespaces the cluster sends; what no other application takes goes to the cluster's own application. Edit an application to move namespaces or choose what is sent.</p>
    {!tree.length ? <p className="muted">Every cluster is one application now. To split one, add an application on the same cluster and tick the namespaces it covers.</p>
      : tree.map((c) => {
        const policy = policies[c.cluster];
        const sent = (n: NamespaceOwner) => !policy || isSent(policy, n.name, false);
        // A namespace the cluster does not send has no data in any project: listed apart.
        const unsent = [...c.projects.filter((p) => p.project.project === c.cluster).flatMap((p) => p.namespaces), ...c.unassigned].filter((n) => !sent(n)).sort((a, b) => a.name.localeCompare(b.name));
        return <section key={c.cluster} className="obs-cluster-tree" aria-label={`Cluster ${c.cluster}`}>
        <h4><Icon name="grid" />{c.cluster}<small className="muted">{c.projects.length} project{c.projects.length === 1 ? "" : "s"}</small></h4>
        <ul className="obs-cluster-projects">
          {c.projects.map(({ project, namespaces }) => {
            const own = namespaces.filter(sent);
            const off = project.project === c.cluster ? 0 : namespaces.length - own.length;
            return <li key={project.id}>
              <div className="obs-cluster-project-head">
                <strong>{project.name}</strong>
                {project.project !== project.name && <code>{project.project}</code>}
              </div>
              <span className="muted obs-cluster-project-count">{counts(own)}{off > 0 && <span className="obs-ns-off"> · {off} not sent</span>}</span>
              <button className="btn btn-secondary obs-btn-sm" type="button" disabled={busy} onClick={() => onEdit(project)}>Edit</button>
              <NamespaceLine list={own} />
            </li>;
          })}
          {c.unassigned.filter(sent).length > 0 && <li>
            <div className="obs-cluster-project-head"><strong>In no application</strong><code>{c.cluster}/{c.cluster}</code></div>
            <span className="muted obs-cluster-project-count">{counts(c.unassigned.filter(sent))}</span><span />
            <NamespaceLine list={c.unassigned.filter(sent)} />
          </li>}
          {unsent.length > 0 && <li className="is-off">
            <div className="obs-cluster-project-head"><strong>Not sent</strong><span className="muted">no data from these; tick Send in Edit to collect them</span></div>
            <span className="muted obs-cluster-project-count">{counts(unsent)}</span><span />
            <NamespaceLine list={unsent} />
          </li>}
          {c.unregistered.length > 0 && <li>
            <div className="obs-cluster-project-head"><strong>Labelled for an application no workspace holds</strong></div>
            <span className="muted obs-cluster-project-count">{counts(c.unregistered)}</span><span />
            <span className="obs-ns-line">{c.unregistered.map((n, i) => <span key={n.name}>{i ? ", " : ""}{n.name} → {n.project}</span>)}</span>
          </li>}
        </ul>
      </section>;
      })}
    {tree.length > 0 && <p className="muted obs-ns-gitops">Managing namespaces in Git? Label a namespace <code>{NS_LABEL}: &lt;project id&gt;</code> instead; the label wins over what is chosen here.</p>}
  </div>;
}

/** Name and workspace of a web or mobile app project (a cluster project is edited with its cluster's namespaces). */
function MoveProjectDialog({ api, project, workspaces, onSaved, onClose }: {
  api: ObservabilityApi; project: ObsProject; workspaces: ObsRegisteredWorkspace[];
  onSaved: (registry: ObsRegistry) => void; onClose: () => void;
}) {
  const [name, setName] = useState(project.name);
  const [target, setTarget] = useState(project.workspace_id);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const from = workspaces.find((w) => w.id === project.workspace_id);
  const to = workspaces.find((w) => w.id === target);
  const gain = to && from && to.id !== from.id ? to.teams.map((t) => t.team_id).filter((t) => !from.teams.some((f) => f.team_id === t)) : [];
  const lose = to && from && to.id !== from.id ? from.teams.map((t) => t.team_id).filter((t) => !to.teams.some((f) => f.team_id === t)) : [];

  async function save(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setError("");
    try {
      onSaved(await api.updateProject(project.id, target, name.trim()));
      onClose();
    } catch (err) {
      setError((err as Error).message);
      setBusy(false);
    }
  }

  return <Dialog label={`Edit ${project.name}`} onClose={() => { if (!busy) onClose(); }}>
    <div className="modal-header">
      <h3>Edit {project.name}</h3>
      <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={onClose}><Icon name="close" /></button>
    </div>
    <form onSubmit={save}>
      <div className="modal-body obs-registry-form">
        {error && <div className="notice error">{error}</div>}
        <label>Name<input value={name} onChange={(event) => setName(event.target.value)} maxLength={120} required /></label>
        <label>Workspace<select value={target} onChange={(event) => setTarget(Number(event.target.value))}>
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select></label>
        {(gain.length > 0 || lose.length > 0) && <div className="notice" role="status">
          Moving changes who can open it.{gain.length > 0 && <> Gains access: {gain.join(", ")}.</>}{lose.length > 0 && <> Loses access: {lose.join(", ")}.</>}
        </div>}
      </div>
      <div className="modal-footer">
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={onClose}>Cancel</button>
        <button className="btn btn-primary" type="submit" disabled={busy || !name.trim()}>Save</button>
      </div>
    </form>
  </Dialog>;
}

function UnassignedRow({ pair, workspaces, busy, onAdd }: { pair: ObsWorkspace; workspaces: ObsRegisteredWorkspace[]; busy: boolean; onAdd: (workspaceId: number) => void }) {
  // The workspace whose name the data's project names (demo-shopv2-fe-testdrive → DemoShop), else
  // none chosen: the first workspace (Authenticator) sent Setup to an unrelated project.
  const [target, setTarget] = useState(() => guessWorkspace(pair.project, workspaces));
  // Browser or app data (cluster "web" / "mobile", no pods or hosts) is not a cluster: adding it as one
  // would make a cluster project with no agent. It belongs to a web or mobile app project.
  const app = !pair.pods && !pair.hosts && (pair.cluster === "web" || pair.cluster === "mobile") ? pair.cluster : null;
  return <tr>
    <td><code>{pair.project}</code> · <code>{pair.cluster}</code></td>
    <td>{app ? (app === "web" ? "Browser data (web RUM)" : "Mobile app data") : `${pair.pods} pods · ${pair.services} services · ${pair.hosts} hosts`}</td>
    <td className="obs-registry-actions">
      {app ? workspaces.length ? <>
        <select aria-label={`Workspace for ${workspaceKey(pair)}`} value={target} onChange={(event) => setTarget(Number(event.target.value))}>
          {!target && <option value={0}>Choose a workspace</option>}
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select>
        {/* The link names the chosen workspace: without it Setup opened the first one ("… has no web app yet"). */}
        {target ? <a className="obs-link" href={`?tab=setup&item=${app === "web" ? "web-rum" : "mobile"}&workspace=${target}`}>Add it as a {app === "web" ? "web app" : "mobile app"} in Setup</a>
          : <span className="muted">Choose its workspace to add it in Setup</span>}
      </> : <span className="muted">Create a workspace first</span> : workspaces.length ? <>
        <select aria-label={`Workspace for ${workspaceKey(pair)}`} value={target} onChange={(event) => setTarget(Number(event.target.value))}>
          {!target && <option value={0}>Choose a workspace</option>}
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select>
        <button className="btn btn-secondary" type="button" disabled={busy || !target} onClick={() => onAdd(target)}>Add</button>
      </> : <span className="muted">Create a workspace first</span>}
    </td>
  </tr>;
}

export function ObservabilityWorkspacesAdmin({ api = observabilityApi, controlPlane = true, accessNote, after, projectActions, teamName = (id) => id }: { api?: ObservabilityApi;
  /** Extra buttons placed first on a project's row (Manage permissions). */
  projectActions?: (project: ObsProject, workspace: ObsRegisteredWorkspace) => ReactNode;
  /** False where agents, install commands and app keys are managed on another instance (ARTEMIS_OBSERVABILITY_CONTROL_PLANE=false). */
  controlPlane?: boolean;
  /** Where teams are given workspaces, when not Team access below. */
  accessNote?: string;
  /** Drawn below the workspaces with the same registry, so a section beside them never reads a stale copy. */
  after?: (registry: ObsRegistry, onChange: (next: ObsRegistry) => void) => ReactNode;
  /** A team id as people know it (team ids are numbers). */
  teamName?: (id: string) => string }) {
  const [registry, setRegistry] = useState<ObsRegistry | null>(null);
  const [reporting, setReporting] = useState<Set<string>>(new Set());
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [newName, setNewName] = useState("");
  const [adding, setAdding] = useState<ObsRegisteredWorkspace | null>(null);
  const [editing, setEditing] = useState<ObsProject | null>(null);
  const [installFor, setInstallFor] = useState<ObsProject | null>(null);
  // The edited cluster project's controller record (what the cluster sends); undefined while it loads.
  const [editAgent, setEditAgent] = useState<ObsAgentCluster | null | undefined>(undefined);
  useEffect(() => {
    setEditAgent(undefined);
    if (editing?.kind !== "agent") return;
    if (!controlPlane) { setEditAgent(null); return; }
    api.agentClusters().then((r) => setEditAgent(r.clusters.find((c) => c.cluster === editing.cluster) ?? null), () => setEditAgent(null));
  }, [api, controlPlane, editing]);
  const [renaming, setRenaming] = useState<{ id: number; name: string } | null>(null);
  const [removing, setRemoving] = useState<ObsProject | null>(null);
  const [keysFor, setKeysFor] = useState<{ id: number; app?: AppKind } | null>(null);
  // The workspace just made: scrolled to and marked for a moment.
  const [fresh, setFresh] = useState<number | null>(null);
  const [created, setCreated] = useState("");
  const nameInput = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (fresh === null) return;
    document.getElementById(`obs-workspace-${fresh}`)?.scrollIntoView({ behavior: "smooth", block: "center" });
    const timer = window.setTimeout(() => setFresh(null), 4000);
    return () => window.clearTimeout(timer);
  }, [fresh]);

  // What each cluster sends (Clusters tab); only with the control plane.
  const [policies, setPolicies] = useState<Record<string, ObsNamespacePolicy>>({});
  useEffect(() => {
    if (!controlPlane) return;
    api.agentClusters().then((r) => setPolicies(Object.fromEntries(r.clusters.map((c) => [c.cluster, policyOf(c)]))), () => undefined);
  }, [api, controlPlane, registry]);
  const load = useCallback(async () => {
    const [reg, list] = await Promise.all([api.registry(), api.workspaces().catch(() => null)]);
    setRegistry(reg);
    if (list) setReporting(new Set(list.workspaces.filter((w) => w.reporting).map(workspaceKey)));
  }, [api]);
  useEffect(() => { load().catch((err: Error) => setError(err.message)); }, [load]);

  async function run(action: () => Promise<ObsRegistry>) {
    setBusy(true);
    setError("");
    try {
      const next = await action();
      setRegistry(next);
      return next;
    } catch (err) {
      setError((err as Error).message);
      return null;
    } finally {
      setBusy(false);
    }
  }

  async function create(event: FormEvent) {
    event.preventDefault();
    const name = newName.trim();
    setCreated("");
    if (!name || registry?.workspaces.some((w) => w.name.toLowerCase() === name.toLowerCase())) { nameInput.current?.focus(); return; }
    const next = await run(() => api.createWorkspace(name));
    if (!next) return;
    setNewName("");
    // The answer is the whole registry: find the new one to open its first project.
    const made = next.workspaces.find((w) => w.name === name);
    setCreated(`Workspace ${name} created.${made ? " Add its first application: a cluster, a mobile app or a web app." : ""}`);
    if (made) { setFresh(made.id); setAdding(made); }
  }

  if (!registry) return error ? <div className="notice error">{error}</div> : <Skeleton lines={5} />;
  const { workspaces, unassigned } = registry;
  const allProjects = workspaces.flatMap((w) => w.projects);
  const keysProject = allProjects.find((p) => p.id === keysFor?.id);
  const clusterNamespaces = registry.cluster_namespaces ?? {};
  // What each cluster project covers, labels included.
  const covered = new Map(clusterProjectTree(allProjects, clusterNamespaces).flatMap((c) => c.projects.map((p) => [p.project.id, p.namespaces] as const)));
  const typed = newName.trim().toLowerCase();
  const nameTaken = !!typed && workspaces.some((w) => w.name.toLowerCase() === typed);
  const hub = allProjects.some((p) => hasKeys(p.kind) || takesWebRum(p) || takesMobile(p)) ? hubAppsLine(registry.hub_apps) : null;

  return <section className="obs-registry" aria-label="Workspaces">
    {error && <div className="notice error">{error}</div>}
    <div className="agent-install-card">
      <h2>Workspaces</h2>
      <p>A workspace groups the applications one team or product looks at: its clusters, its mobile apps and its web apps. {accessNote ?? <>Teams are given a workspace in <a href={withBase("/users")}>Users &amp; Teams</a>, and see every application in it.</>}</p>
      <form className="agent-install-form-row" onSubmit={create}>
        <input ref={nameInput} aria-label="New workspace name" value={newName} onChange={(event) => { setNewName(event.target.value); setCreated(""); }} maxLength={120} placeholder="Workspace name, e.g. DemoShop" aria-invalid={nameTaken} aria-describedby="obs-new-workspace-hint" />
        <button className="btn btn-primary" type="submit" disabled={busy || !typed || nameTaken} title={!typed ? "Type a workspace name first" : undefined}>{busy && typed ? <><span className="obs-spinner" aria-hidden="true" />Creating…</> : <><Icon name="plus" />New workspace</>}</button>
      </form>
      {!typed && !created && <p id="obs-new-workspace-hint" className="obs-registry-hint"><Icon name="alert" />Type a workspace name first; New workspace turns on once it has one.</p>}
      {nameTaken && <p className="notice error" role="alert">A workspace named {newName.trim()} already exists.</p>}
      {created && <p className="notice" role="status">{created}</p>}
    </div>

    {!controlPlane && <div className="notice" role="note">This instance only reads: install commands, app keys and sites are made on the control-plane instance, and applications here only group what already reports.</div>}
    {controlPlane && hub && <div className={`notice obs-registry-hub is-${hub.tone}`} role="status">{hub.text}</div>}
    {!workspaces.length && <p className="muted">No workspace yet.</p>}
    {workspaces.map((w) => <article key={w.id} id={`obs-workspace-${w.id}`} className={`agent-install-card obs-registry-workspace${fresh === w.id ? " is-new" : ""}`}>
      <header className="obs-registry-head">
        <div>
          <h3>{w.name}</h3>
          <small className="muted">{w.teams.length ? `Open to ${w.teams.map((t) => teamName(t.team_id)).join(", ")}` : "No team yet: only administrators see it"}</small>
        </div>
        <div className="obs-registry-actions">
          <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRenaming({ id: w.id, name: w.name })}><Icon name="edit" />Rename</button>
          {!w.projects.length && <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => void run(() => api.deleteWorkspace(w.id))}><Icon name="trash" />Delete</button>}
          <button className="btn btn-primary" type="button" disabled={busy} onClick={() => setAdding(w)}><Icon name="plus" />Add application</button>
        </div>
      </header>
      {!w.projects.length ? <p className="muted">No application yet.</p> : <div className="table-wrap"><table className="obs-registry-table">
        <thead><tr><th>Application</th><th>Kind</th><th>Reports as</th><th>Data</th><th aria-label="Actions" /></tr></thead>
        <tbody>{w.projects.map((p) => <tr key={p.id}>
          <td><a href={pageLink(p)}>{p.name}</a></td>
          <td>{projectKindLabel(p)}</td>
          <td><code>{workspaceKey(p)}</code>
            {p.kind === "agent" && !isHostProject(p) && <small className="muted obs-ns-count">{coversText(p, covered.get(p.id) ?? [], (ns) => !policies[p.cluster] || isSent(policies[p.cluster]!, ns, false))}</small>}</td>
          <td>{p.kind === "azure" ? <span className="muted">Setup › Azure</span> : reporting.has(workspaceKey(p)) ? <span className="agent-install-state is-installed">Reporting</span> : <span className="agent-install-state is-waiting">No data yet</span>}
            {controlPlane && (hasKeys(p.kind) || takesWebRum(p) || takesMobile(p)) && !liveKeys(p).length &&
              <> <span className="agent-install-state is-bad">No key</span></>}
            {p.kind === "agent" && takesWebRum(p) && <> <span className="agent-install-state is-installed">+ web RUM</span></>}
            {p.kind === "agent" && takesMobile(p) && <> <span className="agent-install-state is-installed">+ mobile app</span></>}</td>
          <td className="obs-registry-actions">
            {projectActions?.(p, w)}
            {controlPlane && isHostProject(p) && <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setInstallFor(p)}>Install line</button>}
            {p.kind === "azure" && <a className="btn btn-secondary" href={setupLink("azure", p)}>Azure resources</a>}
            {controlPlane && p.kind !== "azure" && (p.kind === "agent"
              ? (["web", "mobile"] as const).map((app) => <button key={app} className="btn btn-secondary" type="button" disabled={busy} onClick={() => setKeysFor({ id: p.id, app })}>{APP_TITLE[app]}</button>)
              : <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setKeysFor({ id: p.id })}>{keysLabel(p)}</button>)}
            <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setEditing(p)}>Edit</button>
            <button className="btn btn-danger" type="button" disabled={busy} onClick={() => setRemoving(p)} title="Take it out of this workspace; nothing is uninstalled">Remove</button>
          </td>
        </tr>)}</tbody>
      </table></div>}
    </article>)}

    {allProjects.some((p) => p.kind === "agent" && !isHostProject(p)) && <ClusterProjectsCard projects={allProjects.filter((p) => !isHostProject(p))} seen={clusterNamespaces} policies={policies} busy={busy} onEdit={setEditing} />}

    {unassigned.length > 0 && <div className="agent-install-card">
      <h3>Reporting, in no workspace</h3>
      <p>These send data but belong to no application, so only administrators see them. Add each to a workspace to open it to that workspace's teams.</p>
      <div className="table-wrap"><table>
        <thead><tr><th>Application · cluster</th><th>Sends</th><th aria-label="Actions" /></tr></thead>
        <tbody>{unassigned.map((pair) => <UnassignedRow key={workspaceKey(pair)} pair={pair} workspaces={workspaces} busy={busy}
          onAdd={(workspaceId) => void run(() => api.createProject({ workspace_id: workspaceId, kind: "agent", name: pair.project, cluster: pair.cluster, project: pair.project }))} />)}</tbody>
      </table></div>
    </div>}

    {adding && <AddProjectDialog api={api} workspace={adding} workspaces={workspaces} controlPlane={controlPlane} clusterNamespaces={clusterNamespaces} onSaved={setRegistry} onClose={() => { setAdding(null); void load().catch(() => undefined); }} />}
    {keysProject && <KeysDialog api={api} project={keysProject} app={keysFor?.app} vitals={registry?.vitals ?? []} clusters={allProjects} onSaved={setRegistry} onClose={() => setKeysFor(null)} />}
    {installFor && <HostInstallDialog api={api} project={installFor} onClose={() => setInstallFor(null)} />}
    {editing && (editing.kind !== "agent" || isHostProject(editing)) && <MoveProjectDialog api={api} project={editing} workspaces={workspaces} onSaved={setRegistry} onClose={() => setEditing(null)} />}
    {editing && editing.kind === "agent" && !isHostProject(editing) && editAgent !== undefined && <ClusterNamespacesDialog api={api} cluster={editing.cluster} project={editing} agentCluster={editAgent ?? undefined}
      workspaces={workspaces} seen={clusterNamespaces[editing.cluster] ?? editAgent?.seen_namespaces ?? []} onSaved={setRegistry} onClose={() => setEditing(null)} />}
    {renaming && <Dialog label="Rename workspace" onClose={() => { if (!busy) setRenaming(null); }}>
      <div className="modal-header">
        <h3>Rename workspace</h3>
        <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={() => setRenaming(null)}><Icon name="close" /></button>
      </div>
      <form onSubmit={(event) => { event.preventDefault(); void run(() => api.renameWorkspace(renaming.id, renaming.name.trim())).then((ok) => { if (ok) setRenaming(null); }); }}>
        <div className="modal-body obs-registry-form"><label>Name<input value={renaming.name} onChange={(event) => setRenaming({ ...renaming, name: event.target.value })} maxLength={120} required /></label></div>
        <div className="modal-footer">
          <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRenaming(null)}>Cancel</button>
          <button className="btn btn-primary" type="submit" disabled={busy || !renaming.name.trim()}>Save</button>
        </div>
      </form>
    </Dialog>}
    {removing && <Dialog label={`Remove ${removing.name}`} onClose={() => { if (!busy) setRemoving(null); }}>
      <div className="modal-header">
        <h3>Remove {removing.name} from its workspace?</h3>
        <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={() => setRemoving(null)}><Icon name="close" /></button>
      </div>
      <div className="modal-body">
        <p>Teams of this workspace stop seeing it. Its data is kept, and while it still reports it is listed under "Reporting, in no workspace" for administrators.</p>
        <p>Nothing is uninstalled: to pause or remove a cluster's agents use the Clusters tab.</p>
      </div>
      <div className="modal-footer">
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRemoving(null)}>Cancel</button>
        <button className="btn btn-danger" type="button" disabled={busy} onClick={() => void run(() => api.deleteProject(removing.id)).then((ok) => { if (ok) setRemoving(null); })}>Remove</button>
      </div>
    </Dialog>}
    {after?.(registry, setRegistry)}
  </section>;
}

/** The workspace a project name points at: the longest workspace name (letters only) inside it; 0 when none does. */
export function guessWorkspace(project: string, workspaces: ReadonlyArray<{ id: number; name: string }>): number {
  const flat = (v: string) => v.toLowerCase().replace(/[^a-z0-9]/g, "");
  const p = flat(project);
  const hits = workspaces.filter((w) => flat(w.name).length >= 3 && p.includes(flat(w.name)));
  return hits.sort((a, b) => flat(b.name).length - flat(a.name).length)[0]?.id ?? 0;
}
