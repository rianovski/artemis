import { useMemo } from "react";
import type { ObsMetricInfo, ObsMetricLabels } from "../api/observability.ts";
import { treemap, withRest } from "../domain/treemap.ts";

const SCOPE_COLORS: Record<string, string> = { apm: "var(--blue-500)", project: "var(--purple-500)", pod: "var(--teal-600, #0d9488)", node: "var(--orange-500, #d97706)" };
const count = (v: number) => v.toLocaleString("en-GB");
const share = (v: number, of: number) => { const p = (100 * v) / of; return p < 1 ? "<1%" : `${Math.round(p)}%`; };
// The box is drawn in percent, so one shape serves every width; phones get a taller one by CSS.
const W = 100, H = 34;
const MOST = 14;

type Tile = { key: string; value: number; metric?: ObsMetricInfo };

/** Which metrics take the most room in the store: a tile's area is its share of the active series. */
export function MetricMap({ metrics, labels, onOpen }: { metrics: ObsMetricInfo[]; labels: Record<string, string>; onOpen: (m: ObsMetricInfo) => void }) {
  const total = metrics.reduce((sum, m) => sum + (m.series ?? 0), 0);
  const groups = useMemo(() => {
    const by = new Map<string, Tile[]>();
    for (const m of metrics) if (m.series) by.set(m.scope, [...(by.get(m.scope) ?? []), { key: m.name, value: m.series, metric: m }]);
    return treemap([...by].map(([key, tiles]) => ({ key, value: tiles.reduce((sum, t) => sum + t.value, 0), tiles })), W, H);
  }, [metrics]);
  if (metrics.length < 3 || !total) return null;
  const top = [...metrics].sort((a, b) => (b.series ?? 0) - (a.series ?? 0))[0];
  return <section className="card obs-metric-map">
    <div className="obs-chart-heading"><h3>Where the series are</h3><span className="muted">{count(total)} active series</span></div>
    <p className="obs-metric-map-says"><button type="button" className="obs-link" onClick={() => onOpen(top)}><code>{top.name}</code></button> holds {share(top.series ?? 0, total)} of them.{top.kind === "histogram" ? " A histogram keeps one series per bucket for every tag combination, so its tags cost the most." : ""}</p>
    <div className="obs-metric-map-box">
      {groups.map((g) => <div key={g.item.key} className="obs-metric-map-group" role="group" aria-label={`${labels[g.item.key] ?? g.item.key}: ${count(g.item.value)} series`}
        style={{ left: `${(g.x / W) * 100}%`, top: `${(g.y / H) * 100}%`, width: `${(g.w / W) * 100}%`, height: `${(g.h / H) * 100}%`, ["--tone" as string]: SCOPE_COLORS[g.item.key] ?? "var(--text-secondary)" }}>
        {treemap(withRest<Tile>(g.item.tiles, MOST, (left, value) => ({ key: `${left.length} more`, value })), g.w, g.h).map((t, i) => {
          const m = t.item.metric;
          const style = { left: `${(t.x / g.w) * 100}%`, top: `${(t.y / g.h) * 100}%`, width: `${(t.w / g.w) * 100}%`, height: `${(t.h / g.h) * 100}%`, ["--i" as string]: i, ["--depth" as string]: `${Math.max(12, 78 - i * 9)}%` };
          const body = <span><b>{t.item.key}</b><small>{count(t.item.value)} · {share(t.item.value, total)}</small></span>;
          return m ? <button key={t.item.key} type="button" className="obs-metric-tile" style={style} title={`${m.name}: ${count(t.item.value)} series`} onClick={() => onOpen(m)}>{body}</button>
            : <div key={t.item.key} className="obs-metric-tile is-rest" style={style} title={`${t.item.key}: ${count(t.item.value)} series`}>{body}</div>;
        })}
      </div>)}
    </div>
    <div className="obs-metric-map-key">{groups.map((g) => <span key={g.item.key} style={{ ["--tone" as string]: SCOPE_COLORS[g.item.key] ?? "var(--text-secondary)" }}><i aria-hidden="true" />{labels[g.item.key] ?? g.item.key} <b>{share(g.item.value, total)}</b></span>)}</div>
  </section>;
}

/** A tag with this many values is often an id, and every value makes series of its own. */
const MANY = 100;

/** Which tag makes the series: the number of values each one has. */
export function TagShare({ data, series, histogram }: { data: ObsMetricLabels; series: number; histogram: boolean }) {
  const rows = data.labels.map((name) => ({ name, n: data.counts?.[name] ?? data.values[name]?.length ?? 0 })).filter((r) => r.n > 0).sort((a, b) => b.n - a.n || a.name.localeCompare(b.name));
  if (rows.length < 2) return null;
  const top = rows[0];
  return <section className="obs-tag-share">
    <h4 className="obs-subhead">What makes the series</h4>
    <p className="muted">{top.n > 1 ? <><code>{top.name}</code> has the most values. {top.n >= MANY ? "That many is often an id: leave it out where the metric is sent, unless someone filters by it." : `Its ${count(series)} series are the combinations of these that are active${histogram ? ", once per bucket" : ""}.`}</> : "Every tag has one value."}</p>
    <div className="obs-tag-share-rows">{rows.slice(0, 8).map((r, i) => <div key={r.name} className={r.n >= MANY ? "is-warn" : ""}><code title={r.name}>{r.name}</code><span aria-hidden="true"><i style={{ width: `${(r.n / top.n) * 100}%`, ["--i" as string]: i }} /></span><b>{count(r.n)}</b></div>)}</div>
  </section>;
}
