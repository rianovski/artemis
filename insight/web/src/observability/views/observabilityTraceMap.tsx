import { useMemo } from "react";
import type { ObsSpan } from "../api/observability.ts";
import { traceGraph, type CriticalPath } from "../domain/observabilityCritical.ts";
import { ms } from "./observabilityShared.tsx";
import { EntityLink } from "./observabilityEntity.tsx";

// Observability phase 13.3: a trace drawn as the services it crossed, laid
// out in call layers, with the waited-on path and failing calls marked; and
// the critical path as its own list.

const COL = 290, NODE_W = 180, NODE_H = 58, ROW = 78, PAD = 16;
const durationText = (v: number) => (v < 1 ? `${v.toFixed(2)} ms` : ms(v));

type Peer = (s: ObsSpan) => { kind: string; name: string } | null;

export function TraceMap({ spans, colorOf, peerOf, critical, onSelect }: { spans: ObsSpan[]; colorOf: (s: ObsSpan) => string; peerOf: Peer; critical: CriticalPath; onSelect: (id: string) => void }) {
  const graph = useMemo(() => traceGraph(spans, peerOf, critical), [spans, peerOf, critical]);
  const spanOf = useMemo(() => new Map(spans.map((s) => [s.id, s])), [spans]);
  const at = new Map(graph.nodes.map((n) => [n.id, { x: PAD + n.layer * COL, y: PAD + n.row * ROW, n }]));
  const rows = Math.max(1, ...graph.nodes.map((n) => n.row + 1));
  const width = PAD * 2 + (graph.layers - 1) * COL + NODE_W;
  const height = PAD * 2 + (rows - 1) * ROW + NODE_H;
  const totalSelf = graph.nodes.reduce((a, n) => a + n.selfMs, 0);
  return <>
    <div className="obs-trace-map">
      <svg viewBox={`0 0 ${width} ${height}`} style={{ width: Math.max(width, 320), height }} role="img" aria-label="Services the trace passed through">
        <defs>
          <marker id="obs-tm-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="var(--neutral-500)" /></marker>
          <marker id="obs-tm-arrow-hot" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="var(--blue-600)" /></marker>
        </defs>
        {graph.edges.map((e) => {
          const a = at.get(e.from), b = at.get(e.to);
          if (!a || !b) return null;
          const forward = b.n.layer > a.n.layer;
          const x1 = a.x + NODE_W, y1 = a.y + NODE_H / 2, x2 = forward ? b.x : b.x + NODE_W / 2, y2 = forward ? b.y + NODE_H / 2 : b.y + NODE_H;
          const d = forward ? `M ${x1} ${y1} C ${x1 + 40} ${y1}, ${x2 - 40} ${y2}, ${x2} ${y2}` : `M ${x1} ${y1} C ${x1 + 50} ${y1 + 60}, ${x2} ${y2 + 40}, ${x2} ${y2}`;
          return <g key={`${e.from}->${e.to}`} className={`obs-tm-edge${e.critical ? " is-critical" : ""}${e.errors ? " is-error" : ""}`}>
            <path d={d} fill="none" markerEnd={`url(#${e.critical ? "obs-tm-arrow-hot" : "obs-tm-arrow"})`} />
            <title>{`${e.calls} call${e.calls > 1 ? "s" : ""}, ${durationText(e.ms / e.calls)} each on average${e.errors ? `, ${e.errors} failed` : ""}${e.critical ? ", on the critical path" : ""}`}</title>
            <text x={(x1 + x2) / 2} y={(y1 + y2) / 2 - 6} textAnchor="middle" className="obs-trace-map-count">{e.calls}× · {durationText(e.ms / e.calls)}</text>
          </g>;
        })}
        {graph.nodes.map((n) => {
          const p = at.get(n.id)!;
          const span = spanOf.get(n.firstSpan);
          const share = critical.total ? n.criticalMs / critical.total : 0;
          return <g key={n.id} className={`obs-tm-node${n.errors ? " is-error" : ""}`} role="button" tabIndex={0} onClick={() => onSelect(n.firstSpan)} onKeyDown={(ev) => { if (ev.key === "Enter") onSelect(n.firstSpan); }}>
            <title>{`${n.name}: ${n.spans} spans, ${n.errors} errors${n.kind === "service" ? `, ${durationText(n.selfMs)} own time, ${durationText(n.criticalMs)} on the critical path` : ""}. Click to select its first span.`}</title>
            <rect x={p.x} y={p.y} width={NODE_W} height={NODE_H} rx={8} stroke={n.kind === "service" && span ? colorOf(span) : "var(--neutral-400)"} />
            {share > 0 && <rect x={p.x + 1} y={p.y + NODE_H - 5} width={(NODE_W - 2) * share} height={4} rx={2} className="obs-tm-share" />}
            <text x={p.x + 10} y={p.y + 16} className="obs-trace-map-kind">{n.kind}</text>
            <text x={p.x + 10} y={p.y + 32} className="obs-trace-map-name">{n.name.length > 24 ? `${n.name.slice(0, 23)}…` : n.name}</text>
            <text x={p.x + 10} y={p.y + 47} className="obs-trace-map-count">{n.spans} span{n.spans > 1 ? "s" : ""}{n.errors ? ` · ${n.errors} failed` : ""}{share > 0 ? ` · ${Math.round(share * 100)}% waited` : ""}</text>
          </g>;
        })}
      </svg>
    </div>
    <p className="muted obs-tm-legend"><span className="obs-tm-key is-critical" /> the path the request waited on <span className="obs-tm-key is-error" /> calls that failed · the bar under a box is its share of the request's time</p>
    <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
      <thead><tr><th>In this trace</th><th className="num">Spans</th><th className="num">Failed</th><th className="num">Own time</th><th className="num">% exec</th><th className="num">Waited on</th><th><span className="sr-only">Select</span></th></tr></thead>
      <tbody>{[...graph.nodes].sort((a, b) => b.criticalMs - a.criticalMs || b.selfMs - a.selfMs).map((n) => <tr key={n.id}>
        <td>{n.kind === "service" ? <EntityLink entity={{ kind: "service", name: n.name }} /> : <><code>{n.name}</code> <small className="muted">{n.kind}</small></>}
</td>
        <td className="num">{n.spans}</td><td className={`num${n.errors ? " is-bad" : ""}`}>{n.errors}</td>
        <td className="num">{n.kind === "service" ? durationText(n.selfMs) : "-"}</td>
        <td className="num">{n.kind === "service" && totalSelf ? `${((100 * n.selfMs) / totalSelf).toFixed(1)}%` : "-"}</td>
        <td className="num">{n.criticalMs ? `${durationText(n.criticalMs)} (${Math.round((100 * n.criticalMs) / Math.max(critical.total, 0.001))}%)` : "-"}</td>
        <td><button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => onSelect(n.firstSpan)} aria-label={`Show the first span of ${n.name}`}>Show span</button></td>
      </tr>)}</tbody>
    </table></div>
  </>;
}

