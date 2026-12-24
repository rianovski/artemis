import type { ObsOverviewAction, ObsOverviewSource, ObsOverviewTotals } from "../api/observability.ts";
import type { ObsEntity } from "./observabilityEntity.ts";

/** The Security page's tabs, Overview first. */
export const SECURITY_TABS = ["overview", "vulnerabilities", "misconfigurations", "threats", "paths", "decisions"] as const;
export type SecuritySubTab = (typeof SECURITY_TABS)[number];

/**
 * The tab an address opens: its own tab, else the tab its posture view or
 * open check lives in, so links made before the tabs still land right.
 */
export function securityTabOf(ui: { tab?: string; posture?: string; check?: string }): SecuritySubTab {
  if (ui.tab && (SECURITY_TABS as readonly string[]).includes(ui.tab)) return ui.tab as SecuritySubTab;
  if (ui.check || ui.posture === "misconfigurations" || ui.posture === "cluster") return "misconfigurations";
  if (ui.posture === "images") return "vulnerabilities";
  return "overview";
}

/** Where an Overview item is handled: a tab (and what to open there), or a signal on the Signals page. */
export type ActionGo = { tab: SecuritySubTab; posture?: "cluster"; entity?: ObsEntity } | { signal: number };

export function actionGo(a: ObsOverviewAction): ActionGo {
  switch (a.view) {
    case "signals": {
      const id = Number(a.target);
      return Number.isInteger(id) && id > 0 ? { signal: id } : { tab: "threats" };
    }
    case "vulnerabilities":
      return a.target ? { tab: "vulnerabilities", entity: { kind: "cve", id: a.target } } : { tab: "vulnerabilities" };
    case "cluster":
      return { tab: "misconfigurations", posture: "cluster" };
    case "misconfigurations":
      return { tab: "misconfigurations" };
    case "threats":
      return { tab: "threats" };
    case "decisions":
      return { tab: "decisions" };
    default:
      return { tab: "overview" };
  }
}

/** What an item's button says: where it goes. */
export const GO_LABELS: Record<ObsOverviewAction["view"], string> = {
  vulnerabilities: "Open vulnerability",
  misconfigurations: "Open checks",
  cluster: "Open cluster objects",
  threats: "Open threats",
  signals: "Open signal",
  decisions: "Open decisions",
};

const PART_LABELS: Record<string, string> = {
  vulnerabilities: "the vulnerability ranking",
  kev: "the list of known exploited vulnerabilities (CISA KEV)",
  sla: "fix windows",
  trend: "the 30-day trend",
  misconfigurations: "failed checks",
  cluster: "cluster objects",
  decisions: "decisions",
  signals: "security signals",
};

/** Says which parts the Overview could not read, so their absence is not read as "nothing to do". */
export function missingNote(parts: string[]): string {
  if (!parts.length) return "";
  const names = parts.map((p) => PART_LABELS[p] ?? p);
  const list = names.length === 1 ? names[0] : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
  return `${list[0].toUpperCase()}${list.slice(1)} could not be read right now, so the lists below leave ${names.length === 1 ? "it" : "them"} out.`;
}

const SOURCE_ORDER: Record<ObsOverviewSource["state"], number> = { stopped: 0, stale: 1, off: 2, ok: 3 };

/** The sources that need a look, worst first: a stopped scanner silently ages every figure. */
export function sourceNotices(sources: ObsOverviewSource[]): ObsOverviewSource[] {
  return sources.filter((s) => s.state !== "ok").sort((a, b) => SOURCE_ORDER[a.state] - SOURCE_ORDER[b.state]);
}

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-GB")} ${n === 1 ? one : many}`;

/** What is waiting, most urgent first, as short phrases. */
export function overviewSummary(t: ObsOverviewTotals): string[] {
  const parts: string[] = [];
  if (t.known_exploited) parts.push(`${plural(t.known_exploited, "known exploited vulnerability", "known exploited vulnerabilities")}${t.exposed_known_exploited ? ` (${t.exposed_known_exploited.toLocaleString("en-GB")} reached from outside)` : ""}`);
  if (t.open_signals) parts.push(plural(t.open_signals, "signal not closed", "signals not closed"));
  if (t.misconfig_high) parts.push(plural(t.misconfig_high, "critical or high check failed", "critical or high checks failed"));
  if (t.overdue) parts.push(`${plural(t.overdue, "finding")} past the fix window`);
  if (t.cluster_high) parts.push(plural(t.cluster_high, "high cluster object", "high cluster objects"));
  if (t.expiring_decisions) parts.push(`${plural(t.expiring_decisions, "accepted risk")} ending within 14 days`);
  return parts;
}
