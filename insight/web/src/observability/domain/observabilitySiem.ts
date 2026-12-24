// SIEM phase S0: what the Signals view computes from the signals it read.
// Facets and search run on the page (the server sends the range's signals
// whole), like the Event Explorer.

import type { ObsSiemResolution, ObsSiemRuleDraft, ObsSiemRuleRow, ObsSiemSignal, ObsSiemSignals, ObsSiemStatus } from "../api/observability.ts";

export const SEVERITY_RANK: Record<string, number> = { critical: 0, high: 1, medium: 2, low: 3 };
export const STATUS_LABELS: Record<ObsSiemStatus, string> = { open: "Open", review: "Under review", closed: "Closed" };
export const RESOLUTION_LABELS: Record<Exclude<ObsSiemResolution, "">, string> = { true_positive: "True positive", false_positive: "False positive", benign: "Benign" };

/** The chip tone a severity reads as. */
export const severityTone = (severity: string): "bad" | "warn" | "info" => (severity === "critical" || severity === "high" ? "bad" : severity === "medium" ? "warn" : "info");

/** What a status reads as on one line: "Closed · benign", "Under review". */
export function statusText(s: Pick<ObsSiemSignal, "status" | "resolution">): string {
  if (s.status !== "closed") return STATUS_LABELS[s.status];
  return s.resolution ? `Closed · ${RESOLUTION_LABELS[s.resolution].toLowerCase()}` : "Closed";
}

/** Where a signal came from, by its rule's family (the agent's runtime rules are TD-). */
export const SIGNAL_SOURCES: Record<string, string> = {
  TD: "Runtime", SE: "Correlation", SP: "Posture change", SH: "Hosts", SW: "Windows hosts", SN: "Network", SD: "Databases", SA: "Application logs", SC: "Azure", ER: "SAP", CR: "Custom rule",
};
export const signalSource = (rule: string): string => SIGNAL_SOURCES[rule.slice(0, 2)] ?? "Other";

/**
 * What a signal is about. An Azure signal carries a made-up namespace, which is
 * never shown. A signal without a namespace is about a host (a VM
 * or node the hub reads logs from) or, for posture changes and correlations
 * across workloads, about the cluster itself.
 */
export function signalTarget(s: Pick<ObsSiemSignal, "rule" | "namespace" | "workload">): { kind: "workload" | "host" | "cluster" | "cloud"; name: string; label: string } {
  if (s.rule.startsWith("SC-")) return { kind: "cloud", name: s.workload, label: "Azure" };
  if (s.namespace) return { kind: "workload", name: s.workload, label: s.namespace };
  if (s.rule.startsWith("SP-")) return { kind: "cluster", name: s.workload, label: "cluster-wide object" };
  if (s.rule.startsWith("SE-")) return { kind: "cluster", name: s.workload, label: "across workloads" };
  return { kind: "host", name: s.workload, label: "host" };
}

/** The namespace to show: an Azure resource is in none. */
export const shownNamespace = (s: Pick<ObsSiemSignal, "rule" | "namespace">): string => (s.rule.startsWith("SC-") ? "" : s.namespace);

const names = (list?: Array<{ name: string }>) => (list ?? []).map((x) => x.name).join(" ");

/** The fields the explorers' `key:value` search matches. */
export function signalFields(s: ObsSiemSignal): Record<string, string> {
  return {
    severity: s.severity, status: s.status, rule: s.rule, tactic: s.tactic, technique: s.technique_id, source: signalSource(s.rule),
    namespace: shownNamespace(s) || "none", workload: s.workload, assignee: s.assignee || "none", resolution: s.resolution || "none",
    text: `${s.title} ${s.workload} ${shownNamespace(s)} ${names(s.entities.binaries)} ${names(s.entities.users)} ${names(s.entities.ips)} ${names(s.entities.paths)}`,
  };
}

export interface SiemFacet { key: string; label: string; values: Array<{ value: string; count: number }>; labels?: Record<string, string> }

function facet(key: string, label: string, values: string[], order?: (a: string, b: string) => number, labels?: Record<string, string>): SiemFacet {
  const counts = new Map<string, number>();
  for (const v of values) if (v) counts.set(v, (counts.get(v) ?? 0) + 1);
  const list = [...counts].map(([value, count]) => ({ value, count }));
  list.sort((a, b) => (order ? order(a.value, b.value) : b.count - a.count || a.value.localeCompare(b.value)));
  return { key, label, values: list, labels };
}

