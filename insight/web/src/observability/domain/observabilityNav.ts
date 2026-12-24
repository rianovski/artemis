import type { ObsHealthIssue } from "../api/observability.ts";

export type Tab = "home" | "overview" | "map" | "traces" | "errors" | "profiling" | "deployments" | "slos" | "hosts" | "processes" | "workloads" | "logs" | "rum" | "synthetics" | "databases" | "queues" | "security" | "network" | "kubernetes" | "events" | "watchdog" | "catalog" | "explorer" | "dashboards" | "rum-explorer" | "mobile" | "scorecards" | "usm" | "notebooks" | "hostmap" | "containermap" | "metrics-summary" | "db-queries" | "azure" | "monitors" | "siem" | "siem-path" | "siem-rules" | "instrument" | "incidents";

export type NavGroup = { label: string; tabs: ReadonlyArray<readonly [Tab, string]> };

export const TAB_GROUPS: ReadonlyArray<NavGroup> = [
  { label: "Home", tabs: [["home", "What needs attention"]] },
  { label: "APM", tabs: [["overview", "Service Directory"], ["map", "Service Topology"], ["traces", "Traces"], ["errors", "Error Inbox"], ["profiling", "Profiling"], ["deployments", "Deployments"], ["slos", "SLO"]] },
  { label: "Infrastructure", tabs: [["hosts", "Hosts"], ["processes", "Processes"], ["workloads", "Containers"], ["kubernetes", "Kubernetes"], ["network", "Network"]] },
  { label: "Monitors", tabs: [["monitors", "Monitors"], ["incidents", "Incidents"]] },
  { label: "Events", tabs: [["events", "Events"]] },
  { label: "Logs", tabs: [["logs", "Explorer"]] },
  { label: "Metrics", tabs: [["explorer", "Metric Explorer"], ["metrics-summary", "Metric Inventory"], ["dashboards", "Dashboards"], ["notebooks", "Notebooks"]] },
  { label: "User Experience", tabs: [["rum", "Web Apps"], ["mobile", "Mobile Apps"], ["synthetics", "Uptime Checks"]] },
  { label: "Security", tabs: [["security", "Security"], ["siem", "Signals"], ["siem-rules", "Detection rules"]] },
  { label: "Integrations", tabs: [["databases", "Database"], ["queues", "Queue"], ["azure", "Azure"]] },
];

/** A menu item that owns several views: the key is the item's main view. Every member keeps its own id in the address. */
export const SUB_TABS: Partial<Record<Tab, ReadonlyArray<readonly [Tab, string]>>> = {
  overview: [["overview", "Performance"], ["catalog", "Ownership"], ["scorecards", "Readiness"], ["usm", "Discovered Services"]],
  hosts: [["hosts", "List"], ["hostmap", "Grid"]],
  workloads: [["workloads", "List"], ["containermap", "Grid"]],
  events: [["events", "Stream"], ["watchdog", "Anomaly Radar"]],
  rum: [["rum", "Summary"], ["rum-explorer", "Explorer"]],
  siem: [["siem", "List"], ["siem-path", "Attack path"]],
  databases: [["databases", "Instances"], ["db-queries", "Query Metrics"]],
};

/** Views that open by address, search or a link, but have no menu row. */
export const HIDDEN_VIEWS: Partial<Record<Tab, { group: string; label: string }>> = {
  instrument: { group: "APM", label: "Add Tracing" },
};

/** Names ⌘K shows for sub-views whose tab label ("Map") says too little on its own. */
export const SEARCH_NAMES: Partial<Record<Tab, string>> = { hostmap: "Host Grid", containermap: "Container Grid", "rum-explorer": "Web Explorer" };

export const navTab = (tab: Tab): Tab => (Object.keys(SUB_TABS) as Tab[]).find((item) => SUB_TABS[item]!.some(([id]) => id === tab)) ?? tab;

