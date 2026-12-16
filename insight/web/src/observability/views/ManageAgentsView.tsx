// Administration › Manage Observability: workspaces and their projects, and
// every cluster's Artemis Sensors in one place. Clusters pauses, resumes, updates or removes a cluster's agents and
// chooses the namespaces they send data from, and lists install tokens; Hosts
// does the same for groups of VMs and Windows Servers (phase 18); APM turns zero-code tracing on per namespace (a
// controller in the cluster asks once a minute and does it); Health is how the
// agents themselves are doing; Hub is the central store they send to. A new
// cluster is added from Setup › Kubernetes cluster (or Workspaces › Add project),
// which makes its install command. Setup is the first tab: every way to send data.
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { observabilityApi, type ObsAgent, type ObsAgentAction, type ObsAgentCluster, type ObsAgentClusters, type ObsWorkspace, type ObservabilityApi } from "../api/observability.ts";
import { agentClusterStatus, withReportingClusters, type AgentClusterStatus, type ListedAgentCluster } from "../domain/observabilityAgents.ts";
import { applyState, policyOf, policySummary, unmonitored } from "../domain/observabilityNamespaces.ts";
import { InstallTokens } from "./AgentInstallView.tsx";
import { ObservabilityWorkspacesAdmin } from "./ObservabilityWorkspacesAdmin.tsx";
import { ClusterNamespacesDialog } from "./ClusterNamespacesDialog.tsx";
import { AgentsTab } from "./ObservabilityAgents.tsx";
import { HubTab } from "./ObservabilityHub.tsx";
import { ApmTab } from "./ManageApmTab.tsx";
import { HostApmPanel } from "./ManageHostApm.tsx";
import { SetupTab } from "./ManageSetupTab.tsx";
import { HostsTab } from "./ManageHostsTab.tsx";
import { APM_PLATFORMS, apmByPlatform, apmPlatformFor, apmProjectOptions, apmScope, apmWorkspaceOptions, inApmScope, type ApmPlatform, type ApmScopeChoice } from "../domain/observabilityHosts.ts";
import { LiveBadge, ObsLiveContext, useChangeHighlight, useLiveInterval, useLiveRefresh, useNow } from "./observabilityLive.tsx";
import "../styles/observability.css";
import "../styles/agent-install.css";

type Tab = "setup" | "workspaces" | "clusters" | "hosts" | "apm" | "health" | "hub";
const TABS: ReadonlyArray<readonly [Tab, string]> = [["setup", "Setup"], ["workspaces", "Workspaces"], ["clusters", "Clusters"], ["hosts", "Hosts"], ["apm", "APM"], ["health", "Health"], ["hub", "Hub"]];
/** What an instance that is not the control plane can show: agents and the hub are run from the one that is. */
const READ_ONLY_TABS: ReadonlySet<Tab> = new Set(["setup", "workspaces", "health"]);

const STATUS_CLASS: Record<AgentClusterStatus, string> = {
  Running: "is-installed", Updating: "is-waiting", Pausing: "is-waiting", Resuming: "is-waiting", Paused: "is-paused",
  Removing: "is-waiting", Removed: "is-removed", "Not reporting": "is-bad", "No controller": "",
};

function ago(iso: string | null, now: number): string {
  if (!iso) return "—";
  const seconds = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000));
  if (seconds < 90) return `${seconds}s ago`;
  if (seconds < 5400) return `${Math.round(seconds / 60)}m ago`;
  if (seconds < 172800) return `${Math.round(seconds / 3600)}h ago`;
  return `${Math.round(seconds / 86400)}d ago`;
}

function versionNote(c: ObsAgentCluster, latest: ObsAgentClusters["latest"]): string {
  if (!latest || !c.version || c.version === latest.version) return "";
  return c.auto_update || c.update_to === latest.version ? `updating to ${latest.version}` : `${latest.version} available`;
}

const rate = (bytes: number) => bytes >= 1048576 ? `${(bytes / 1048576).toFixed(1)} MiB/s` : bytes >= 1024 ? `${(bytes / 1024).toFixed(0)} KiB/s` : `${bytes.toFixed(0)} B/s`;
const sizeOf = (bytes: number) => bytes >= 1073741824 ? `${(bytes / 1073741824).toFixed(1)} GiB` : `${(bytes / 1048576).toFixed(0)} MiB`;

