import { spreadFinding, spreadGroups, type SpreadBreakdown } from "../domain/issueSpread.ts";
import type { ObsIssueTraffic, ObsVersion } from "../api/observability.ts";
import { useObsNav } from "./observabilityEntity.tsx";

const LABELS: Record<string, string> = { version: "Version", env: "Env", pod: "Pod", route: "Route" };
const PLURAL: Record<string, string> = { version: "versions", env: "environments", pod: "pods", route: "routes" };
const NOUN: Record<string, string> = { version: "version", env: "environment", pod: "pod", route: "route" };
const NEXT: Record<string, string> = {
  version: "Look at what changed in this version, or go back to the one before it.",
  pod: "The same code runs well on the other pods: look at this pod's node, its resources and what it is connected to.",
  env: "Compare this environment's settings and dependencies with the others.",
  route: "Look at what only this route does.",
};
const pct = (v: number) => (v > 0 && v < 0.01 ? "<1%" : v < 1 && v > 0.99 ? ">99%" : `${Math.round(v * 100)}%`);

/** What sets the failed requests apart, in a sentence: the release they came with and the value they gather on. */
export function SpreadCard({ breakdowns, counted, traffic, release }: { breakdowns: SpreadBreakdown[]; counted?: number; traffic?: ObsIssueTraffic | null; release?: { version: ObsVersion; minutes: number } | null }) {
  const nav = useObsNav();
  const finding = spreadFinding(breakdowns, counted, traffic);
  if (!finding && !release) return null;
  const stands = finding?.kind === "stands-out" ? finding : null;
  const minutes = release ? Math.round(release.minutes) : 0;
  const about = stands?.key === "version" || release;
  return <article className={`obs-callout obs-spread-card${stands || release ? " is-bad" : ""}`}>
    <div className="obs-finding-head"><span className={`obs-chip${stands || release ? " is-bad" : ""}`}>What they share</span>
      <strong>{stands ? <>Mostly on {NOUN[stands.key]} <code>{stands.name}</code></> : release ? <>Began with version <code>{release.version.version}</code></> : "Spread like the traffic"}</strong></div>
    {stands && <div className="obs-spread-pair">
      <span>of these errors</span><i className="is-errors"><b style={{ width: `${stands.share * 100}%` }} /></i><strong>{pct(stands.share)}</strong>
      <span>of all requests</span><i><b style={{ width: `${stands.traffic * 100}%` }} /></i><strong>{pct(stands.traffic)}</strong>
    </div>}
    {release && <p>First seen {minutes < 1 ? "as" : `${minutes} min after`} <code>{release.version.version}</code> was deployed.</p>}
    {finding?.kind === "even" && !release && <p>No {finding.keys.map((k) => NOUN[k]).join(" or ")} has more of the errors than its share of requests. Look at what the {PLURAL[finding.keys[0]]} have in common: a dependency, the data, or the request itself.</p>}
    {(stands || release) && <p className="muted">{NEXT[stands?.key ?? "version"]} {about && nav?.view && <button type="button" className="obs-link" onClick={() => nav.view?.("deployments")}>Open Deployments</button>}</p>}
  </article>;
}

/** Each attribute's values by their share of the errors, with a mark where their share of all requests lies. */
export function SpreadBreakdowns({ breakdowns, counted, traffic }: { breakdowns: SpreadBreakdown[]; counted?: number; traffic?: ObsIssueTraffic | null }) {
  const groups = spreadGroups(breakdowns, counted, traffic);
  const marked = groups.some((g) => g.rows.some((r) => r.traffic !== null));
  return <>
    <div className="obs-breakdowns">{groups.map((g) => <section key={g.key} className="card obs-breakdown">
      <h4>{LABELS[g.key] ?? g.key}</h4>
      {!g.rows.length ? <p className="muted">-</p> : <ol className="obs-spread">{g.rows.slice(0, 6).map((r) => <li key={r.name}
        title={`${r.name}: ${Math.round(r.count).toLocaleString("en-GB")} errors, ${pct(r.share)} of them${r.traffic === null ? "" : `; ${pct(r.traffic)} of all requests`}`}>
        <span>{r.name}</span><strong>{pct(r.share)}</strong>
        <i><b style={{ width: `${r.share * 100}%` }} />{r.traffic !== null && <u style={{ left: `${r.traffic * 100}%` }} />}</i></li>)}</ol>}
    </section>)}</div>
    {marked && <p className="muted obs-spread-key"><i /> marks the value's share of all traced requests to this operation, failed or not.</p>}
  </>;
}