export const ALL_TABS = new Set<string>([
  ...TAB_GROUPS.flatMap((g) => g.tabs.map(([id]) => id)),
  ...Object.values(SUB_TABS).flatMap((tabs) => tabs!.map(([id]) => id)),
  ...Object.keys(HIDDEN_VIEWS),
]);

/** The group a view belongs to, whether it is a menu row, a sub-tab or hidden. */
export function groupOfView(groups: ReadonlyArray<NavGroup>, view: string): NavGroup | undefined {
  const item = navTab(view as Tab);
  const hidden = HIDDEN_VIEWS[view as Tab];
  return groups.find((g) => (hidden ? g.label === hidden.group : g.tabs.some(([id]) => id === item)));
}

export interface GroupBadge { count: number; tone: "bad" | "warn" }

/** Critical and warning issues per group: Home counts all of them, any other group the issues with a signal pointing at one of its views, each issue once. */
export function issueBadges(groups: ReadonlyArray<NavGroup>, issues: ReadonlyArray<Pick<ObsHealthIssue, "severity" | "signals">> | null | undefined): Map<string, GroupBadge> {
  const badges = new Map<string, GroupBadge>();
  if (!issues) return badges;
  const add = (label: string, severity: string) => {
    const badge = badges.get(label) ?? { count: 0, tone: "warn" as const };
    badge.count += 1;
    if (severity === "critical") badge.tone = "bad";
    badges.set(label, badge);
  };
  for (const issue of issues) {
    if (issue.severity !== "critical" && issue.severity !== "warning") continue;
    add("Home", issue.severity);
    const seen = new Set<string>();
    for (const signal of issue.signals) {
      const label = groupOfView(groups, signal.view)?.label;
      if (label && label !== "Home" && !seen.has(label)) { seen.add(label); add(label, issue.severity); }
    }
  }
  return badges;
}

/** Critical and warning issues per menu view (a sub-view counts as its view), each issue once per view its signals point at: the counts on a group's view tabs, so a category's badge says which of its views holds the issues. */
export function viewIssueBadges(issues: ReadonlyArray<Pick<ObsHealthIssue, "severity" | "signals">> | null | undefined): Map<Tab, GroupBadge> {
  const badges = new Map<Tab, GroupBadge>();
  if (!issues) return badges;
  for (const issue of issues) {
    if (issue.severity !== "critical" && issue.severity !== "warning") continue;
    const seen = new Set<Tab>();
    for (const signal of issue.signals) {
      if (!ALL_TABS.has(signal.view)) continue;
      const view = navTab(signal.view as Tab);
      if (view === "home" || seen.has(view)) continue;
      seen.add(view);
      const badge = badges.get(view) ?? { count: 0, tone: "warn" as const };
      badge.count += 1;
      if (issue.severity === "critical") badge.tone = "bad";
      badges.set(view, badge);
    }
  }
  return badges;
}

export const issuesText = (count: number) => `${count} ${count === 1 ? "issue" : "issues"}`;

/** Where a view sits in its menu group: its item's place, with a sub-view just after its parent. */
function viewPlace(groups: ReadonlyArray<NavGroup>, view: string): { group: string; at: number } | null {
  const group = groupOfView(groups, view);
  if (!group) return null;
  const item = navTab(view as Tab);
  const at = group.tabs.findIndex(([id]) => id === item);
  if (at < 0) return null;
  const subs = SUB_TABS[item] ?? [];
  const sub = Math.max(0, subs.findIndex(([id]) => id === view));
  return { group: group.label, at: at + sub / (subs.length + 1) };
}

/**
 * Which way the page moves when one view opens after another: 1 to a view
 * further along the same tab row (it comes in from the right), -1 back, 0
 * for a jump to another group or the same view (it rises in place).
 */
export function viewDirection(groups: ReadonlyArray<NavGroup>, from: string, to: string): -1 | 0 | 1 {
  const a = viewPlace(groups, from), b = viewPlace(groups, to);
  if (!a || !b || a.group !== b.group || a.at === b.at) return 0;
  return b.at > a.at ? 1 : -1;
}