/** One card per reporting cluster: what its agents send, which versions run there and what needs a look. */
function ClusterSummaries({ agents, latest }: { agents: ObsAgent[]; latest: string }) {
  const clusters = new Map<string, ObsAgent[]>();
  for (const a of agents) clusters.set(a.cluster, [...(clusters.get(a.cluster) ?? []), a]);
  const cards = [...clusters.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  return <section className="agent-cluster-cards" aria-label="Cluster summaries">
    <h4>What each cluster sends</h4>
    <div className="agent-cluster-grid">{cards.map(([cluster, list]) => {
      const sending = list.reduce((sum, a) => sum + (a.export_bytes_per_second ?? 0), 0);
      const versions = [...new Set(list.map((a) => a.version).filter((v): v is string => !!v))].sort();
      const bare = (v: string) => v.replace(/^v/, "");
      const behind = latest ? list.filter((a) => a.version && bare(a.version) !== bare(latest)).length : 0;
      const failing = list.filter((a) => a.status !== "healthy").length;
      const lost = list.reduce((sum, a) => sum + a.export_failed + a.export_dropped + a.logs_dropped, 0);
      const memory = list.reduce((sum, a) => sum + (a.memory_bytes ?? 0), 0);
      const nodes = list.filter((a) => a.role === "node").length;
      return <article key={cluster} className={`agent-cluster-card${failing ? " is-bad" : ""}`}>
        <header><strong>{cluster}</strong><small className="muted">{nodes} node{nodes === 1 ? "" : "s"}{list.length > nodes ? ` + ${list.length - nodes} cluster agent` : ""}</small></header>
        <dl>
          <div><dt>Sending</dt><dd>{rate(sending)}<small className="muted"> · ≈{sizeOf(sending * 86400)}/day</small></dd></div>
          <div><dt>Versions</dt><dd>{versions.join(", ") || "—"}{behind > 0 && <small className="muted"> · {behind} behind {latest}</small>}</dd></div>
          <div><dt>Agent memory</dt><dd>{memory ? sizeOf(memory) : "—"}</dd></div>
          <div><dt>Health</dt><dd>{failing ? `${failing} need${failing === 1 ? "s" : ""} a look` : "All agents OK"}{lost > 0 && <small className="muted"> · {lost.toLocaleString("en-GB")} batches lost</small>}</dd></div>
        </dl>
      </article>;
    })}</div>
  </section>;
}

const APPLY_NOTE = { default: "", applied: "", waiting: "Waiting for the cluster to apply it", unsupported: "Applies once the agent is updated" } as const;

function NamespacesCell({ c, busy, onEdit }: { c: ObsAgentCluster; busy: boolean; onEdit: () => void }) {
  const policy = policyOf(c);
  const note = APPLY_NOTE[applyState(c)];
  const left = unmonitored(policy, c.seen_namespaces ?? []);
  return <div className="agent-ns-cell">
    <button type="button" className="btn btn-secondary obs-btn-sm" disabled={busy} onClick={onEdit} aria-label={`Choose namespaces of ${c.cluster}`}>{policySummary(policy)}</button>
    {note && <small className="muted obs-block">{note}</small>}
    {left.length > 0 && <small className="muted obs-block" title={left.join(", ")}>{left.length} new namespace{left.length === 1 ? "" : "s"} not sent</small>}
  </div>;
}

function ClustersTab({ api, data, agents, error, onAction, onSaved, onAdd, busy }: {
  api: ObservabilityApi; data: ObsAgentClusters | null; agents: ObsAgent[]; error: string; busy: boolean; onAdd: () => void;
  onAction: (cluster: string, action: ObsAgentAction) => void;
  /** After a cluster's namespaces (what is sent, which project) are saved. */
  onSaved: () => void;
}) {
  const [removing, setRemoving] = useState<ObsAgentCluster | null>(null);
  const [choosing, setChoosing] = useState<ObsAgentCluster | null>(null);
  const [showRemoved, setShowRemoved] = useState(false);
  // Last report counts up every second between reads.
  const now = useNow(1000);
  if (error && !data) return <div className="notice error">{error}</div>;
  if (!data) return <Skeleton lines={4} />;
  const all = withReportingClusters(data.clusters, agents);
  const removedCount = all.filter((c) => c.desired_state === "removed").length;
  const rows = showRemoved ? all : all.filter((c) => c.desired_state !== "removed");
  return <div className="agent-install-card agent-install-history">
    <div className="agent-clusters-head">
      <div>
        <h3>Clusters</h3>
        <p>Each cluster's controller asks for its instructions every {data.poll_seconds} seconds, so a change takes effect within a minute or two. Paused agents stop collecting and sending; nothing is uninstalled.</p>
      </div>
      <div className="agent-clusters-latest">
        <p>Latest agent <strong>{data.latest?.version ?? "unknown"}</strong></p>
        <button type="button" className="btn btn-primary" onClick={onAdd}><Icon name="plus" />Add a cluster</button>
      </div>
    </div>
    {!rows.length ? <p>No cluster has been installed or has reported yet. Add one to a workspace to get its install command.</p> :
    <div className="table-wrap"><table>
      <thead><tr><th>Cluster</th><th>Status</th><th>Version</th><th>Automatic updates</th><th>Namespaces</th><th>Last report</th><th aria-label="Actions" /></tr></thead>
      <tbody>{rows.map((c: ListedAgentCluster) => {
        const status = c.discovered ? "No controller" : agentClusterStatus(c, data.poll_seconds, now);
        const removed = c.desired_state === "removed";
        const note = removed ? "" : versionNote(c, data.latest);
        // Also with automatic updates on: they wait for the next release check,
        // Update now does not.
        const canUpdate = !removed && !!data.latest && !!c.version && c.version !== data.latest.version && c.update_to !== data.latest.version;
        return <tr key={c.cluster}>
          <td className="agent-install-cluster">{c.cluster}</td>
          <td>
            <span className={`agent-install-state ${STATUS_CLASS[status]}`}>{/* Restarts on every report, so a running agent visibly beats. */}<i key={c.last_seen_at ?? ""} className="agent-install-beat" aria-hidden="true" />{status}</span>
            {c.discovered ? <small className="muted obs-block">Reporting, but installed without an install token. Upgrade its chart to 0.13.0 or later to manage it here.</small>
              : status === "No controller" && <small className="muted obs-block">Installed before remote control, or never reported. Remove still cuts it off at the hub; pausing and updating need the agent upgraded.</small>}
            {c.message && !removed && <small className="muted obs-block">{c.message.replace(/https?:\/\/\S+/g, "the hub")}</small>}
          </td>
          <td>{c.version || "—"}{note && <small className="muted obs-block">{note}</small>}</td>
          <td>{removed || c.discovered ? "—" : <label className="agent-clusters-auto">
            <input type="checkbox" checked={c.auto_update} disabled={busy} onChange={(event) => onAction(c.cluster, event.target.checked ? "auto-update-on" : "auto-update-off")} />
            <span>{c.auto_update ? "On" : "Off"}</span>
          </label>}</td>
          <td>{removed || c.discovered ? "—" : <NamespacesCell c={c} busy={busy} onEdit={() => setChoosing(c)} />}</td>
          <td data-no-flash>{ago(c.last_seen_at, now)}</td>
          <td className="agent-install-actions">{!removed && !c.discovered && <div className="agent-clusters-actions">
            {status !== "No controller" && canUpdate && <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(c.cluster, "update")}>Update now</button>}
            {status === "No controller" ? null : c.desired_state === "paused"
              ? <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(c.cluster, "resume")}>Resume</button>
              : <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => onAction(c.cluster, "pause")}>Pause</button>}
            <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRemoving(c)}>Remove</button>
          </div>}</td>
        </tr>;
      })}</tbody>
    </table></div>}
    {agents.length > 0 && <ClusterSummaries agents={agents} latest={data.latest?.version ?? ""} />}
    {removedCount > 0 && <button type="button" className="btn btn-secondary agent-clusters-toggle" onClick={() => setShowRemoved((v) => !v)}>
      {showRemoved ? "Hide removed clusters" : `Show removed clusters (${removedCount})`}
    </button>}
    {choosing && <ClusterNamespacesDialog api={api} cluster={choosing.cluster} agentCluster={choosing} onSaved={onSaved} onClose={() => setChoosing(null)} />}
    {removing && <Dialog label={`Remove ${removing.cluster}`} onClose={() => { if (!busy) setRemoving(null); }}>
      <div className="modal-header">
        <h3>Remove the agents from {removing.cluster}?</h3>
        <button type="button" className="modal-close-btn" aria-label="Close" disabled={busy} onClick={() => setRemoving(null)}><Icon name="close" /></button>
      </div>
      <div className="modal-body">
        <p>The agents uninstall themselves from the cluster within a minute or two, and the hub refuses the cluster's certificate from now on, so nothing more arrives even from an agent that cannot uninstall itself.</p>
        <p>Data already collected stays. This cannot be undone: installing again needs a new token.</p>
      </div>
      <div className="modal-footer">
        <button className="btn btn-secondary" type="button" disabled={busy} onClick={() => setRemoving(null)}>Cancel</button>
        <button className="btn btn-danger" type="button" disabled={busy} onClick={() => { onAction(removing.cluster, "remove"); setRemoving(null); }}>Remove agents</button>
      </div>
    </Dialog>}
  </div>;
}

