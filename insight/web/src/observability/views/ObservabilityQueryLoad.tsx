import { useMemo, type CSSProperties } from "react";
import type { ObsQueryMetric } from "../api/observability.ts";
import { grewMost, loadReason, logScale, queryKey, queryNames } from "../domain/queryLoad.ts";
import { rate } from "../domain/rate.ts";
import { assignColors } from "../domain/observabilityQuery.ts";
import { SERIES_COLORS, TimeChart, ms, pct } from "./observabilityShared.tsx";

/** Queries that get a line and a colour; the rest are grey dots. */
const LINES = 6;
const WHY = {
  often: "It runs far more often than the others, so calling it less (a batch, a cache) saves more than making it faster.",
  slow: "It is slow each time rather than frequent, so open it for its plan and what it waits on.",
  both: "It is both slower and more frequent than the others.",
};
const short = (v: number | null) => (v !== null && v < 1 ? `${v.toFixed(2)} ms` : ms(v));

/** Which queries keep the databases busy, over time and by the two things that make one expensive: how often and how slow. */
export function QueryLoad({ queries, rangeKey, onOpen }: { queries: ObsQueryMetric[]; rangeKey: string; onOpen: (q: ObsQueryMetric) => void }) {
  const names = useMemo(() => queryNames(queries), [queries]);
  const busiest = useMemo(() => [...queries].sort((a, b) => (b.time_ms_per_sec ?? 0) - (a.time_ms_per_sec ?? 0)), [queries]);
  const lines = useMemo(() => busiest.filter((q) => q.trend.length > 1).slice(0, LINES).map((q) => ({ name: names.get(queryKey(q))!, points: q.trend })), [busiest, names]);
  const colors = useMemo(() => assignColors(lines.map((l) => l.name), SERIES_COLORS), [lines]);
  const dots = busiest.filter((q) => (q.calls_per_sec ?? 0) > 0 && (q.mean_ms ?? 0) > 0);
  const x = useMemo(() => logScale(dots.map((q) => q.calls_per_sec!)), [queries]);
  const y = useMemo(() => logScale(dots.map((q) => q.mean_ms!)), [queries]);
  const top = busiest[0];
  if (busiest.length < 2 || !top) return null;
  const why = loadReason(top, queries), grew = grewMost(queries);
  const name = (q: ObsQueryMetric) => <button type="button" className="obs-link" onClick={() => onOpen(q)}>{names.get(queryKey(q))}</button>;
  const peak = Math.max(...dots.map((q) => q.time_ms_per_sec ?? 0), 1e-9);
  // Along one of these every query costs the same in all: often and quick, or rare and slow.
  const equal: number[] = [];
  for (let e = Math.ceil(Math.log10(x.low * y.low)); e < Math.log10(x.high * y.high); e++) equal.push(10 ** e);
  const line = (cost: number) => {
    const a = Math.log10(x.low), b = Math.log10(x.high), c = Math.log10(y.low), d = Math.log10(y.high), k = Math.log10(cost);
    const up = (at: number) => 100 - ((k - at - c) / (d - c)) * 100;
    return { x1: 0, y1: up(a), x2: 100, y2: up(b) };
  };
  return <section className="obs-query-load" aria-label="What keeps the databases busy">
    <p className="obs-query-load-say">{name(top)} takes the most time{top.time_share_pct !== null && <>: <strong>{pct(top.time_share_pct)}</strong> of its server's query time</>}, at {short(top.mean_ms)} a call and {rate(top.calls_per_sec)} calls a second. {why && WHY[why.kind]}
      {grew && <> {grew.query === top ? "Its time" : <>The time of {name(grew.query)}</>} grew <strong>{grew.ratio >= 9.95 ? Math.round(grew.ratio) : grew.ratio.toFixed(1)}×</strong> within this range.</>}</p>
    <div className="obs-chart-grid">
      <TimeChart title="Time spent per query" hint="ms per second" series={lines} rangeKey={rangeKey} format={rate} />
      <article className="card obs-chart obs-query-map">
        <div className="obs-chart-heading"><h3>Often or slow</h3><small className="muted">bigger = more time in all</small></div>
        <div className="obs-query-map-plot">
          <div className="obs-query-map-y" aria-hidden="true">{y.ticks.map((t) => <small key={t} style={{ bottom: `${y.at(t) * 100}%` }}>{t < 1 ? `${t} ms` : ms(t)}</small>)}</div>
          <div className="obs-query-map-area">
            <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">{equal.map((c) => <line key={c} {...line(c)} vectorEffect="non-scaling-stroke" />)}</svg>
            {[...dots].reverse().map((q, i) => {
              const own = names.get(queryKey(q))!, color = lines.some((l) => l.name === own) ? colors.get(own) : undefined;
              const size = 10 + 30 * Math.sqrt((q.time_ms_per_sec ?? 0) / peak), left = x.at(q.calls_per_sec!) * 100;
              const label = `${own}: ${rate(q.calls_per_sec)} calls/s, ${short(q.mean_ms)} each`;
              return <button key={queryKey(q)} type="button" title={label} aria-label={`Open ${label}`} onClick={() => onOpen(q)}
                className={`${left > 60 ? "is-left" : ""}${q === top ? " is-top" : ""}`} style={{ left: `${left}%`, bottom: `${y.at(q.mean_ms!) * 100}%`, ["--size" as string]: `${size}px`, ["--dot" as string]: color ?? "var(--text-muted)", ["--i" as string]: Math.min(i, 20) } as CSSProperties}>
                <span aria-hidden="true">{own}</span></button>;
            })}
          </div>
          <div className="obs-query-map-x" aria-hidden="true">{x.ticks.map((t) => <small key={t} style={{ left: `${x.at(t) * 100}%` }}>{rate(t)}/s</small>)}</div>
        </div>
        <small className="muted">Up is slower per call, right is called more often. Queries on one dashed line cost the same in all.</small>
      </article>
    </div>
  </section>;
}
