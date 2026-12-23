// The Programs column of the Runtime table. A host's row names its program; a
// pod's row counts every start of its workload, and the names come from the
// exec log in an answer of their own (security_runtime.go).
import type { ObsNameCount, ObsRuntimePrograms, ObsRuntimeRow } from "../api/observability.ts";
import { isAbsolute, rangeBounds } from "./observabilityQuery.ts";

/** Programs shown before "+N more". */
const FEW = 3;

export interface RowPrograms {
  shown: ObsNameCount[];
  /** Behind "+N more". */
  rest: ObsNameCount[];
  /** Started too, but not named by the answer. */
  unnamed: number;
}

/** Whether a row's programs have to be read: a host's row carries its own. */
export const needsNames = (rows: readonly ObsRuntimeRow[] | undefined): boolean => Boolean(rows?.some((r) => !r.binary && r.workload));

/**
 * What the container runtime starts in a pod by itself: the sandbox's /pause,
 * and runc, which runs from a memory file while it sets up a process (a health
 * check, someone's exec). The agent raises TD-007 for any other program run
 * from memory.
 */
export const byRuntime = (program: string): boolean => program === "/pause" || /^\/proc\/self\/fd\/\d+$/.test(program);

/** What a row's workload started, most first and the container runtime's own last; null when none of it was logged. */
export function programsOf(row: Pick<ObsRuntimeRow, "namespace" | "workload">, names: ObsRuntimePrograms): RowPrograms | null {
  const found = names.workloads.find((w) => w.namespace === row.namespace && w.workload === row.workload);
  if (!found?.programs.length) return null;
  const programs = [...found.programs].sort((a, b) => Number(byRuntime(a.name)) - Number(byRuntime(b.name)));
  const unnamed = found.more ?? 0;
  // "+1 more" would take the room of the one program it hides.
  const few = programs.length + unnamed === FEW + 1 ? FEW + 1 : FEW;
  return { shown: programs.slice(0, few), rest: programs.slice(few), unnamed };
}

/** The time the names cover, for a sentence: "the last 24 hours". */
export function namesCover(names: ObsRuntimePrograms, range: string): string {
  const minutes = Math.round(names.window_seconds / 60);
  const last = `the last ${minutes === 60 ? "hour" : minutes % 60 ? `${minutes} minutes` : `${minutes / 60} hours`}`;
  if (!isAbsolute(range)) return last;
  const bounds = rangeBounds(range);
  return bounds && bounds.to - bounds.from > names.window_seconds ? `${last} of this range` : "this range";
}

/** What the table's filter and sorting read for a row, the hidden programs included. */
export function programsText(row: ObsRuntimeRow, names: ObsRuntimePrograms | null): string | undefined {
  if (row.binary) return row.new ? `${row.binary} New` : row.binary;
  const found = names && programsOf(row, names);
  return found ? [...found.shown, ...found.rest].map((p) => p.name).join(" ") : undefined;
}
