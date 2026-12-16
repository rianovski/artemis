// A CronJob's every run reports under its own name (the job plus the scheduled
// minute), so a busy schedule fills the profiling list with one-off rows. The
// overview reads them as one job: its CPU lines are added up per instant, and
// opening it goes to the latest run, the one with a profile to look at.
import type { ObsSeries } from "../api/observability.ts";

const CRON_RUN = /-\d{8,}$/;

export interface ProfiledRow {
  /** What the row reads as: the service, or the job without its run suffix. */
  name: string;
  /** The profiled names behind the row, latest run last. */
  members: string[];
  /** The service a click opens: itself, or the job's latest run. */
  open: string;
  kind: string;
}

export function jobOf(name: string, kind: string | undefined): string {
  return kind === "job" || (kind === undefined && CRON_RUN.test(name)) ? name.replace(CRON_RUN, "") || name : name;
}

/** One row per service, with a CronJob's runs folded into the job. */
export function profiledRows(services: readonly string[], kinds: Record<string, string>): ProfiledRow[] {
  const byName = new Map<string, ProfiledRow>();
  for (const service of services) {
    const kind = kinds[service] ?? (CRON_RUN.test(service) ? "job" : "application");
    const name = jobOf(service, kind);
    const row = byName.get(name) ?? { name, members: [], open: service, kind };
    row.members.push(service);
    byName.set(name, row);
  }
  for (const row of byName.values()) {
    // The run suffix is minutes since the epoch: the biggest is the latest.
    row.members.sort((a, b) => Number(a.match(CRON_RUN)?.[0].slice(1) ?? 0) - Number(b.match(CRON_RUN)?.[0].slice(1) ?? 0) || a.localeCompare(b));
    row.open = row.members[row.members.length - 1];
  }
  return [...byName.values()];
}

/** Each row's CPU line: a job's runs added up at every instant. */
export function groupedSeries(rows: readonly ProfiledRow[], cpu: readonly ObsSeries[]): ObsSeries[] {
  const lines = new Map(cpu.map((line) => [line.name, line]));
  const out: ObsSeries[] = [];
  for (const row of rows) {
    const parts = row.members.map((m) => lines.get(m)).filter((l): l is ObsSeries => !!l);
    if (!parts.length) continue;
    if (parts.length === 1) { out.push({ name: row.name, points: parts[0].points }); continue; }
    const sum = new Map<number, number>();
    for (const line of parts) for (const p of line.points) sum.set(p.t, (sum.get(p.t) ?? 0) + p.v);
    out.push({ name: row.name, points: [...sum.entries()].sort((a, b) => a[0] - b[0]).map(([t, v]) => ({ t, v })) });
  }
  return out;
}

/** A line's average over the instants it reported. */
export function averageOf(line: ObsSeries | undefined): number {
  return line?.points.length ? line.points.reduce((sum, p) => sum + p.v, 0) / line.points.length : 0;
}
