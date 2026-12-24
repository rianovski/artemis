// Security › Signals › Attack path: what the drawing and its texts need from
// the paths the server joined (insight/api/.../artemis/siem_path.go).

import type { ObsSiemPath, ObsSiemPathMove, ObsSiemPathTarget, ObsSiemSignal } from "../api/observability.ts";

export interface PathStep {
  /** 1 for the first signal of the path. */
  n: number;
  signal: ObsSiemSignal;
  /** The target's place among the path's targets: its lane. */
  lane: number;
  /** Seconds since the step before, 0 for the first. */
  after: number;
}

/** A move as drawn: from the step it left to the step it arrived at. */
export interface PathLink { move: ObsSiemPathMove; from: PathStep; to: PathStep }

const at = (iso: string) => new Date(iso).getTime();

/** The path's signals in the order they first fired. */
export function pathSteps(path: ObsSiemPath, signals: ReadonlyArray<ObsSiemSignal>): PathStep[] {
  const byId = new Map(signals.map((s) => [s.id, s]));
  const steps = path.targets.flatMap((t, lane) => t.signals.flatMap((id) => { const signal = byId.get(id); return signal ? [{ signal, lane }] : []; }));
  steps.sort((a, b) => at(a.signal.first_seen) - at(b.signal.first_seen) || a.lane - b.lane || a.signal.id - b.signal.id);
  return steps.map((s, i) => ({ ...s, n: i + 1, after: i ? Math.round((at(s.signal.first_seen) - at(steps[i - 1].signal.first_seen)) / 1000) : 0 }));
}

/** Where each move starts and lands: the last step on the target it left, and the signal on the next that shows it. */
export function pathLinks(path: ObsSiemPath, steps: ReadonlyArray<PathStep>): PathLink[] {
  const lane = new Map(path.targets.map((t, i) => [t.key, i]));
  return path.moves.flatMap((move) => {
    const to = steps.find((s) => s.lane === lane.get(move.to) && at(s.signal.first_seen) >= at(move.at));
    const from = to && [...steps].reverse().find((s) => s.lane === lane.get(move.from) && s.n < to.n);
    return from && to ? [{ move, from, to }] : [];
  });
}

/** "45 s", "6 min", "2 h 10 min", "1 d 3 h". */
export function span(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s} s`;
  const min = Math.round(s / 60);
  if (min < 60) return `${min} min`;
  const h = Math.floor(min / 60);
  if (h < 24) return min % 60 ? `${h} h ${min % 60} min` : `${h} h`;
  return h % 24 ? `${Math.floor(h / 24)} d ${h % 24} h` : `${h / 24} d`;
}

/** How long the path took, from its first signal to the last new one. */
export const pathSpan = (steps: ReadonlyArray<PathStep>): string => (steps.length ? span((at(steps[steps.length - 1].signal.first_seen) - at(steps[0].signal.first_seen)) / 1000) : "");

/** "web-frontend to orders-db in 24 min": where it began, and the newest target it reached. */
export function pathTitle(path: ObsSiemPath, steps: ReadonlyArray<PathStep>): string {
  const first = path.targets[0], last = path.targets[path.targets.length - 1];
  // A command sent through Azure lands on the machine of the same name.
  const from = first.kind === "cloud" && first.name === last.name ? "Azure" : first.name;
  return `${from} to ${last.name} in ${span((at(last.from) - at(first.from)) / 1000)}${steps.length ? "" : " (signals not shown)"}`;
}

/** Whether a move is seen happening, or only fits: a shared account or an ordinary connection. */
export const moveIsStrong = (move: Pick<ObsSiemPathMove, "evidence">): boolean => move.evidence === "login" || move.evidence === "source" || move.evidence === "machine";

/** Why one target follows another, as one sentence. */
export function moveText(move: ObsSiemPathMove, targets: ReadonlyArray<ObsSiemPathTarget>): string {
  const source = targets.find((t) => t.key === move.from), to = targets.find((t) => t.key === move.to);
  const from = source?.name ?? move.from;
  switch (move.evidence) {
    case "login": return `Came from ${move.detail}, the address of ${source?.kind === "host" ? "" : "a pod of "}${from}.`;
    case "node": return `Came from ${move.detail}, the node ${from} runs on. Other pods on that node share the address.`;
    case "machine":
      if (source?.kind === "cloud") return `Has the name of the Azure resource ${from}, which was acted on through Azure first.`;
      return source?.kind === "database" ? `Is the server under the database ${from}.` : to?.kind === "database" ? `Is the database on ${from}.` : `Is the same machine as ${from}.`;
    case "source": return `Reached from ${move.detail}, the internet address that also reached ${from}.`;
    case "account": return `Used the account ${move.detail}, seen on ${from} before.`;
    case "flow": return `${from} opens connections to it. That may be normal traffic: check the signals themselves.`;
    default: return `Linked to ${from}.`;
  }
}

export const MOVE_LABELS: Record<string, string> = { login: "address match", node: "node address", machine: "same machine", source: "same source", account: "same account", flow: "connection" };
