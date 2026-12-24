import { useMemo, useState } from "react";
import type { ObservabilityApi, ObsSloBudget, ObsSloRow, ObsWorkspace } from "../api/observability.ts";
import { budgetBurn, budgetSentence, type BudgetKind } from "../domain/sloBudget.ts";
import { Skeleton } from "../components/Skeleton.tsx";
import { Segmented } from "./observabilityKit.tsx";
import { LoadError, usePageData } from "./observabilityShared.tsx";

const KINDS = [["availability", "Failed requests"], ["latency", "Slow requests"]] as const;
const W = 1000, H = 150;
const time = (t: number, options: Intl.DateTimeFormatOptions) => new Date(t * 1000).toLocaleString("en-GB", options);
const day = (t: number) => time(t, { weekday: "short", day: "2-digit", month: "short" });
const clock = (t: number) => time(t, { hour: "2-digit", minute: "2-digit" });
const between = (from: number, to: number) => (day(from) === day(to) ? `on ${day(from)}, ${clock(from)} to ${clock(to)}` : `from ${day(from)} ${clock(from)} to ${day(to)} ${clock(to)}`);
const share = (v: number) => `${v > 0 && v < 0.01 ? "<1" : Math.round(v * 100)}%`;

/** A service's error budget over its window: what was left, and which hours took it. */
export function SloBudgetChart({ api, workspace, row }: { api: ObservabilityApi; workspace: ObsWorkspace; row: ObsSloRow }) {
  const t = row.target;
  const { data, error } = usePageData<ObsSloBudget>(() => api.sloBudget(workspace.cluster, workspace.project, row.service),
    [api, workspace.cluster, workspace.project, row.service, t.availability_target, t.latency_target, t.latency_threshold_ms, t.window_days]);
  // Opens on the objective in worse shape.
  const [kind, setKind] = useState<BudgetKind>((row.latency_budget_left ?? 1) < (row.availability_budget_left ?? 1) ? "latency" : "availability");
  const [at, setAt] = useState<number | null>(null);
  const burn = useMemo(() => (data ? budgetBurn(data, kind) : null), [data, kind]);
  return <section className="card obs-budget">
    <div className="obs-chart-heading"><h4>Where the budget went</h4><Segmented label="Objective" value={kind} onChange={(k) => { setKind(k); setAt(null); }} options={KINDS} /></div>
    {error ? <LoadError message={error} /> : !burn || !data ? <Skeleton lines={4} /> : !burn.steps.length ? <p className="muted obs-empty">No requests in this window.</p> : (() => {
      const { steps, event: marked } = burn;
      const from = steps[0].from, to = steps[steps.length - 1].to;
      const x = (v: number) => ((v - from) / (to - from)) * W;
      const y = (left: number) => (1 - Math.max(0, Math.min(1, left))) * H;
      const line = `M0 0 ${steps.map((s) => `L${x(s.to).toFixed(1)} ${y(s.left).toFixed(1)}`).join(" ")}`;
      const top = Math.max(...steps.map((s) => s.spent), 1e-9);
      const sentence = budgetSentence(burn, between);
      const shown = at === null ? null : steps[at];
      const left = steps[steps.length - 1].left;
      return <>
        <p className="obs-budget-says">{sentence}{burn.outAt !== null && <> <strong className="is-bad">Nothing was left from {day(burn.outAt)}, {clock(burn.outAt)}.</strong></>}</p>
        <div className="obs-budget-plot" key={kind} role="img" aria-label={`${sentence} ${left <= 0 ? "The budget is spent." : `${share(left)} of the budget is left.`}`} onMouseLeave={() => setAt(null)}>
          <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden="true">
            {marked && <rect className="obs-budget-mark" x={x(marked.from)} width={Math.max(4, x(marked.to) - x(marked.from))} y={0} height={H} />}
            <path className={`obs-budget-area${left <= 0 ? " is-bad" : left < 0.25 ? " is-warn" : ""}`} d={`${line} L${W} ${H} L0 ${H} Z`} />
            <path className={`obs-budget-line${left <= 0 ? " is-bad" : left < 0.25 ? " is-warn" : ""}`} d={line} pathLength={1} />
            {shown && <line className="obs-budget-cursor" x1={x(shown.to)} x2={x(shown.to)} y1={0} y2={H} />}
          </svg>
          <span className="obs-budget-y" aria-hidden="true"><i>100%</i><i>50%</i><i>0%</i></span>
        </div>
        <div className="obs-budget-bars" onMouseLeave={() => setAt(null)} aria-hidden="true">
          {steps.map((s, i) => <span key={s.to} className={`${marked && s.from >= marked.from && s.to <= marked.to ? "is-event" : ""}${at === i ? " is-on" : ""}`}
            style={{ left: `${(x(s.from) / W) * 100}%`, width: `calc(${((s.to - s.from) / (to - from)) * 100}% - 1px)` }} onMouseEnter={() => setAt(i)}><i style={{ height: `${s.spent > 0 ? Math.max(4, (s.spent / top) * 100) : 0}%`, ["--i" as string]: i }} /></span>)}
        </div>
        <div className="obs-budget-axis" aria-hidden="true">{[0, 0.25, 0.5, 0.75].map((k) => <span key={k}>{day(from + (to - from) * k)}</span>)}<span>now</span></div>
        <p className="muted obs-budget-read">{shown ? <><strong>{day(shown.from)}, {clock(shown.from)} to {clock(shown.to)}</strong>: {Math.round(shown.bad).toLocaleString("en-GB")} of {Math.round(shown.requests).toLocaleString("en-GB")} requests {kind === "availability" ? "failed" : "were slow"}, {share(shown.spent)} of the budget; {shown.left <= 0 ? "none" : share(shown.left)} left after.</>
          : <>Line: budget left, counted from the start of the {t.window_days}-day window. Bars: what each {data.step_seconds / 3600} h took. Point at a bar for its numbers.</>}</p>
      </>;
    })()}
  </section>;
}
