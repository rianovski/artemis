import { useState } from "react";
import { Bug, CloudOff } from "lucide-react";
import type { ObsRum } from "../api/observability.ts";
import { ago } from "../domain/errorInbox.ts";
import { hitShare, problemPlace } from "../domain/rumProblems.ts";
import { Spark } from "./ObservabilityApm.tsx";
import { useObsNav } from "./observabilityEntity.tsx";

const SHOWN = 6;
const whole = (n: number) => Math.round(n).toLocaleString("en-GB");
const percent = (n: number) => (n < 1 ? "<1%" : `${Math.round(n)}%`);

/** What breaks for visitors: the same error or failing request once, those that hit most visitors first. */
export function RumProblems({ data, visitors, total, onTrace }: { data: ObsRum; visitors: number; total: number; onTrace: (id: string) => void }) {
  const nav = useObsNav();
  const [all, setAll] = useState(false);
  const problems = data.problems ?? [];
  if (!problems.length) return null;
  const counted = problems.reduce((sum, p) => sum + p.count, 0);
  const shown = all ? problems : problems.slice(0, SHOWN);
  const most = Math.max(...problems.map((p) => p.sessions || p.count));
  return <section className="card obs-rum-problems">
    <div className="obs-chart-heading"><h3>What breaks for visitors <small className="muted"> · same problem counted once, most visitors first</small></h3></div>
    <ol>{shown.map((p) => {
      const share = hitShare(p, visitors), place = problemPlace(p, data.browsers ?? []), bad = p.kind === "request" && (p.status ?? 0) >= 500;
      return <li key={`${p.kind}/${p.app}/${p.name}/${p.status}`} className={bad ? "is-bad" : undefined}>
        <span className="obs-rum-problem-icon" title={p.kind === "exception" ? "JavaScript error" : "Failed request"}>{p.kind === "exception" ? <Bug size={16} aria-label="JavaScript error" /> : <CloudOff size={16} aria-label="Failed request" />}</span>
        <div className="obs-rum-problem-what">
          <code title={p.name}>{p.name}</code>{p.status ? <span className={`obs-web-status${p.status >= 500 ? " is-bad" : " is-warn"}`}>{p.status}</span> : null}
          <small className="muted">{[data.apps.length > 1 ? p.app : "", place, `last ${ago(p.last_seen, Date.now())}`].filter(Boolean).join(" · ")}</small>
          <span className="obs-rum-problem-bar" aria-hidden="true"><i style={{ width: `${((p.sessions || p.count) / most) * 100}%` }} /></span>
        </div>
        <Spark points={p.points} />
        <div className="obs-rum-problem-count"><strong>{p.sessions ? `${whole(p.sessions)} ${p.sessions === 1 ? "visitor" : "visitors"}` : `${whole(p.count)} times`}</strong><small className="muted">{p.sessions ? `${share === null ? "" : `${percent(share)} · `}${whole(p.count)} times` : "no session ID"}</small></div>
        <div className="obs-rum-problem-open">
          {p.session && nav && <button type="button" className="btn btn-secondary" onClick={() => nav.view("rum-explorer", { session: p.session, sessionApp: p.app, sessionAt: Date.parse(p.last_seen) })}>Session</button>}
          {p.trace_id && <button type="button" className="btn btn-secondary" onClick={() => onTrace(p.trace_id!)}>Trace</button>}
        </div>
      </li>; })}</ol>
    {problems.length > SHOWN && <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all ${problems.length}`}</button>}
    {total > counted && <p className="muted obs-rum-problems-note">These cover {whole(counted)} of {whole(total)} errors and failed requests, the latest first.</p>}
  </section>;
}
