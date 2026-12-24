import type { ObsEvent, ObsIncident, ObsIncidentEvent, ObsIncidentSeverity, ObsMonitorEvent } from "../api/observability.ts";
import { SEVERITY_LABEL, STATUS_LABEL, duration, lasted } from "./incidents.ts";
import { absoluteRange } from "./observabilityQuery.ts";

// What went on around an incident: the releases, faults and alerts of the
// workspace beside what the team did, on one time axis, and the report
// written from them once it is over.

export type StoryLane = "change" | "trouble" | "team";
export interface StoryItem {
  /** Milliseconds; `last` is the latest of `count` alike. */
  at: number; last: number; count: number;
  lane: StoryLane; tone: "bad" | "warn" | "ok" | "info";
  title: string; detail: string;
  /** About the incident's own service, by name. */
  own: boolean;
  /** A new version, not only more or fewer pods. */
  release?: boolean;
}

const HOUR = 3_600_000;
/** Causes come before the page: an hour is read ahead of the opening. */
const BEFORE = HOUR;
const AFTER = 15 * 60_000;
const LONGEST = 24 * HOUR;

export interface StoryWindow { from: number; to: number; opened: number; ended: number | null }

/** The time shown: an hour before it was opened until shortly after it was resolved, a day at most. */
export function storyWindow(i: Pick<ObsIncident, "created_at" | "resolved_at" | "status">, now: number): StoryWindow {
  const opened = Date.parse(i.created_at);
  const ended = i.status === "resolved" && i.resolved_at ? Date.parse(i.resolved_at) : null;
  const from = opened - BEFORE;
  return { from, to: Math.min(now, (ended ?? now) + AFTER, from + LONGEST), opened, ended };
}

/** The window as a range key. The end of a running one moves in steps of a minute, so a key is read once a minute at most. */
export function storyRange(w: StoryWindow): string {
  return absoluteRange(w.from / 1000, Math.floor(w.to / 60_000) * 60);
}

const CHANGE_REASONS = new Set(["ScalingReplicaSet", "SuccessfulRescale", "Killing", "Pulled", "SuccessfulCreate"]);

function mentions(text: string, service: string): boolean {
  if (!service) return false;
  const at = text.toLowerCase().indexOf(service.toLowerCase());
  // "orders" is not "orders-api": the name ends where it ends.
  return at >= 0 && !/[a-z0-9]/i.test(text[at - 1] ?? "") && !/[a-z0-9]/i.test(text[at + service.length] ?? "") && !/^-[a-z]+(?![a-z0-9])/i.test(text.slice(at + service.length));
}

function teamText(e: ObsIncidentEvent): string {
  const sev = (s?: string) => (SEVERITY_LABEL[s as ObsIncidentSeverity] ?? s ?? "").toLowerCase();
  switch (e.kind) {
    case "opened": return e.text ? `opened it as ${sev(e.text)}` : "opened it";
    case "assigned": return e.text ? `assigned it to ${e.text}` : "unassigned it";
    case "severity": return `changed severity to ${sev(e.text)}`;
    case "note": return "noted";
    default: return `${e.kind} it`;
  }
}

/** Everything in the window in time order; the same event again is counted on the first. */
export function incidentStory(i: Pick<ObsIncident, "service" | "timeline">, w: StoryWindow, events: readonly ObsEvent[], alerts: readonly ObsMonitorEvent[]): StoryItem[] {
  const items: StoryItem[] = [];
  const inside = (t: number) => t >= w.from && t <= w.to;
  const seen = new Map<string, StoryItem>();
  const add = (at: number, item: Omit<StoryItem, "at" | "last" | "count">) => {
    if (!Number.isFinite(at) || !inside(at)) return;
    const key = `${item.lane}|${item.title}|${item.detail}`;
    const same = item.lane === "team" ? undefined : seen.get(key);
    if (same) { same.count++; same.at = Math.min(same.at, at); same.last = Math.max(same.last, at); return; }
    const next = { ...item, at, last: at, count: 1 };
    seen.set(key, next);
    items.push(next);
  };
  for (const e of events) {
    const change = e.kind === "deploy" || (e.kind === "k8s" && e.severity === "info" && CHANGE_REASONS.has(e.reason ?? ""));
    add(Date.parse(e.time), { lane: change ? "change" : "trouble", tone: (["bad", "warn", "ok"] as const).find((s) => s === e.severity) ?? "info", title: e.title, detail: e.detail, release: e.kind === "deploy",
      own: e.service ? e.service === i.service : mentions(`${e.title} ${e.detail}`, i.service) });
  }
  for (const a of alerts) {
    if (a.to === "no_data") continue;
    const about = a.group && a.group !== a.monitor ? ` (${a.group})` : "";
    add(Date.parse(a.at), { lane: "trouble", tone: a.to === "critical" ? "bad" : a.to === "warn" ? "warn" : "ok", title: `${a.monitor}${about}: ${a.to === "ok" ? "recovered" : a.to}`, detail: "monitor",
      own: mentions(`${a.monitor} ${a.group}`, i.service) });
  }
  for (const e of i.timeline) add(Date.parse(e.time), { lane: "team", tone: e.kind === "resolved" ? "ok" : "info", title: `${e.by || "someone"} ${teamText(e)}`, detail: e.kind === "note" ? e.text ?? "" : "", own: true });
  return items.sort((a, b) => a.at - b.at);
}

