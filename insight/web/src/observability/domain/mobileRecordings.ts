// What the Mobile RUM session list and replay show, as plain data: which logo
// a session's OS and framework take, its user's pixel avatar, a country's
// flag, the list's filters, and the replay's events as readable lines grouped
// by screen (the shape Datadog's Session Replay uses).
import type { ObsMobileEvent, ObsMobileSession } from "../api/observability.ts";
import { isFailedCall } from "./mobileTroubleshoot.ts";

export type Platform = "ios" | "android" | "other";

/** "iOS 17.2" / "iPadOS 18" → ios; "Android 14" → android. */
export function platformOf(os: string | undefined): Platform {
  const name = (os ?? "").toLowerCase();
  if (/^(ios|ipados)\b/.test(name)) return "ios";
  if (name.startsWith("android")) return "android";
  return "other";
}

/** "iOS 17.2" → "iOS": the chip shows the name, the version sits in the details. */
export function osName(os: string | undefined): string {
  return (os ?? "").replace(/\s+[\d.]+$/, "").trim();
}

/** "ID" → 🇮🇩 from the two regional indicator letters; "" for anything else. */
export function flagOf(code: string | undefined): string {
  if (!code || !/^[A-Z]{2}$/.test(code)) return "";
  return String.fromCodePoint(...[...code].map((c) => 0x1f1e6 + c.charCodeAt(0) - 65));
}

/** A stable hash of a string (FNV-1a), for the avatar. */
function hash(text: string): number {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) { h ^= text.charCodeAt(i); h = Math.imul(h, 0x01000193); }
  return h >>> 0;
}

/** A 5×5 mirrored pixel avatar and its hue, the same for the same user. */
export function identicon(seed: string): { hue: number; cells: boolean[] } {
  const h = hash(seed || "anonymous");
  const cells: boolean[] = [];
  for (let row = 0; row < 5; row++) {
    for (let col = 0; col < 5; col++) {
      const source = col < 3 ? col : 4 - col;
      cells.push(((h >> (row * 3 + source)) & 1) === 1);
    }
  }
  return { hue: h % 360, cells };
}

export function userOf(s: Pick<ObsMobileSession, "user" | "user_name" | "user_email">): string {
  return s.user_name || s.user_email || s.user || "";
}

/** 259000 → "04:19", 3_725_000 → "1:02:05". */
export function spent(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const two = (n: number) => String(n).padStart(2, "0");
  return h ? `${h}:${two(m)}:${two(sec)}` : `${two(m)}:${two(sec)}`;
}

