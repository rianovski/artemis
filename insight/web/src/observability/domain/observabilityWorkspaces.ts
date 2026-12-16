// Workspaces and projects (docs/OBSERVABILITY_WORKSPACES_PLAN.md). The page
// still opens one cluster/project pair at a time; these helpers group the
// list the server sends into Workspace › Project for the pickers.
import type { ObsMobileSettings, ObsProject, ObsProjectKind, ObsReportedNamespace, ObsWorkspace } from "../api/observability.ts";

export const workspaceKey = (w: { cluster: string; project: string }) => `${w.cluster}/${w.project}`;

/** The group a pair belongs to on the picker. Pairs in no project are listed
 * under one "Unassigned" group (administrators only see them). */
export const UNASSIGNED = "unassigned";

export interface WorkspaceGroup {
  key: string;
  name: string;
  projects: ObsWorkspace[];
}

export const KIND_LABEL: Record<ObsProjectKind, string> = { agent: "Cluster", mobile: "Mobile app", web: "Web app", azure: "Azure" };

/** What a project is, in the words "What is it?" uses: a Kubernetes cluster, a Linux VM or Windows Server group, an app. */
export function projectKindLabel(p: { kind: ObsProjectKind; platform?: string }): string {
  if (p.kind !== "agent") return KIND_LABEL[p.kind];
  return p.platform === "windows" ? "Windows Server" : p.platform === "linux" ? "Linux VM" : "Kubernetes cluster";
}

/** A cluster project whose agent runs on VMs or Windows Servers, not Kubernetes. */
export const isHostProject = (p: { kind: ObsProjectKind; platform?: string }) => p.kind === "agent" && !!p.platform;

/** Groups pairs by workspace, workspaces and their projects by name; Unassigned last. */
export function groupWorkspaces(list: readonly ObsWorkspace[]): WorkspaceGroup[] {
  const groups = new Map<string, WorkspaceGroup>();
  for (const w of list) {
    const key = w.registered && w.workspace_slug ? w.workspace_slug : UNASSIGNED;
    const name = key === UNASSIGNED ? "Unassigned" : w.workspace_name || key;
    const group = groups.get(key) ?? { key, name, projects: [] };
    group.projects.push(w);
    groups.set(key, group);
  }
  const sorted = [...groups.values()].sort((a, b) =>
    a.key === UNASSIGNED ? 1 : b.key === UNASSIGNED ? -1 : a.name.localeCompare(b.name));
  for (const g of sorted) g.projects.sort((a, b) => projectLabel(a).localeCompare(projectLabel(b)));
  return sorted;
}

/** How a project reads in the picker: its own name, else the label pair. */
export function projectLabel(w: ObsWorkspace): string {
  if (w.registered && w.project_name) {
    const pair = w.cluster === w.project ? w.cluster : `${w.project} · ${w.cluster}`;
    return w.kind === "agent" && w.project_name !== w.project && w.project_name !== pair ? `${w.project_name} (${pair})` : w.project_name;
  }
  return `${w.project} · ${w.cluster}`;
}

export function groupOf(groups: readonly WorkspaceGroup[], key: string): WorkspaceGroup | undefined {
  return groups.find((g) => g.projects.some((w) => workspaceKey(w) === key));
}

/** The same slug core-api makes (artemis.Slugify): a mobile or web project
 * reports as kind/slug, so the form can say where before saving. */
export function slugify(name: string): string {
  const slug = name.trim().toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  return slug.length > 63 ? slug.slice(0, 63).replace(/-+$/, "") : slug;
}

/** The pair a new project will report under, or "" when the input cannot make one. */
export function projectPair(kind: ObsProjectKind, name: string, cluster = "", project = ""): string {
  if (kind === "agent") {
    const c = cluster.trim();
    return c ? `${c}/${project.trim() || c}` : "";
  }
  const slug = slugify(name);
  return slug ? `${kind}/${slug}` : "";
}