export function CriticalPathView({ spans, critical, colorOf, onSelect }: { spans: ObsSpan[]; critical: CriticalPath; colorOf: (s: ObsSpan) => string; onSelect: (id: string) => void }) {
  const spanOf = useMemo(() => new Map(spans.map((s) => [s.id, s])), [spans]);
  // Consecutive pieces of the same span read as one row.
  const rows = useMemo(() => {
    const out: Array<{ id: string; from: number; to: number; ms: number }> = [];
    for (const seg of critical.segments) {
      const last = out[out.length - 1];
      if (last && last.id === seg.id && Math.abs(last.to - seg.from) < 0.001) { last.to = seg.to; last.ms += seg.to - seg.from; }
      else out.push({ ...seg, ms: seg.to - seg.from });
    }
    return out;
  }, [critical]);
  const top = critical.byService[0];
  const heaviest = [...critical.byId.entries()].sort((a, b) => b[1] - a[1])[0];
  const heavy = heaviest ? spanOf.get(heaviest[0]) : undefined;
  if (!rows.length) return <p className="muted obs-empty">The trace has no root span to walk from.</p>;
  const total = Math.max(critical.total, 0.001);
  const start = rows[0].from;
  return <div className="obs-critical">
    <p className="obs-critical-summary">The request took <strong>{durationText(critical.total)}</strong>.
      {top && <> <strong>{Math.round(top.share * 100)}%</strong> of that was spent waiting on <EntityLink entity={{ kind: "service", name: top.service }} /></>}
      {heavy && heaviest && <>, and the single biggest piece is <button type="button" className="obs-link" onClick={() => onSelect(heavy.id)}><code>{heavy.name}</code></button> ({durationText(heaviest[1])})</>}.
      {" "}Work that ran beside this path did not make the request slower: shortening it changes nothing.</p>
    <div className="obs-critical-services">{critical.byService.slice(0, 6).map((s) => <span key={s.service} className="obs-chip">{s.service} {Math.round(s.share * 100)}%</span>)}</div>
    <ol className="obs-critical-list">{rows.map((r, i) => {
      const s = spanOf.get(r.id);
      if (!s) return null;
      return <li key={i}><button type="button" className={`obs-critical-row${s.error ? " is-error" : ""}`} onClick={() => onSelect(s.id)}>
        <span className="obs-critical-at muted">+{durationText(r.from - start)}</span>
        <span className="obs-critical-name"><span className="obs-dot" style={{ background: colorOf(s) }} />{s.service} › <code>{s.name}</code></span>
        <span className="obs-critical-track"><span style={{ left: `${((r.from - start) / total) * 100}%`, width: `${Math.max((r.ms / total) * 100, 0.5)}%`, background: colorOf(s) }} /></span>
        <span className="obs-critical-ms">{durationText(r.ms)}</span>
      </button></li>;
    })}</ol>
  </div>;
}
