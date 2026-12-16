// What a session's events say when something went wrong, as the replay page's
// troubleshooting tabs read them: each event's own facts, the session's calls,
// its errors, the device's state over time (battery, heat, memory, network,
// offline spells), how the app ended, and the device's state at the moment of
// the first failure with what the user did just before it. The SDK already
// sends all of it (mobileFieldKeys in the API); nothing here needs a change
// to the app.
import type { ObsMobileEvent } from "../api/observability.ts";

const num = (v: string | undefined) => (v === undefined || v === "" || !Number.isFinite(Number(v)) ? undefined : Number(v));
export const msText = (v: number | undefined) => v === undefined ? "" : v >= 1000 ? `${(v / 1000).toFixed(v >= 10_000 ? 0 : 1)} s` : `${Math.round(v)} ms`;
const bytes = (v: number | undefined) => v === undefined ? "" : v >= 1_048_576 ? `${(v / 1_048_576).toFixed(1)} MB` : v >= 1024 ? `${Math.round(v / 1024)} KB` : `${v} B`;
const mb = (v: number | undefined) => v === undefined ? "" : v >= 1024 ? `${(v / 1024).toFixed(1)} GB` : `${Math.round(v)} MB`;
const network = (v: string | undefined) => v === "wifi" ? "Wi-Fi" : v === "cellular" ? "Cellular" : v === "none" ? "Offline" : v ?? "";

/** Android's exit reasons (ApplicationExitInfo) in words. */
const EXIT_REASONS: Record<string, string> = {
  low_memory: "Killed by the system for memory (out of memory)", crash: "Crashed", crash_native: "Crashed in native code", anr: "Not responding, then killed",
  user_requested: "Force-stopped by the user", user_stopped: "Stopped by the user", exit_self: "The app closed itself", signaled: "Killed by a signal",
  excessive_resource_usage: "Killed for using too much CPU or battery", dependency_died: "A process it needed died", initialization_failure: "Failed to start",
  permission_change: "Killed after a permission change", freezer: "Frozen by the system", package_updated: "Killed to install an update", other: "Ended for another reason",
};
export const exitReason = (r: string | undefined) => r ? EXIT_REASONS[r] ?? r.replace(/_/g, " ") : "";

export const isFailedCall = (e: ObsMobileEvent) => e.kind === "request" && ((e.status ?? 0) >= 400 || (e.status === 0 && !!e.fields?.error_type) || e.fields?.graphql_outcome === "error");
export const isError = (e: ObsMobileEvent) => e.kind === "crash" || e.kind === "anr" || e.kind === "error" || e.kind === "freeze";

/** An event's own facts, in words, for its expanded row. */
export function eventFacts(e: ObsMobileEvent): Array<[string, string]> {
  const f = e.fields ?? {};
  const out: Array<[string, string | undefined]> = [];
  switch (e.kind) {
    case "request":
      out.push(["Call", e.detail], ["Status", e.status ? String(e.status) : e.fields?.error_type ? "No response" : undefined], ["Took", msText(e.duration_ms)],
        ["GraphQL", f.graphql_outcome === "error" ? `error${f.graphql_error_code ? ` ${f.graphql_error_code}` : ""}${num(f.graphql_error_count) && num(f.graphql_error_count)! > 1 ? ` (${f.graphql_error_count} errors)` : ""}` : f.graphql_outcome],
        ["Failure", f.error_type], ["Response", bytes(num(f.response_size))], ["Network", network(f.network_type)], ["Own API", f.first_party === "true" ? "yes" : f.first_party === "false" ? "no, a third party" : undefined]);
      break;
    case "screen":
      out.push(["Shown in", msText(num(f.ttid_ms))], ["Fully drawn in", msText(num(f.ttfd_ms))], ["On screen for", msText(num(f.time_spent_ms))],
        ["Slow frames", f.frames_total && f.frames_slow ? `${f.frames_slow} of ${f.frames_total}` : undefined], ["Frozen frames", f.frames_frozen && f.frames_frozen !== "0" ? f.frames_frozen : undefined],
        ["Calls / errors / taps", f.requests || f.errors || f.actions ? `${f.requests ?? 0} / ${f.errors ?? 0} / ${f.actions ?? 0}` : undefined]);
      break;
    case "action":
      out.push(["Target", f.action_target], ["View", f.action_target_type], ["Frustration", f.frustration?.replace(/_/g, " ")],
        ["Calls it started", f.action_requests], ["Errors it caused", f.action_errors && f.action_errors !== "0" ? f.action_errors : undefined]);
      break;
    case "crash": case "error": case "anr": case "freeze":
      out.push(["Type", e.detail], ["Message", e.message], ["Thread", f.thread], ["Detected by", f.anr_source], ["Kind", f.crash_kind]);
      break;
    case "app_start":
      out.push(["Start", f.start_type], ["Took", msText(e.duration_ms)], ["Process", msText(num(f.phase_process_ms))], ["Application", msText(num(f.phase_application_ms))], ["First frame", msText(num(f.phase_first_frame_ms))]);
      break;
    case "exit":
      out.push(["Reason", exitReason(f.exit_reason)], ["Detail", f.exit_description], ["State", f.exit_importance]);
      break;
    case "network":
      out.push(["Now", f.network_online === "false" ? "Offline" : network(f.network_type)], ["Before", network(f.network_previous)], ["Was offline for", msText(num(f.offline_ms))]);
      break;
    case "vitals":
      out.push(...vitalsFacts(f));
      break;
    case "memory_warning":
      out.push(["Trim level", f.memory_trim_level], ["App memory", mb(num(f.memory_pss_mb))]);
      break;
    default:
      out.push(["Detail", e.detail], ["Message", e.message], ["Outcome", f.outcome], ["Error", f.error_type]);
  }
  if (e.trace_id) out.push(["Backend trace", e.trace_id.slice(0, 16)]);
  return out.filter((row): row is [string, string] => !!row[1]);
}