type AppHolder = { kind: ObsProjectKind; keys?: readonly { kind?: string }[]; origins?: readonly string[]; settings?: ObsMobileSettings };

/** The keys of a project that are for one app. A web or mobile project's keys
 * are all its own; a cluster project's say which app they are for. */
export function appKeysOf<K extends { kind?: string }>(p: { kind: ObsProjectKind; keys?: readonly K[] }, app: "web" | "mobile"): K[] {
  const keys = p.keys ?? [];
  if (p.kind === app) return [...keys];
  return p.kind === "agent" ? keys.filter((k) => (k.kind ?? "web") === app) : [];
}

/** Whether a project takes browser RUM: a web project, or a cluster project
 * its frontends' RUM was joined to (it holds a web key or a site). */
export function takesWebRum(p: AppHolder): boolean {
  return p.kind === "web" || (p.kind === "agent" && (appKeysOf(p, "web").length > 0 || (p.origins ?? []).length > 0));
}

/** Whether settings carry a mobile app's own fields (all but user hashing). */
export function hasMobileSettings(s: ObsMobileSettings | undefined): boolean {
  return !!s && ((s.journeys ?? []).length > 0 || !!s.r8_project || !!s.config || Object.keys(s.vital_bands ?? {}).length > 0);
}

/** Whether a project takes a mobile app's data: a mobile project, or a
 * cluster project a mobile app was joined to (it holds a mobile key or its settings). */
export function takesMobile(p: AppHolder): boolean {
  return p.kind === "mobile" || (p.kind === "agent" && (appKeysOf(p, "mobile").length > 0 || hasMobileSettings(p.settings)));
}

/** What a project that has not sent anything yet should show first. */
export function setupViewFor(kind: ObsProjectKind | undefined): "mobile" | "rum" | "azure" | null {
  return kind === "mobile" ? "mobile" : kind === "web" ? "rum" : kind === "azure" ? "azure" : null;
}

// --- App keys (phase 3) ---

export type AppKeyState = "active" | "expiring" | "expired" | "revoked";

/** Whether the intake still takes a key: an expiry in the future is a key on its way out. */
export function appKeyState(key: { expires_at?: string; revoked_at?: string }, now = Date.now()): AppKeyState {
  if (key.revoked_at) return "revoked";
  if (!key.expires_at) return "active";
  return Date.parse(key.expires_at) > now ? "expiring" : "expired";
}

export const GRACE_CHOICES: { hours: number; label: string }[] = [
  { hours: 0, label: "Stop the current keys now" },
  { hours: 24, label: "Keep the current keys for 1 day" },
  { hours: 24 * 7, label: "Keep the current keys for 7 days" },
  { hours: 24 * 30, label: "Keep the current keys for 30 days" },
];

/** The hub reads the app list every minute; past this it is not checking in. */
const HUB_SILENT_MS = 5 * 60_000;

export interface HubAppsLine {
  tone: "ok" | "waiting" | "warning";
  text: string;
}

/** What the Workspaces tab says about the hub having the current keys. */
export function hubAppsLine(hub: { revision: string; applied_revision: string; last_seen_at: string | null } | undefined, now = Date.now()): HubAppsLine | null {
  if (!hub) return null;
  if (hub.revision && hub.revision === hub.applied_revision) return { tone: "ok", text: "The hub accepts the current app keys and sites." };
  const seen = hub.last_seen_at ? Date.parse(hub.last_seen_at) : NaN;
  if (Number.isNaN(seen) || now - seen > HUB_SILENT_MS) {
    return { tone: "warning", text: "The hub has not checked in for a while, so new keys and sites are not accepted yet." };
  }
  if (!hub.applied_revision) return { tone: "waiting", text: "The hub does not apply app keys yet: it needs the newer hub version." };
  return { tone: "waiting", text: "Saved. The hub applies new keys and sites within about a minute." };
}

// --- Projects by namespace (docs/observability/OBSERVABILITY_PROJECT_NAMESPACES_PLAN.md) ---
// A cluster may hold several cluster projects, each a set of namespaces. A
// namespace's project is its own label artemis.example.com/project, else the
// project an administrator put it in, else the cluster's default (the agent's
// project, normally the cluster name). A pod's own label still wins over all.