/** 259000 → "4m", 40000 → "40s", 7_200_000 → "2h". */
export function roughly(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.round(s / 60)}m`;
  return `${Math.round(s / 360) / 10}h`;
}

export type Trouble = "errors" | "crashes" | "failed" | "frustration" | "";
export interface RecordingFilter { user?: string; platform?: Platform | ""; replay?: "yes" | "no" | ""; minSeconds?: number; minActions?: number; screen?: string; trouble?: Trouble }

/** The quick filters for sessions that went wrong, as Datadog's "with errors" facets. */
export const TROUBLES: ReadonlyArray<readonly [Exclude<Trouble, "">, string, (s: ObsMobileSession) => boolean]> = [
  ["errors", "With errors", (s) => s.errors + s.crashes + s.anrs > 0],
  ["crashes", "Crash or ANR", (s) => s.crashes + s.anrs > 0],
  ["failed", "Failed calls", (s) => s.failed_requests > 0],
  ["frustration", "Frustration", (s) => s.frustrations > 0],
];

/** The Search Recordings filters, applied to the sessions the page already holds. */
export function filterRecordings(sessions: ObsMobileSession[], f: RecordingFilter): ObsMobileSession[] {
  const user = f.user?.trim().toLowerCase() ?? "";
  return sessions.filter((s) => {
    if (user && ![s.user, s.user_name, s.user_email, s.id].some((v) => v?.toLowerCase().includes(user))) return false;
    if (f.platform && platformOf(s.os) !== f.platform) return false;
    if (f.replay === "yes" && !s.replay) return false;
    if (f.replay === "no" && s.replay) return false;
    if (f.minSeconds && s.duration_ms < f.minSeconds * 1000) return false;
    if (f.minActions && s.actions < f.minActions) return false;
    if (f.screen && s.initial_screen !== f.screen && s.last_screen !== f.screen) return false;
    if (f.trouble && !TROUBLES.find(([key]) => key === f.trouble)?.[2](s)) return false;
    return true;
  });
}

export type EventIcon = "tap" | "frustration" | "error" | "load" | "request" | "start" | "end" | "info" | "offline" | "online" | "memory";
export interface EventLine { icon: EventIcon; verb: string; subject: string; tone: "ok" | "warn" | "bad"; times: number }

const rcTarget = (e: ObsMobileEvent) => e.fields?.action_target || e.detail?.replace(/^tap\s+/i, "") || "the screen";

/** One event as Datadog's replay lists it: "Tap on **Sales**", "**cancelled**". */
export function eventLine(e: ObsMobileEvent): EventLine {
  const failed = isFailedCall(e);
  const failedVerb = (e.status ?? 0) >= 400 ? `${e.status} on` : e.fields?.graphql_outcome === "error" ? `GraphQL ${e.fields.graphql_error_code || "error"} on` : "No response from";
  switch (e.kind) {
    case "action":
      return { icon: e.fields?.frustration ? "frustration" : "tap", verb: e.fields?.frustration ? (e.fields.frustration.startsWith("rage") ? "Rage tap on" : "Error tap on") : "Tap on", subject: rcTarget(e), tone: e.fields?.frustration ? "warn" : "ok", times: 1 };
    case "screen":
      return { icon: "load", verb: "Load screen", subject: e.screen || "-", tone: "ok", times: 1 };
    case "crash":
      return { icon: "error", verb: "Crash", subject: e.message || e.detail || "the app stopped", tone: "bad", times: 1 };
    case "anr":
      return { icon: "error", verb: "Not responding", subject: e.message || e.screen || "", tone: "bad", times: 1 };
    case "error":
      return { icon: "error", verb: "", subject: e.message || e.detail || "Error", tone: "bad", times: 1 };
    case "request":
      return { icon: failed ? "error" : "request", verb: failed ? failedVerb : "Call", subject: e.detail || "request", tone: failed ? "bad" : "ok", times: 1 };
    case "app_start":
      return { icon: "start", verb: `${e.fields?.start_type === "warm" ? "Warm" : "Cold"} start of`, subject: "the app", tone: "ok", times: 1 };
    case "freeze":
      return { icon: "error", verb: "Frozen frame on", subject: e.screen || "", tone: "warn", times: 1 };
    case "network":
      return e.fields?.network_online === "false"
        ? { icon: "offline", verb: "Went", subject: "offline", tone: "warn", times: 1 }
        : { icon: "online", verb: "Back online on", subject: e.fields?.network_type === "wifi" ? "Wi-Fi" : e.fields?.network_type === "cellular" ? "cellular" : e.fields?.network_type || "the network", tone: "ok", times: 1 };
    case "memory_warning":
      return { icon: "memory", verb: "Low memory", subject: "warning from the system", tone: "warn", times: 1 };
    case "exit":
      return { icon: "end", verb: "App ended:", subject: (e.fields?.exit_reason ?? "exit").replace(/_/g, " "), tone: ["crash", "crash_native", "anr", "low_memory"].includes(e.fields?.exit_reason ?? "") ? "bad" : "ok", times: 1 };
    default:
      return { icon: "info", verb: e.kind.replace(/_/g, " "), subject: e.detail || e.message || "", tone: "ok", times: 1 };
  }
}

export interface TimedEvent extends ObsMobileEvent { ms: number }
export interface EventRow { first: TimedEvent; line: EventLine; index: number }
export interface EventGroup { screen: string; rows: EventRow[] }

/**
 * Events grouped under the screen they happened on, in time order; the same
 * line repeated back to back shows once with "x2". index is the first event's
 * place in the input, which the player seeks to.
 */
export function groupEvents(events: TimedEvent[], search = ""): EventGroup[] {
  const needle = search.trim().toLowerCase();
  const groups: EventGroup[] = [];
  events.forEach((e, index) => {
    // Vitals arrive every few seconds; the Device tab reads them.
    if (e.kind === "vitals") return;
    const line = eventLine(e);
    if (needle && !`${line.verb} ${line.subject} ${e.screen}`.toLowerCase().includes(needle)) return;
    const screen = e.screen || "";
    let group = groups[groups.length - 1];
    if (!group || (screen && group.screen !== screen)) {
      group = { screen, rows: [] };
      groups.push(group);
    }
    const last = group.rows[group.rows.length - 1];
    if (last && last.line.icon === line.icon && last.line.verb === line.verb && last.line.subject === line.subject) { last.line.times++; return; }
    group.rows.push({ first: e, line, index });
  });
  return groups;
}

/** A short account of the session from its events, worst first. */
export function sessionStory(s: ObsMobileSession | undefined, events: ObsMobileEvent[]): string {
  const screens = events.filter((e) => e.kind === "screen").map((e) => e.screen).filter((v, i, all) => v && all.indexOf(v) === i);
  const taps = events.filter((e) => e.kind === "action").length;
  const errors = events.filter((e) => e.kind === "error" || e.kind === "crash" || e.kind === "anr");
  const failed = events.filter(isFailedCall).length;
  const rage = events.filter((e) => e.kind === "action" && e.fields?.frustration).length;
  const parts: string[] = [];
  const who = s ? userOf(s) : "";
  parts.push(`${who || "The user"} ${screens.length ? `went through ${screens.length === 1 ? "one screen" : `${screens.length} screens`} (${screens.slice(0, 4).join(" → ")}${screens.length > 4 ? " …" : ""})` : "stayed on one screen"} and tapped ${taps} ${taps === 1 ? "time" : "times"}.`);
  if (errors.length) parts.push(`${errors.length} ${errors.length === 1 ? "error" : "errors"} happened, the first: ${errors[0].message || errors[0].detail || errors[0].kind}.`);
  if (failed) parts.push(`${failed} ${failed === 1 ? "call" : "calls"} failed.`);
  if (rage) parts.push(`${rage} ${rage === 1 ? "tap showed" : "taps showed"} frustration.`);
  if (s?.crashes) parts.push("The session ended in a crash.");
  return parts.join(" ");
}