function vitalsFacts(f: Record<string, string>): Array<[string, string | undefined]> {
  const battery = num(f.battery_level);
  return [["Battery", battery === undefined ? undefined : `${battery}%${f.battery_charging === "true" ? ", charging" : ""}${f.power_save === "true" ? ", power saving" : ""}`],
    ["Heat", f.thermal && f.thermal !== "none" ? f.thermal : undefined], ["Memory free", mb(num(f.memory_available_mb))], ["App memory", mb(num(f.memory_app_mb))],
    ["Low memory", f.memory_low === "true" ? "yes" : undefined], ["Storage free", mb(num(f.storage_free_mb))]];
}

export interface DeviceState { at?: number; battery?: string; heat?: string; memoryFree?: string; appMemory?: string; lowMemory?: boolean; storageFree?: string; network?: string; offline?: boolean }

/**
 * The device as last reported at or before `at` (epoch ms): the newest vitals
 * and network events win. Undefined fields were never reported.
 */
export function deviceAt(events: Array<ObsMobileEvent & { ms: number }>, at: number): DeviceState {
  const out: DeviceState = {};
  for (const e of events) {
    if (e.ms > at) break;
    const f = e.fields ?? {};
    if (e.kind === "vitals") {
      out.at = e.ms;
      const facts = Object.fromEntries(vitalsFacts(f));
      out.battery = facts.Battery ?? out.battery; out.heat = facts.Heat ?? (f.thermal ? undefined : out.heat);
      out.memoryFree = facts["Memory free"] ?? out.memoryFree; out.appMemory = facts["App memory"] ?? out.appMemory;
      out.lowMemory = f.memory_low === "true"; out.storageFree = facts["Storage free"] ?? out.storageFree;
    }
    if (e.kind === "network") { out.offline = f.network_online === "false"; out.network = out.offline ? "Offline" : network(f.network_type) || out.network; }
    if (e.kind === "request" && f.network_type && !out.offline) out.network = network(f.network_type);
    if (e.kind === "memory_warning") out.lowMemory = true;
  }
  return out;
}

/** Spells with no network, from the network events, clipped to the session. */
export function offlineRanges(events: Array<ObsMobileEvent & { ms: number }>, end: number): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  let since: number | null = null;
  for (const e of events) {
    if (e.kind !== "network") continue;
    const off = e.fields?.network_online === "false";
    if (off && since === null) since = e.ms;
    else if (!off && since !== null) { out.push([since, e.ms]); since = null; }
    else if (!off && since === null) {
      const lasted = num(e.fields?.offline_ms);
      if (lasted) out.push([e.ms - lasted, e.ms]);
    }
  }
  if (since !== null) out.push([since, end]);
  return out;
}

export interface FailureContext { event: ObsMobileEvent & { ms: number }; device: DeviceState; before: Array<ObsMobileEvent & { ms: number }>; failedCallsBefore: number }

/**
 * Where the session first went wrong (a crash, ANR, error or failed call),
 * the device's state then, and the last five things the user did or saw
 * before it: what a support engineer asks first.
 */
export function firstFailure(events: Array<ObsMobileEvent & { ms: number }>): FailureContext | null {
  const at = events.findIndex((e) => isError(e) || isFailedCall(e));
  if (at < 0) return null;
  const event = events[at];
  const before = events.slice(0, at).filter((e) => e.kind === "action" || e.kind === "screen" || e.kind === "request").slice(-5);
  return { event, device: deviceAt(events, event.ms), before, failedCallsBefore: events.slice(0, at).filter(isFailedCall).length };
}

/** How the session ended, from the last exit, crash or ANR it sent. */
export function endingOf(events: ObsMobileEvent[]): { text: string; tone: "bad" | "warn" | "ok" } | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i];
    if (e.kind === "exit") {
      const r = e.fields?.exit_reason;
      return { text: exitReason(r) || "The app exited", tone: r === "crash" || r === "crash_native" || r === "anr" || r === "low_memory" ? "bad" : r === "user_requested" || r === "excessive_resource_usage" ? "warn" : "ok" };
    }
    if (e.kind === "crash") return { text: `Crashed: ${e.detail || e.message || "the app stopped"}`, tone: "bad" };
    if (e.kind === "anr") return { text: "Stopped responding (ANR)", tone: "bad" };
  }
  return null;
}

export interface CallSummary { calls: number; failed: number; slow: number; p50?: number; worst?: ObsMobileEvent }

/** The session's calls in short: how many failed, how many took over 3 s, the median, the slowest. */
export function callSummary(events: ObsMobileEvent[]): CallSummary {
  const calls = events.filter((e) => e.kind === "request");
  const times = calls.map((e) => e.duration_ms).filter((v): v is number => typeof v === "number").sort((a, b) => a - b);
  const worst = calls.reduce<ObsMobileEvent | undefined>((w, e) => (e.duration_ms ?? 0) > (w?.duration_ms ?? -1) ? e : w, undefined);
  return { calls: calls.length, failed: calls.filter(isFailedCall).length, slow: times.filter((v) => v >= 3000).length, p50: times.length ? times[Math.floor((times.length - 1) / 2)] : undefined, worst };
}
