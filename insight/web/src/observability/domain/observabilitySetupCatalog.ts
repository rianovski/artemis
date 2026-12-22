// Manage Observability › Setup: every way to send data to Artemis, grouped,
// with what one workspace already has. docs/observability/OBSERVABILITY_SETUP_PLAN.md
import { withBase } from "../../app/basePath.ts";
import type { ObsAgentApm, ObsAgentCluster, ObsProject, ObsProjectKind, ObsRegisteredWorkspace } from "../api/observability.ts";
import { apmRows, apmStatus as apmRowStatus } from "./observabilityApm.ts";
import { appKeyState, appKeysOf, isHostProject, takesMobile, takesWebRum, workspaceKey } from "./observabilityWorkspaces.ts";

export type SetupItemId = "kubernetes" | "hosts" | "apm-auto" | "apm-sdk" | "line-of-code" | "web-rum" | "mobile" | "databases" | "uptime" | "azure";

export interface SetupItem {
  id: SetupItemId;
  group: string;
  label: string;
  hint: string;
  /** The project kind it adds, when it adds one. */
  kind?: ObsProjectKind;
}

export const SETUP_ITEMS: readonly SetupItem[] = [
  { id: "kubernetes", group: "Infrastructure", label: "Kubernetes cluster", hint: "The Artemis Sensor: metrics, logs, Kubernetes state, network, eBPF traces, profiles.", kind: "agent" },
  { id: "hosts", group: "Infrastructure", label: "VMs and Windows Servers", hint: "Linux VMs (Docker or not) and Windows Servers with IIS: host metrics, logs, IIS, services, vulnerabilities." },
  { id: "apm-auto", group: "Traces", label: "Auto-instrumentation", hint: "OpenTelemetry injected per namespace, no image change." },
  { id: "apm-sdk", group: "Traces", label: "Tracing by hand", hint: "Add OpenTelemetry to a service: steps for 11 languages, from Node.js and Java to Go and PHP." },
  { id: "line-of-code", group: "Traces", label: "Line of code", hint: "Error frames open at the commit that ran." },
  { id: "web-rum", group: "Digital experience", label: "Web RUM", hint: "Sessions, Web Vitals, JavaScript errors and requests from users' browsers.", kind: "web" },
  { id: "mobile", group: "Digital experience", label: "Mobile app", hint: "Android, iOS and React Native: crashes, slow screens, replay.", kind: "mobile" },
  { id: "databases", group: "Databases", label: "Database monitoring", hint: "PostgreSQL, MySQL and SQL Server: queries, plans, waits." },
  { id: "uptime", group: "Uptime", label: "Uptime checks", hint: "Gatus probes from PDC and DRC, or a Gatus the team already runs." },
  { id: "azure", group: "Cloud", label: "Azure", hint: "App Services, VMs, AKS, databases and more: check the ones this workspace owns, read every minute." },
];

export const SETUP_GROUPS: readonly string[] = [...new Set(SETUP_ITEMS.map((i) => i.group))];

export const isSetupItem = (value: string | null | undefined): value is SetupItemId => SETUP_ITEMS.some((i) => i.id === value);

export type SetupTone = "ok" | "warn" | "none" | "info";
export interface SetupStatus { tone: SetupTone; text: string }

const hasLiveKey = (p: ObsProject, app: "web" | "mobile") => appKeysOf(p, app).some((k) => { const s = appKeyState(k); return s === "active" || s === "expiring"; });
const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** What a workspace has for one item; only items that add a project know it, the rest say where they are run. */
export function setupStatus(item: SetupItem, workspace: ObsRegisteredWorkspace | undefined, reporting: ReadonlySet<string>): SetupStatus {
  if (!item.kind) return { tone: "info", text: "Guide" };
  const projects = (workspace?.projects ?? []).filter((p) => item.kind === "web" ? takesWebRum(p) : item.kind === "mobile" ? takesMobile(p) : p.kind === item.kind && !isHostProject(p));
  if (!projects.length) return { tone: "none", text: "Not set up" };
  const live = projects.filter((p) => reporting.has(workspaceKey(p))).length;
  // A web project can hold several sites: count web apps, as the Setup table lists them.
  const noun = item.kind === "agent" ? "cluster" : item.kind === "web" ? "web app" : "app";
  if (item.kind !== "agent" && projects.some((p) => !hasLiveKey(p, item.kind as "web" | "mobile"))) return { tone: "warn", text: `${plural(projects.length, noun)} · one has no key` };
  if (!live) return { tone: "warn", text: `${plural(projects.length, noun)} · no data yet` };
  return { tone: "ok", text: live === projects.length ? `${plural(live, noun)} reporting` : `${live} of ${plural(projects.length, noun)} reporting` };
}

/** Auto-instrumentation across a workspace's clusters, counted as the APM tab's pills count them
 * (apmRows/apmStatus): namespaces turned on, workloads instrumented (sending traces or not checked
 * yet; traces are not read here) and workloads whose pods wait for a restart. */
