import type { ObsRumProblem } from "../api/observability.ts";

type Counted = ReadonlyArray<{ name: string; count: number }>;

/** Where a problem concentrates, when that says something: a browser few visitors use, or one page. Empty otherwise. */
export function problemPlace(problem: ObsRumProblem, visitorsByBrowser: Counted): string {
  const browser = problem.browsers[0];
  const visitors = visitorsByBrowser.reduce((sum, b) => sum + b.count, 0);
  if (browser && problem.sessions >= 5 && visitors > 0) {
    const share = browser.count / problem.sessions;
    const normal = (visitorsByBrowser.find((b) => b.name === browser.name)?.count ?? 0) / visitors;
    if (share >= 0.7 && normal <= share / 2) return `${Math.round(share * 100)}% in ${browser.name}, which ${Math.round(normal * 100)}% of visitors use`;
  }
  const page = problem.pages[0];
  if (page && problem.count >= 5 && page.count / problem.count >= 0.7) return page.count === problem.count ? `Only on ${page.name}` : `Mostly on ${page.name}`;
  return "";
}

/** The share of all visitors a problem hit, 0–100; null when either is unknown. */
export function hitShare(problem: ObsRumProblem, visitors: number): number | null {
  return visitors > 0 && problem.sessions > 0 ? Math.min(100, (problem.sessions / visitors) * 100) : null;
}