/** Facets with counts, severity and status in their own order. */
export function siemFacets(signals: ObsSiemSignal[]): SiemFacet[] {
  const statusOrder = ["open", "review", "closed"];
  const ruleTitles = Object.fromEntries(signals.map((s) => [s.rule, `${s.rule} ${s.title}`]));
  return [
    facet("status", "Status", signals.map((s) => s.status), (a, b) => statusOrder.indexOf(a) - statusOrder.indexOf(b), STATUS_LABELS),
    facet("severity", "Severity", signals.map((s) => s.severity), (a, b) => (SEVERITY_RANK[a] ?? 9) - (SEVERITY_RANK[b] ?? 9)),
    facet("source", "Source", signals.map((s) => signalSource(s.rule))),
    facet("tactic", "Tactic", signals.map((s) => s.tactic)),
    facet("rule", "Rule", signals.map((s) => s.rule), undefined, ruleTitles),
    facet("namespace", "Namespace", signals.map((s) => shownNamespace(s) || "none"), undefined, { none: "Hosts, cluster and cloud" }),
    facet("assignee", "Assignee", signals.map((s) => s.assignee || "none"), undefined, { none: "Unassigned" }),
  ].filter((f) => f.values.length > 0);
}

/** Open first, then by severity, then the most recent. */
export function sortSignals(signals: ObsSiemSignal[]): ObsSiemSignal[] {
  const open = (s: ObsSiemSignal) => (s.status === "closed" ? 1 : 0);
  return [...signals].sort((a, b) => open(a) - open(b) || (SEVERITY_RANK[a.severity] ?? 9) - (SEVERITY_RANK[b.severity] ?? 9) || b.last_seen.localeCompare(a.last_seen));
}

export interface SiemSummary { open: number; critical: number; high: number; unassigned: number; review: number; oldestOpen: string | null; closed: number }

/** The numbers above the list: what is still to triage. */
export function siemSummary(signals: ObsSiemSignal[]): SiemSummary {
  const active = signals.filter((s) => s.status !== "closed");
  const oldest = active.reduce<string | null>((min, s) => (!min || s.first_seen < min ? s.first_seen : min), null);
  return {
    open: active.length,
    critical: active.filter((s) => s.severity === "critical").length,
    high: active.filter((s) => s.severity === "high").length,
    unassigned: active.filter((s) => !s.assignee).length,
    review: active.filter((s) => s.status === "review").length,
    oldestOpen: oldest,
    closed: signals.length - active.length,
  };
}

export interface NoisySignal { signal: ObsSiemSignal; share: number; program: string }

/**
 * The open signals that make most of the noise: one rule on one workload,
 * often one program, can be nearly every detection in range. Each is worth a
 * single decision (close, and suppress if expected) instead of a review per
 * detection. At least minMatches detections and a tenth of the open ones.
 */
export function noisiestSignals(signals: ObsSiemSignal[], limit = 3, minMatches = 50): NoisySignal[] {
  const open = signals.filter((s) => s.status !== "closed");
  const total = open.reduce((t, s) => t + s.matches, 0);
  if (!total) return [];
  return open
    .filter((s) => s.matches >= minMatches && s.matches / total >= 0.1)
    .sort((a, b) => b.matches - a.matches || a.id - b.id)
    .slice(0, limit)
    .map((s) => ({ signal: s, share: Math.round((100 * s.matches) / total), program: [...s.entities.binaries].sort((a, b) => b.count - a.count)[0]?.name ?? "" }));
}

/**
 * What the Detections chart leaves out: a count that could not be read, and
 * what detection rules found before its time was kept.
 */
export function trendGaps(data: Pick<ObsSiemSignals, "trend" | "trend_missing" | "trend_rules_uncounted" | "trend_rules_from">, when: (iso: string) => string): { unread: string; earlier: string } {
  const missing = data.trend_missing ?? [];
  const drawn = data.trend.length > 0;
  const what = missing.length > 1 ? "Detections over time" : missing[0] === "agents" ? "What the agents detected over time" : "What detection rules found over time";
  const from = data.trend_rules_from;
  return {
    unread: missing.length ? `${what} could not be read right now, so ${drawn ? "the chart leaves it out" : "there is no chart"}.` : "",
    earlier: !drawn || !data.trend_rules_uncounted ? ""
      : from ? `What detection rules found is on this chart from ${when(from)} on. The time of earlier detections was not kept.`
      : "What detection rules found is not on this chart: the time of those detections was not kept.",
  };
}

/** How long ago, compact: "5 min", "3 h", "2 d". */
export function ago(iso: string, now = Date.now()): string {
  const s = Math.max(0, (now - Date.parse(iso)) / 1000);
  if (s < 90) return `${Math.round(s)} s`;
  if (s < 5400) return `${Math.round(s / 60)} min`;
  if (s < 172800) return `${Math.round(s / 3600)} h`;
  return `${Math.round(s / 86400)} d`;
}

// --- Detection rules (SIEM phase S1) ---

export interface RuleHealth { tone: "ok" | "warn" | "bad" | "info"; text: string; detail?: string }

