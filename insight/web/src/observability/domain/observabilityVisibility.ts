import { HIDDEN_VIEWS, TAB_GROUPS, groupOfView, navTab, type NavGroup, type Tab } from "./observabilityNav.ts";

/**
 * A host may show only some groups (`visible`, by label); without a list every
 * group shows. The service, endpoint, trace and pod pages open from their
 * groups, so they need no menu row of their own.
 */

/** Whether a view (a menu row, a sub-tab or a hidden view) belongs to a visible group. */
export function isViewVisible(view: string, visible: ReadonlySet<string> | undefined): boolean {
  if (!visible) return true;
  const hidden = HIDDEN_VIEWS[view as Tab];
  if (hidden) return visible.has(hidden.group);
  const group = groupOfView(TAB_GROUPS, view);
  return Boolean(group && visible.has(group.label));
}

/** The menu without hidden groups. */
export function visibleGroups(groups: ReadonlyArray<NavGroup>, visible: ReadonlySet<string> | undefined): NavGroup[] {
  return groups.filter((g) => !visible || visible.has(g.label));
}

/** Where a workspace opens: Home when it is shown, else the first visible view. */
export function startView(visible: ReadonlySet<string> | undefined): Tab {
  if (!visible || visible.has("Home")) return "home";
  return TAB_GROUPS.find((g) => visible.has(g.label))?.tabs[0][0] ?? "overview";
}

/**
 * Views a kind of project is limited to. A mobile project reports from the app only, so it shows
 * the Mobile Apps view and nothing else. A group of hosts shows what its agent sends: host metrics,
 * logs (journal and files, or Event Log and IIS), traces from instrumented apps, and uptime checks
 * of its sites, and the security signals found in its logs. Web and mobile apps are projects of their own, so a host never shows them.
 * A Windows Server's agent stops there; a Linux VM's also sends processes, Docker containers,
 * profiles, image scans, runtime threat signals and database and queue metrics. Network flows are off on
 * a VM. A Kubernetes cluster shows everything.
 */
const HOST_VIEWS: ReadonlyArray<Tab> = [
  "home", "overview", "map", "traces", "errors", "deployments", "slos", "instrument", "hosts", "monitors", "incidents", "events", "logs",
  "explorer", "metrics-summary", "dashboards", "notebooks", "synthetics", "siem", "siem-rules",
];
const LINUX_ONLY: ReadonlyArray<Tab> = ["profiling", "processes", "workloads", "security", "databases", "queues"];
const ONLY_VIEWS_FOR_KIND: Partial<Record<string, ReadonlyArray<Tab>>> = {
  mobile: ["mobile"],
  // Azure resources only (App Services, VMs, databases): no agent, no SDK.
  // App Services are its services: APM Performance and Discovered Services read them.
  // Their metrics (and every checked resource's) graph in Metrics and on dashboards.
  // Their logs and Application Insights traces are read from Log Analytics.
  azure: ["home", "overview", "traces", "logs", "explorer", "metrics-summary", "dashboards", "monitors", "incidents", "azure"],
  windows: HOST_VIEWS,
  linux: [...HOST_VIEWS, ...LINUX_ONLY],
  // A group of both, or one no host has joined yet: whatever a host can send.
  hosts: [...HOST_VIEWS, ...LINUX_ONLY],
};

/** Sub-views of a shown menu item a kind is limited to (an Azure application has no ownership or readiness data). */
const ONLY_SUB_VIEWS_FOR_KIND: Partial<Record<string, Partial<Record<Tab, ReadonlyArray<Tab>>>>> = {
  azure: { overview: ["overview", "usm"] },
};

type KindOf = { kind?: string; platform?: string; cluster: string } | null | undefined;

/** A mobile project: its kind when the list says it, else its pair (mobile/<app>). */
function kindOf(workspace: KindOf): string | undefined {
  if (!workspace) return undefined;
  if (workspace.platform && (!workspace.kind || workspace.kind === "agent")) return workspace.platform;
  return workspace.kind ?? (workspace.cluster === "mobile" ? "mobile" : undefined);
}

/** The only views this workspace shows, or undefined when its kind limits nothing. */
export function onlyViewsFor(workspace: KindOf): ReadonlySet<Tab> | undefined {
  const only = ONLY_VIEWS_FOR_KIND[kindOf(workspace) ?? ""];
  return only ? new Set(only) : undefined;
}

/** Whether a view shows in this workspace: the host's groups, then its kind's limit. */
export function isViewShown(view: string, visible: ReadonlySet<string> | undefined, workspace: KindOf): boolean {
  if (!isViewVisible(view, visible)) return false;
  const only = onlyViewsFor(workspace);
  if (!only) return true;
  const item = navTab(view as Tab);
  const subs = ONLY_SUB_VIEWS_FOR_KIND[kindOf(workspace) ?? ""]?.[item];
  return only.has(item) && (!subs || subs.includes(view as Tab));
}

/** The menu for this workspace: the host's groups, each cut to the views its kind shows; empty groups go. */
export function groupsForWorkspace(groups: ReadonlyArray<NavGroup>, visible: ReadonlySet<string> | undefined, workspace: KindOf): NavGroup[] {
  const only = onlyViewsFor(workspace);
  const base = visibleGroups(groups, visible);
  if (!only) return base;
  return base.map((g) => ({ ...g, tabs: g.tabs.filter(([id]) => only.has(id)) })).filter((g) => g.tabs.length > 0);
}

/** Where this workspace opens. */
export function startViewFor(visible: ReadonlySet<string> | undefined, workspace: KindOf): Tab {
  const only = onlyViewsFor(workspace);
  if (!only) return startView(visible);
  return groupsForWorkspace(TAB_GROUPS, visible, workspace)[0]?.tabs[0][0] ?? startView(visible);
}