/** How a namespace got its project. */
export type NamespaceSource = "label" | "chosen" | "default";

export interface NamespaceOwner { name: string; pods: number; project: string; by: NamespaceSource }

export interface ClusterProjects {
  cluster: string;
  /** Each cluster project of the cluster with the namespaces that report to it. */
  projects: Array<{ project: ObsProject; namespaces: NamespaceOwner[] }>;
  /** Namespaces in no project while no project is the cluster's default: their data reports as cluster/cluster. */
  unassigned: NamespaceOwner[];
  /** Namespaces whose label names a project no workspace holds yet. */
  unregistered: NamespaceOwner[];
}

const byName = (a: { name: string }, b: { name: string }) => a.name.localeCompare(b.name);

/** Each namespace of a cluster with its project: the namespaces its agents see
 * (system ones left out) and any chosen that it does not see (yet). */
export function namespaceOwners(cluster: string, projects: readonly ObsProject[], seen: readonly ObsReportedNamespace[] = []): NamespaceOwner[] {
  const chosen = new Map<string, string>();
  for (const p of projects) if (p.kind === "agent" && p.cluster === cluster) for (const ns of p.namespaces ?? []) chosen.set(ns, p.project);
  const out = new Map<string, NamespaceOwner>();
  for (const ns of seen) {
    if (ns.system) continue;
    const label = ns.project ?? "";
    const owner = label ? { project: label, by: "label" as const } : chosen.has(ns.name) ? { project: chosen.get(ns.name)!, by: "chosen" as const } : { project: cluster, by: "default" as const };
    out.set(ns.name, { name: ns.name, pods: ns.pods, ...owner });
  }
  for (const [name, project] of chosen) if (!out.has(name)) out.set(name, { name, pods: 0, project, by: "chosen" });
  return [...out.values()].sort(byName);
}

/** Cluster › project › namespaces, for every cluster that has a cluster project. */
export function clusterProjectTree(projects: readonly ObsProject[], seen: Record<string, ObsReportedNamespace[]> = {}): ClusterProjects[] {
  const clusters = [...new Set(projects.filter((p) => p.kind === "agent").map((p) => p.cluster))].sort();
  return clusters.map((cluster) => {
    const own = projects.filter((p) => p.kind === "agent" && p.cluster === cluster).sort((a, b) => a.name.localeCompare(b.name));
    const tree: ClusterProjects = { cluster, projects: own.map((project) => ({ project, namespaces: [] })), unassigned: [], unregistered: [] };
    for (const owner of namespaceOwners(cluster, own, seen[cluster])) {
      const home = tree.projects.find((p) => p.project.project === owner.project);
      if (home) home.namespaces.push(owner);
      else if (owner.by === "default") tree.unassigned.push(owner);
      else tree.unregistered.push(owner);
    }
    return tree;
  });
}

/** One namespace in a cluster project's namespace picker. */
export interface NamespaceChoice {
  name: string;
  pods: number;
  /** "mine": in this project; "free": in none; "other": in another project
   * (`owner` names it); "label": its own label decides (`owner` is that project). */
  state: "mine" | "free" | "other" | "label";
  owner?: string;
}

/** What a cluster project's namespaces are chosen from. */
export function namespaceChoices(project: ObsProject, projects: readonly ObsProject[], seen: readonly ObsReportedNamespace[] = []): NamespaceChoice[] {
  const others = new Map<string, string>();
  for (const p of projects) if (p.kind === "agent" && p.cluster === project.cluster && p.id !== project.id) for (const ns of p.namespaces ?? []) others.set(ns, p.name);
  const mine = new Set(project.namespaces ?? []);
  const rows = new Map<string, NamespaceChoice>();
  for (const ns of seen) {
    if (ns.system) continue;
    const row: NamespaceChoice = ns.project ? { name: ns.name, pods: ns.pods, state: "label", owner: ns.project }
      : mine.has(ns.name) ? { name: ns.name, pods: ns.pods, state: "mine" }
      : others.has(ns.name) ? { name: ns.name, pods: ns.pods, state: "other", owner: others.get(ns.name) }
      : { name: ns.name, pods: ns.pods, state: "free" };
    rows.set(ns.name, row);
  }
  for (const name of mine) if (!rows.has(name)) rows.set(name, { name, pods: 0, state: "mine" });
  return [...rows.values()].sort(byName);
}