/** APM split by where the applications run (Kubernetes clusters, Linux VMs, Windows Servers), narrowed to a workspace or project (?apm=&apm_ws=&apm_project=). */
function ApmPlatforms({ api, clusters, tick, onChanged }: { api: ObservabilityApi; clusters: ObsAgentCluster[]; tick: number; onChanged: () => void }) {
  const query = () => (typeof window === "undefined" ? new URLSearchParams() : new URLSearchParams(window.location.search));
  const [asked, setAsked] = useState<string | null>(() => query().get("apm"));
  const [choice, setChoice] = useState<ApmScopeChoice>(() => ({ workspace: Number(query().get("apm_ws")) || 0, project: Number(query().get("apm_project")) || 0 }));
  const [entries, setEntries] = useState<ObsWorkspace[]>([]);
  useEffect(() => { api.workspaces().then((ws) => setEntries(ws.workspaces), () => undefined); }, [api, tick]);
  const scope = apmScope(entries, choice);
  const groups = apmByPlatform(clusters.filter((c) => inApmScope(scope, c.cluster)));
  const platform = apmPlatformFor(asked, groups);
  const workspaces = apmWorkspaceOptions(entries);
  const projects = apmProjectOptions(entries, choice.workspace, platform);
  function remember(params: Record<string, string>) {
    const url = new URL(window.location.href);
    for (const [k, v] of Object.entries(params)) { if (v && v !== "0") url.searchParams.set(k, v); else url.searchParams.delete(k); }
    window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}`);
  }
  function choose(next: ApmPlatform) {
    setAsked(next);
    // A project belongs to one platform.
    setChoice((c) => ({ ...c, project: 0 }));
    remember({ apm: next, apm_project: "" });
  }
  function scopeTo(next: ApmScopeChoice) {
    setChoice(next);
    remember({ apm_ws: String(next.workspace), apm_project: String(next.project) });
  }
  return <div className="manage-obs-stack">
    <div className="agent-apm-scope">
      <div className="obs-subtabs" role="tablist" aria-label="APM platform">{APM_PLATFORMS.map(([value, label]) =>
        <button key={value} type="button" role="tab" aria-selected={platform === value} className={platform === value ? "active" : ""} onClick={() => choose(value)}>
          {label} <small className="muted">{groups[value].length}</small>
        </button>)}
      </div>
      {workspaces.length > 0 && <label>Workspace
        <select value={choice.workspace} onChange={(e) => scopeTo({ workspace: Number(e.target.value), project: 0 })}>
          <option value={0}>All workspaces</option>
          {workspaces.map((w) => <option key={w.id} value={w.id}>{w.name}</option>)}
        </select>
      </label>}
      {workspaces.length > 0 && <label>Project
        <select value={choice.project} onChange={(e) => scopeTo({ ...choice, project: Number(e.target.value) })} disabled={!projects.length}>
          <option value={0}>{projects.length ? "All projects" : "No project here"}</option>
          {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
      </label>}
    </div>
    {platform === "kubernetes" && (groups.kubernetes.length || !scope
      ? <ApmTab api={api} clusters={groups.kubernetes} tick={tick} scope={scope} />
      : <div className="agent-install-card"><p className="muted">No Kubernetes cluster in this workspace or project.</p></div>)}
    {platform !== "kubernetes" && <div className="agent-install-card">
      <h3>{platform === "windows" ? "Windows Servers" : "Linux VMs"}</h3>
      {groups[platform].length
        ? <HostApmPanel api={api} groups={groups[platform]} onChanged={onChanged} />
        : <p className="muted">{scope ? `No ${platform === "windows" ? "Windows Server" : "Linux VM"} group in this workspace or project.` : `No running ${platform === "windows" ? "Windows Server" : "Linux VM"} group yet. Add one from Setup.`}</p>}
    </div>}
  </div>;
}

function initialTab(): Tab {
  if (typeof window === "undefined") return "clusters";
  const tab = new URLSearchParams(window.location.search).get("tab");
  if (tab === "workspaces" || tab === "clusters" || tab === "hosts" || tab === "apm" || tab === "health" || tab === "hub") return tab;
  // Setup is where data sources are added (the old Install tab included).
  return "setup";
}

/**
 * controlPlane: this app serves agents and the hub (Artemis Insight only once
 * ARTEMIS_OBSERVABILITY_CONTROL_PLANE is on); without it only Workspaces and
 * Health are offered. workspaces replaces the Workspaces tab's body.
 */
export function ManageAgentsView({ api = observabilityApi, controlPlane = true, workspaces }: { api?: ObservabilityApi; controlPlane?: boolean; workspaces?: ReactNode }) {
  const tabs = controlPlane ? TABS : TABS.filter(([value]) => READ_ONLY_TABS.has(value));
  const [chosen, setTab] = useState<Tab>(initialTab);
  const tab: Tab = tabs.some(([value]) => value === chosen) ? chosen : tabs[0]![0];
  const [data, setData] = useState<ObsAgentClusters | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [agents, setAgents] = useState<ObsAgent[]>([]);
  // Follows the controllers while the page is open, every 10 seconds unless paused.
  const [paused, setPaused] = useState(false);
  const [liveMs, setLiveMs] = useLiveInterval();
  const { tick, refreshNow, tracker, status: liveStatus } = useLiveRefresh(liveMs, !paused);
  const root = useRef<HTMLElement>(null);
  useChangeHighlight(root);
  const refresh = useCallback(() => {
    tracker.begin();
    if (!controlPlane) { tracker.end(true); return Promise.resolve(); }
    return Promise.all([
      api.agentClusters().then((next) => { setData(next); setError(""); tracker.end(true); }, (err: Error) => { setError(err.message); tracker.end(false); }),
      // Clusters that report without an enrollment; the list works without them.
      api.agents().then((next) => setAgents(next.agents), () => undefined),
    ]).then(() => undefined);
  }, [api, tracker, controlPlane]);
  useEffect(() => { void refresh(); }, [refresh, tick]);

  function select(next: Tab) {
    setTab(next);
    const url = new URL(window.location.href);
    url.searchParams.set("tab", next);
    // Setup's own place (item, workspace) does not follow to another tab.
    if (next !== "setup") for (const k of ["item", "workspace", "ws"]) url.searchParams.delete(k);
    if (next !== "apm") for (const k of ["apm", "apm_ws", "apm_project"]) url.searchParams.delete(k);
    window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}`);
  }

  function act(cluster: string, action: ObsAgentAction) {
    setBusy(true);
    api.agentClusterAction(cluster, action).then(refresh, (err: Error) => setError(err.message)).finally(() => setBusy(false));
  }

  return <ObsLiveContext.Provider value={tracker}><section ref={root} className="panel aira-native observability agent-install manage-agents" aria-label="Manage Observability">
    <div className="manage-agents-bar">
      <div className="tabs aira-tabs" role="tablist" aria-label="Manage Observability">{tabs.map(([value, label]) =>
        <button key={value} type="button" role="tab" aria-selected={tab === value} className={`tab ${tab === value ? "active" : ""}`} onClick={() => select(value)}>{label}</button>)}
      </div>
      <LiveBadge status={liveStatus} onRefresh={refreshNow} onToggle={() => setPaused((v) => !v)} onInterval={setLiveMs} />
    </div>
    {error && data && <div className="notice error">{error}</div>}
    {tab === "setup" && <SetupTab api={api} tick={tick} controlPlane={controlPlane} onTab={select} />}
    {tab === "workspaces" && (workspaces ?? <ObservabilityWorkspacesAdmin api={api} />)}
    {tab === "clusters" && <>
      <ClustersTab api={api} data={data} agents={agents} error={error} busy={busy} onAction={act} onSaved={() => { void refresh(); }} onAdd={() => select("setup")} />
      <InstallTokens api={api} tick={tick} />
    </>}
    {tab === "hosts" && <HostsTab api={api} data={data} error={error} busy={busy} onAction={act} onChanged={() => { void refresh(); }} />}
    {tab === "apm" && <ApmPlatforms api={api} clusters={data?.clusters ?? []} tick={tick} onChanged={() => { void refresh(); }} />}
    {tab === "health" && <AgentsTab api={api} range="1h" tick={tick} />}
    {tab === "hub" && <HubTab api={api} tick={tick} />}
  </section></ObsLiveContext.Provider>;
}
