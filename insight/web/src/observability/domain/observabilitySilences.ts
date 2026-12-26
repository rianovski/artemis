import type { ObsMonitor, ObsSilence, ObsSilenceInput } from "../api/observability.ts";

/** Monday first; the value is the server's day (0 is Sunday). */
export const DAYS: ReadonlyArray<readonly [number, string]> = [[1, "Mon"], [2, "Tue"], [3, "Wed"], [4, "Thu"], [5, "Fri"], [6, "Sat"], [0, "Sun"]];

/** What a silence can be about. */
export type SilenceTarget = "everything" | "monitor" | "service" | "host" | "label";
export const TARGETS: ReadonlyArray<readonly [SilenceTarget, string]> =
  [["everything", "Everything in this workspace"], ["monitor", "One monitor"], ["service", "A service"], ["host", "A host"], ["label", "A label"]];

const browserZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";

/** A new silence: the next hour, or every night. */
export function emptySilence(repeats = false, now = Date.now()): ObsSilenceInput {
  const start = Math.floor(now / 60000) * 60000;
  return {
    name: "", monitor_id: 0, service: "", host: "", labels: {}, repeats, timezone: browserZone(), days: DAYS.map(([d]) => d), from: "22:00", to: "07:00",
    starts_at: repeats ? null : new Date(start).toISOString(), ends_at: repeats ? null : new Date(start + 3600000).toISOString(),
  };
}

/** Which of its conditions the form opens on. */
export function silenceTarget(s: ObsSilenceInput): SilenceTarget {
  if (s.monitor_id) return "monitor";
  if (s.service) return "service";
  if (s.host) return "host";
  return Object.keys(s.labels).length ? "label" : "everything";
}

/** Why a silence cannot be saved yet, or "". The server checks the rest. */
export function silenceProblem(s: ObsSilenceInput, target: SilenceTarget, now = Date.now()): string {
  if (!s.name.trim()) return "Say what it is for.";
  if (target === "monitor" && !s.monitor_id) return "Choose the monitor.";
  if (target === "service" && !s.service.trim()) return "Name the service.";
  if (target === "host" && !s.host.trim()) return "Name the host.";
  if (target === "label" && !Object.values(s.labels).some((v) => v.trim())) return "Give the label a value.";
  if (s.repeats) return !s.days.length ? "Choose at least one day." : !s.from || !s.to ? "Give both hours." : "";
  if (!s.starts_at || !s.ends_at) return "Give a start and an end.";
  if (Date.parse(s.ends_at) <= Date.parse(s.starts_at)) return "The end must be after the start.";
  if (Date.parse(s.ends_at) <= now) return "The end is already past.";
  return "";
}

/**
 * What goes to the server: only the condition of the chosen target. A silence made through the API may have had
 * several; while its target stays, the others stay too, since dropping one would silence more.
 */
export function silenceToSave(s: ObsSilenceInput, target: SilenceTarget, before?: ObsSilenceInput): ObsSilenceInput {
  const rest = before && silenceTarget(before) === target ? before : undefined;
  return {
    name: s.name.trim(), monitor_id: target === "monitor" ? s.monitor_id : rest?.monitor_id ?? 0, service: target === "service" ? s.service.trim() : rest?.service ?? "",
    host: target === "host" ? s.host.trim() : rest?.host ?? "", labels: target === "label" ? s.labels : rest?.labels ?? {}, repeats: s.repeats, starts_at: s.starts_at, ends_at: s.ends_at,
    timezone: s.repeats ? s.timezone : "", days: s.repeats ? s.days : [], from: s.repeats ? s.from : "", to: s.repeats ? s.to : "",
  };
}

/** What a silence covers, in words. */
export function silenceScope(s: ObsSilenceInput, monitors: Pick<ObsMonitor, "id" | "name">[]): string {
  const parts = [
    s.monitor_id ? `Monitor ${monitors.find((m) => m.id === s.monitor_id)?.name ?? "that was deleted"}` : "",
    s.service && `Service ${s.service}`, s.host && `Host ${s.host}`, ...Object.entries(s.labels).map(([k, v]) => `${k} ${v}`),
  ].filter(Boolean);
  return parts.join(", ") || "Everything in this workspace";
}

const moment = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

/** When it repeats, or the one window it has. */
export function silenceSchedule(s: ObsSilenceInput): string {
  if (!s.repeats) return `${s.starts_at ? moment(s.starts_at) : "?"} to ${s.ends_at ? moment(s.ends_at) : "?"}`;
  const has = (list: number[]) => s.days.length === list.length && list.every((d) => s.days.includes(d));
  const days = s.days.length === 7 ? "Every day" : has([1, 2, 3, 4, 5]) ? "Weekdays" : has([0, 6]) ? "Weekends" : DAYS.filter(([d]) => s.days.includes(d)).map(([, name]) => name).join(", ");
  return `${days}, ${s.from} to ${s.to}${s.to <= s.from ? " the next day" : ""} (${s.timezone})`;
}

/** Where a silence stands now. */
export function silenceState(s: ObsSilence): { label: string; detail: string } {
  if (s.active) return { label: "Active", detail: s.until ? `until ${moment(s.until)}` : "" };
  if (s.next) return { label: "Scheduled", detail: `starts ${moment(s.next)}` };
  return { label: "Ended", detail: "" };
}

/** The silences over a monitor when everything wrong with it is silenced, else "". */
export function monitorSilence(m: Pick<ObsMonitor, "groups">): string {
  const wrong = m.groups.filter((g) => g.status !== "ok");
  if (!wrong.length || wrong.some((g) => !g.silenced_by)) return "";
  return [...new Set(wrong.map((g) => g.silenced_by))].join(", ");
}

/** An instant as a datetime-local field shows it, in the browser's zone, and back ("" for none). */
export function toLocalField(iso: string | null): string {
  if (!iso) return "";
  const d = new Date(iso);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
}
export function fromLocalField(text: string): string | null {
  const t = Date.parse(text);
  return Number.isNaN(t) ? null : new Date(t).toISOString();
}

export function timeZones(current: string): string[] {
  const all = typeof Intl.supportedValuesOf === "function" ? Intl.supportedValuesOf("timeZone") : [];
  return [...new Set([current, browserZone(), "UTC", ...all])].filter(Boolean);
}