/** How a rule is doing for the workspace: off, waiting for its first run, failing, paused, or fine. */
export function ruleHealth(r: Pick<ObsSiemRuleRow, "enabled" | "state" | "window_minutes">, now = Date.now()): RuleHealth {
  if (!r.enabled) return { tone: "info", text: "Off" };
  const st = r.state;
  if (st?.paused_until && Date.parse(st.paused_until) > now) {
    return { tone: "bad", text: "Paused", detail: `${st.failures} failed runs in a row; tries again in ${ago(new Date(now).toISOString(), Date.parse(st.paused_until))}. ${st.last_error ?? ""}`.trim() };
  }
  if (st && st.failures > 0) return { tone: "warn", text: "Failing", detail: st.last_error };
  if (!st?.last_ok) return { tone: "info", text: "Waiting", detail: "Runs within a few minutes of being turned on." };
  // A rule reads one window after it closes: more than two windows without a run is late.
  const late = now - Date.parse(st.last_ok) > (2 * r.window_minutes + 5) * 60_000;
  if (late) return { tone: "warn", text: "Late", detail: `Last ran ${ago(st.last_ok, now)} ago.` };
  return { tone: "ok", text: "Running", detail: `Last ran ${ago(st.last_ok, now)} ago.` };
}

/** The line colour of a severity: the same red and amber its chip has. */
export const SEVERITY_LINE: Record<string, string> = { critical: "var(--red-900)", high: "var(--red-500)", medium: "var(--amber-500)", low: "var(--neutral-400)" };

/** Rules with something to triage first, then the ones that fired today; the rest built-in first in id order, then the workspace's own by title. */
export function sortRules<T extends Pick<ObsSiemRuleRow, "id" | "title" | "built_in" | "open_signals" | "signals_24h">>(rules: T[]): T[] {
  return [...rules].sort((a, b) => b.open_signals - a.open_signals || b.signals_24h - a.signals_24h || Number(b.built_in) - Number(a.built_in) || (a.built_in ? a.id.localeCompare(b.id) : a.title.localeCompare(b.title)));
}

/** How one rule's square on the coverage map is drawn. */
export type RuleCell = "bad" | "warn" | "low" | "problem" | "quiet" | "off";

/** The square of a rule with signals to triage. */
export function openCell(severity: string): RuleCell {
  const tone = severityTone(severity);
  return tone === "info" ? "low" : tone;
}

/** Open signals show in the rule's severity; a rule that is on but not running shows that before "quiet". */
export function ruleCell(r: Pick<ObsSiemRuleRow, "enabled" | "state" | "window_minutes" | "open_signals" | "severity">, now = Date.now()): RuleCell {
  if (r.open_signals > 0) return openCell(r.severity);
  if (!r.enabled) return "off";
  const tone = ruleHealth(r, now).tone;
  return tone === "bad" || tone === "warn" ? "problem" : "quiet";
}

export interface TacticCoverage<T> { tactic: string; rules: T[]; on: number; open: number }

/** The rules by the attack step they look for, in the order an attack goes; a step no rule looks for is listed empty. */
export function tacticCoverage<T extends Pick<ObsSiemRuleRow, "tactic" | "enabled" | "open_signals">>(rules: T[], tactics: string[]): Array<TacticCoverage<T>> {
  return tactics.map((tactic) => {
    const own = rules.filter((r) => r.tactic === tactic);
    return { tactic, rules: own, on: own.filter((r) => r.enabled).length, open: own.reduce((sum, r) => sum + r.open_signals, 0) };
  });
}

/** The fields the rule list's search matches. */
export function ruleFields(r: ObsSiemRuleRow): Record<string, string> {
  return {
    severity: r.severity, source: r.source_label || r.source, tactic: r.tactic, technique: r.technique_id, rule: r.id,
    state: r.enabled ? "on" : "off", origin: r.built_in ? "built-in" : "custom",
    text: `${r.id} ${r.title} ${r.what} ${r.logic} ${r.query ?? ""}`,
  };
}

export const EMPTY_RULE: ObsSiemRuleDraft = { title: "", severity: "medium", source: "app_logs", query: "", window_minutes: 10, threshold: 10, tactic: "", technique_id: "", technique: "", what: "" };

/** The editor's own checks, the same as the server's; the first problem or "". */
export function ruleDraftProblem(d: ObsSiemRuleDraft, windows: readonly number[]): string {
  const title = d.title.trim();
  if (title.length < 3 || title.length > 120) return "The title needs 3 to 120 characters.";
  if (!d.query.trim()) return "The search is empty: a rule needs at least one term.";
  if (!windows.includes(d.window_minutes)) return "Pick a window.";
  if (!Number.isInteger(d.threshold) || d.threshold < 1 || d.threshold > 100000) return "The threshold is a whole number from 1 to 100000.";
  if (d.technique_id.trim() && !/^T\d{4}(\.\d{3})?$/i.test(d.technique_id.trim())) return "A technique id looks like T1110 or T1110.001.";
  if (d.what.length > 1000) return "The description is too long.";
  return "";
}