/**
 * The change to look at first: the last one before the incident was opened, of
 * its own service before any other, and a release before the scaling that comes
 * with one.
 */
export function lastChange(story: readonly StoryItem[], w: StoryWindow): StoryItem | null {
  const before = story.filter((s) => s.lane === "change" && s.at <= w.opened);
  const latest = (list: StoryItem[]) => list.filter((s) => s.release).at(-1) ?? list.at(-1);
  return latest(before.filter((s) => s.own)) ?? latest(before) ?? null;
}

/** "12 min before it was opened", "4 min after". */
export function relative(at: number, opened: number): string {
  const away = at - opened;
  if (Math.abs(away) < 30_000) return "as it was opened";
  return away < 0 ? `${duration(-away)} before` : `${duration(away)} after`;
}

const stamp = (ms: number) => `${new Date(ms).toISOString().slice(0, 16).replace("T", " ")} UTC`;
/** Text from outside on one line, with nothing Markdown would read as markup. */
const plain = (text: string) => text.replace(/\s+/g, " ").trim().replace(/[\\`*_[\]<>|#]/g, "\\$&");

/** The incident as a Markdown report: facts filled in, the judgement left to the people. */
export function incidentReport(i: ObsIncident, w: StoryWindow, story: readonly StoryItem[], now: number): string {
  const change = lastChange(story, w);
  const acked = i.acknowledged_at ? Date.parse(i.acknowledged_at) - w.opened : null;
  const facts = [
    `- Severity: ${SEVERITY_LABEL[i.severity] ?? i.severity}`,
    `- Status: ${STATUS_LABEL[i.status] ?? i.status}`,
    ...(i.service ? [`- Service: ${plain(i.service)}`] : []),
    `- Owner: ${plain(i.assignee) || "nobody"}`,
    `- Opened: ${stamp(w.opened)}${i.created_by ? ` by ${plain(i.created_by)}` : ""}`,
    ...(acked !== null ? [`- Acknowledged after: ${duration(acked)}`] : []),
    w.ended !== null ? `- Resolved: ${stamp(w.ended)}, after ${duration(lasted(i, now))}` : `- Still going, for ${duration(lasted(i, now))}`,
    ...(change ? [`- Last change before it: ${plain(change.title)}, ${relative(change.at, w.opened)}`] : []),
  ];
  const lines = story.map((s) => {
    const again = s.count > 1 ? ` (${s.count} times, last ${stamp(s.last).slice(11)})` : "";
    const detail = s.detail && s.detail !== "monitor" ? `: ${plain(s.detail)}` : "";
    return `- ${stamp(s.at)} ${s.lane === "change" ? "Change. " : ""}${plain(s.title)}${detail}${again}`;
  });
  return [
    `# Incident ${i.id}: ${plain(i.title)}`, "", ...facts, "",
    "## What was known", "", i.summary ? i.summary.split("\n").map((l) => plain(l)).filter(Boolean).join("\n\n") : "Nothing was written down.", "",
    "## Timeline", "", ...(lines.length ? lines : ["Nothing was recorded."]), "",
    "## Cause", "", "To be written by the team.", "",
    "## What we change", "", "- [ ] ", "",
  ].join("\n");
}

const TONES = ["info", "ok", "warn", "bad"];

/** Marks of one lane too close to click apart (within `gap` of the window) become one, in its worst tone. */
export function storyMarks(items: StoryItem[], w: StoryWindow, gap = 0.05): StoryItem[][] {
  const marks: StoryItem[][] = [];
  for (const item of [...items].sort((a, b) => a.at - b.at)) {
    const last = marks.at(-1);
    if (last && item.at - last[0]!.at < gap * (w.to - w.from)) last.push(item);
    else marks.push([item]);
  }
  return marks;
}

export const worstTone = (items: StoryItem[]): StoryItem["tone"] =>
  items.reduce((worst, s) => TONES.indexOf(s.tone) > TONES.indexOf(worst) ? s.tone : worst, items[0]!.tone);