export interface ApmCoverage { clusters: number; namespaces: number; instrumented: number; restart: number }
export function apmCoverage(reports: readonly ObsAgentApm[]): ApmCoverage {
  const out: ApmCoverage = { clusters: 0, namespaces: 0, instrumented: 0, restart: 0 };
  for (const r of reports) {
    if (!r.policy.namespaces.length) continue;
    out.clusters += 1;
    out.namespaces += r.policy.namespaces.length;
    for (const row of apmRows(r, r.policy.namespaces, r.policy.overrides)) {
      const state = apmRowStatus(row, null);
      if (state === "restart") out.restart += 1;
      else if (state !== "off") out.instrumented += 1;
    }
  }
  return out;
}

/** The auto-instrumentation card: what the APM reports say, or a plain pointer when they are not read here. */
export function apmStatus(coverage: ApmCoverage | null): SetupStatus {
  if (!coverage) return { tone: "info", text: "Per namespace" };
  if (!coverage.namespaces) return { tone: "none", text: "Not turned on" };
  const ns = plural(coverage.namespaces, "namespace");
  if (coverage.restart) return { tone: "warn", text: `${ns} · ${plural(coverage.restart, "workload")} to restart` };
  return coverage.instrumented
    ? { tone: "ok", text: `${ns} · ${coverage.instrumented} instrumented` }
    : { tone: "warn", text: `${ns} · nothing instrumented yet` };
}

/** The workspace's groups of VMs and Windows Servers: their hosts that checked in within `freshMs`,
 * or a plain pointer when the agent list is not read here (null). */
export function hostsStatus(clusters: readonly ObsAgentCluster[] | null, workspace?: ObsRegisteredWorkspace, now = Date.now(), freshMs = 10 * 60_000): SetupStatus {
  const groups = new Set((workspace?.projects ?? []).filter(isHostProject).map((p) => p.cluster));
  if (workspace && !groups.size) return { tone: "none", text: "Not set up" };
  if (!clusters) return { tone: "info", text: workspace ? `${plural(groups.size, "group")}` : "Linux · Windows Server" };
  const hosts = clusters.filter((c) => c.platform === "hosts" && (!workspace || groups.has(c.cluster))).flatMap((c) => c.hosts ?? []);
  if (!hosts.length && workspace) return { tone: "warn", text: `${plural(groups.size, "group")} · no host yet` };
  if (!hosts.length) return { tone: "none", text: "Not set up" };
  const live = hosts.filter((h) => h.last_seen_at && now - Date.parse(h.last_seen_at) < freshMs).length;
  if (!live) return { tone: "warn", text: `${plural(hosts.length, "host")} · none reporting` };
  return { tone: "ok", text: live === hosts.length ? `${plural(live, "host")} reporting` : `${live} of ${plural(hosts.length, "host")} reporting` };
}

/** Databases or uptime checks added for a workspace's clusters: their count, or a plain pointer
 * when the list could not be read (null). `connected`: Gatus instances connected beside the checks. */
export function addedStatus(item: "databases" | "uptime", count: number | null, connected = 0): SetupStatus {
  if (count === null) return { tone: "info", text: item === "databases" ? "PostgreSQL · MySQL · SQL Server" : "Gatus" };
  if (!count && !connected) return { tone: "none", text: "Not set up" };
  const parts = [count ? plural(count, item === "databases" ? "database" : "check") : "", connected ? `${connected} Gatus connected` : ""].filter(Boolean);
  return { tone: "ok", text: parts.join(" · ") };
}

/** Of the rows given, those that belong to one of the workspace's clusters (its agent projects). */
export function inWorkspace<T extends { cluster: string; project: string }>(rows: readonly T[], workspace: ObsRegisteredWorkspace | undefined): T[] {
  const pairs = new Set((workspace?.projects ?? []).filter((p) => p.kind === "agent").map(workspaceKey));
  return rows.filter((r) => pairs.has(workspaceKey(r)));
}

/** The workspace a deep link means: its id, or the workspace holding the project the pair names. */
export function workspaceForLink(workspaces: readonly ObsRegisteredWorkspace[], id: string | null, pair: string | null): ObsRegisteredWorkspace | undefined {
  if (id) {
    const byId = workspaces.find((w) => String(w.id) === id || w.slug === id);
    if (byId) return byId;
  }
  if (pair) return workspaces.find((w) => w.projects.some((p) => workspaceKey(p) === pair));
  return undefined;
}

/** The link an Observability page uses to send an administrator to one setup item. */
export function setupLink(item: SetupItemId, pair?: { cluster: string; project: string }, extra: Record<string, string> = {}): string {
  const params = new URLSearchParams({ tab: "setup", item, ...extra });
  if (pair) params.set("ws", workspaceKey(pair));
  return withBase(`/configuration/observability?${params.toString()}`);
}