/** A cluster project's id in its data: its own name when it covers some
 * namespaces, the cluster's when it covers the whole cluster (or the rest). */
export function agentProjectId(name: string, cluster: string, someNamespaces: boolean): string {
  return someNamespaces ? slugify(name) : cluster.trim();
}

/** What a cluster project covers, in a few words: the namespaces whose data
 * reaches it (`sent` leaves out those the cluster does not send) and, for a
 * project of chosen namespaces, how many of them are not sent. */
export function coversText(project: ObsProject, namespaces: readonly NamespaceOwner[], sent: (name: string) => boolean = () => true): string {
  const own = project.project === project.cluster ? namespaces : namespaces.filter((n) => n.by !== "default");
  const shown = own.filter((n) => sent(n.name)).map((n) => n.name);
  const off = project.project === project.cluster ? 0 : own.length - shown.length;
  const list = shown.length > 3 ? `${shown.slice(0, 3).join(", ")} +${shown.length - 3}` : shown.join(", ");
  const text = shown.length ? `${shown.length} namespace${shown.length === 1 ? "" : "s"}: ${list}` : own.length ? "No namespace sent" : "No namespace yet";
  return off ? `${text} · ${off} not sent` : text;
}

/** One namespace of a cluster in its own project's Edit: which project it goes to. */
export interface NamespaceAssignment {
  name: string;
  pods: number;
  /** The cluster project it is in: 0 for the cluster's own (what no other covers). */
  projectId: number;
  /** Set when the namespace's own label decides: the project it names. */
  label?: string;
}

/** Every namespace of a cluster with the project it is in, for moving them between the cluster's projects. */
export function namespaceAssignments(cluster: string, projects: readonly ObsProject[], seen: readonly ObsReportedNamespace[] = []): NamespaceAssignment[] {
  const own = projects.filter((p) => p.kind === "agent" && p.cluster === cluster && p.project !== cluster);
  return namespaceOwners(cluster, own, seen).map((n) => n.by === "label"
    ? { name: n.name, pods: n.pods, projectId: own.find((p) => p.project === n.project)?.id ?? 0, label: n.project }
    : { name: n.name, pods: n.pods, projectId: n.by === "chosen" ? own.find((p) => p.project === n.project)?.id ?? 0 : 0 });
}

/** The saves that give each project of a cluster its new namespaces: first every
 * project keeps only what it keeps, then each takes what it gains, so a
 * namespace moved from one project to another is never in both at once. */
export function namespaceMoves(projects: readonly ObsProject[], chosen: ReadonlyMap<string, number>): { shrink: Array<{ id: number; namespaces: string[] }>; grow: Array<{ id: number; namespaces: string[] }> } {
  const after = new Map<number, string[]>();
  for (const [ns, id] of chosen) if (id) after.set(id, [...(after.get(id) ?? []), ns]);
  const shrink: Array<{ id: number; namespaces: string[] }> = [];
  const grow: Array<{ id: number; namespaces: string[] }> = [];
  for (const p of projects) {
    const before = [...(p.namespaces ?? [])].sort();
    const next = [...(after.get(p.id) ?? [])].sort();
    if (before.join(",") === next.join(",")) continue;
    const kept = before.filter((n) => next.includes(n));
    if (kept.length !== before.length) shrink.push({ id: p.id, namespaces: kept });
    if (next.length !== kept.length) grow.push({ id: p.id, namespaces: next });
  }
  return { shrink, grow };
}
