// Universal Service Monitoring list: which workloads to show and in what order.
// Default order is the one an on-call reads first: failing, then busiest.
import type { ObsUniversalService } from "../api/observability.ts";

export type UsmShow = "untraced" | "errors";
export type UsmSort = "rps" | "errors" | "mean" | "name";

/** 1% 5xx or more counts as failing, the threshold errorState colours as a warning. */
export const failing = (s: ObsUniversalService) => (s.error_pct ?? 0) >= 1;

export function usmCounts(list: ObsUniversalService[]): Record<UsmShow, number> {
  return { untraced: list.filter((s) => !s.traced).length, errors: list.filter(failing).length };
}

export function shapeUsm(list: ObsUniversalService[], f: { q?: string; show?: UsmShow; sort?: UsmSort; dir?: 1 | -1 }): ObsUniversalService[] {
  const needle = (f.q ?? "").trim().toLowerCase();
  const kept = list.filter((s) => (!f.show || (f.show === "untraced" ? !s.traced : failing(s)))
    && (!needle || `${s.namespace}/${s.workload}`.toLowerCase().includes(needle)));
  const name = (a: ObsUniversalService, b: ObsUniversalService) => a.workload.localeCompare(b.workload) || a.namespace.localeCompare(b.namespace);
  if (!f.sort) return kept.sort((a, b) => (b.error_pct ?? -1) - (a.error_pct ?? -1) || (b.rps ?? -1) - (a.rps ?? -1) || name(a, b));
  if (f.sort === "name") return kept.sort((a, b) => (f.dir ?? 1) * name(a, b));
  const dir = f.dir ?? -1;
  const v = (s: ObsUniversalService) => (f.sort === "rps" ? s.rps : f.sort === "errors" ? s.error_pct : s.mean_ms);
  return kept.sort((a, b) => {
    const va = v(a), vb = v(b);
    if ((va === null) !== (vb === null)) return va === null ? 1 : -1;
    return dir * ((va ?? 0) - (vb ?? 0)) || name(a, b);
  });
}
