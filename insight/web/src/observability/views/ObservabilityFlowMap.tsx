import { useEffect, useMemo, useRef, useState } from "react";
import { Icon, type IconName } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsTraceFlow } from "../api/observability.ts";
import { FLOW_BOX_H, FLOW_BOX_W, layoutFlow, type FlowBox } from "../domain/observabilityFlow.ts";
import { smoothPath } from "../domain/observabilityGraph.ts";
import { ms, serviceColor, LoadError } from "./observabilityShared.tsx";

const short = (text: string, length: number) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);
const ICONS: Record<string, IconName> = { service: "service", db: "database", queue: "queue", http: "globe", group: "link" };

function boxLine(box: FlowBox): string {
  if (box.members.length > 1) return short(box.members.map((m) => m.name).join(", "), 30);
  return `${box.spans} ${box.spans === 1 ? "span" : "spans"}, avg ${ms(box.avgMs)}`;
}

/** Datadog's Flow Map, from the sampled traces rather than from all traffic. */
export function FlowMap({ flow, error, onService }: { flow: ObsTraceFlow | null; error: string | null; onService: (name: string) => void }) {
  const [closed, setClosed] = useState(false);
  const [grouped, setGrouped] = useState(true);
  const [zoom, setZoom] = useState<number | null>(null);
  const [hover, setHover] = useState<string | null>(null);
  const [open, setOpen] = useState<FlowBox | null>(null);
  const canvas = useRef<HTMLDivElement>(null);
  const [room, setRoom] = useState(0);
  useEffect(() => {
    const element = canvas.current;
    if (!element) return;
    setRoom(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => setRoom(element.clientWidth));
    watcher.observe(element);
    return () => watcher.disconnect();
  }, [closed, flow === null]);
  const layout = useMemo(() => (flow ? layoutFlow(flow.nodes, flow.edges, grouped) : null), [flow, grouped]);
  const place = useMemo(() => new Map(layout?.boxes.map((b) => [b.id, b]) ?? []), [layout]);
  const sampled = flow?.sampled ?? 0;
  const widest = Math.max(1, ...(layout?.links ?? []).map((l) => l.traces));
  const near = useMemo(() => {
    if (!hover || !layout) return null;
    const ids = new Set([hover]);
    for (const l of layout.links) { if (l.from === hover) ids.add(l.to); if (l.to === hover) ids.add(l.from); }
    return ids;
  }, [hover, layout]);
  const fit = layout && room ? Math.max(0.55, Math.min(1, (room - 16) / layout.width)) : 1;
  const scale = zoom ?? fit;
  return <section className="card obs-flow" aria-label="Flow Map">
    <div className="obs-flow-head">
      <button type="button" className="obs-flow-toggle" aria-expanded={!closed} onClick={() => setClosed(!closed)}>{closed ? "▸" : "▾"} Flow Map</button>
      <small>{flow ? (sampled === flow.matched ? `the latest ${sampled} traces` : `${sampled} of the latest ${flow.matched} traces`) : "Reading the traces…"}</small>
      {!closed && <>
        <label className="obs-check"><input type="checkbox" checked={grouped} onChange={(e) => { setGrouped(e.target.checked); setOpen(null); }} /> Grouped</label>
        <span className="obs-flow-key"><i className="is-error" /> Error</span>
        <span className="obs-flow-key"><i className="is-inferred" /> Inferred</span>
        <span className="obs-graph-tools">
          <button type="button" aria-label="Zoom out" onClick={() => setZoom(Math.max(0.4, scale - 0.15))}>−</button>
          <button type="button" aria-label="Fit to width" title="Fit to width" onClick={() => setZoom(null)}>⊡</button>
          <button type="button" aria-label="Zoom in" onClick={() => setZoom(Math.min(1.6, scale + 0.15))}>+</button>
        </span>
      </>}
    </div>
    {closed ? null : error ? <LoadError message={error} /> : !layout ? <div ref={canvas} className="obs-flow-canvas"><Skeleton lines={5} /></div> : !layout.boxes.length ? <p className="muted obs-empty">These traces hold no spans from this workspace.</p> : <>
      <div ref={canvas} className="obs-flow-canvas" style={{ maxHeight: 520 }} onClick={() => setOpen(null)}>
        <svg className="obs-graph-svg" width={layout.width * scale} height={layout.height * scale} viewBox={`0 0 ${layout.width} ${layout.height}`} role="img" aria-label={`Flow of ${layout.boxes.length} services across ${sampled} traces`}>
          <defs><marker id="obs-flow-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" markerUnits="userSpaceOnUse" orient="auto"><path className="obs-graph-arrow" d="M0 1 L9 5 L0 9 z" /></marker></defs>
          {layout.links.map((l) => {
            const dim = near && !(near.has(l.from) && near.has(l.to));
            const lit = hover && (l.from === hover || l.to === hover);
            const mid = l.route[Math.floor(l.route.length / 2)];
            const share = sampled ? (100 * l.traces) / sampled : 0;
            return <g key={`${l.from}>${l.to}`} opacity={dim ? 0.12 : 1}>
              <path className={`obs-graph-edge${l.errors ? " is-error" : ""}${lit ? " is-hot" : ""}`} d={smoothPath(l.route)} strokeWidth={1.25 + 4 * (l.traces / widest)} markerEnd="url(#obs-flow-arrow)"><title>{l.traces} of {sampled} traces, {l.calls} calls{l.errors ? `, ${l.errors} errors` : ""}</title></path>
              {lit && <circle className="obs-flow-pulse" r={3.5}><animateMotion dur={`${Math.max(0.9, 2.4 - 1.5 * (l.traces / widest))}s`} repeatCount="indefinite" path={smoothPath(l.route)} /></circle>}
              {mid && <text className="obs-graph-edgelabel" x={mid.x} y={mid.y - 6} textAnchor="middle">{share.toFixed(0)}%</text>}
            </g>;
          })}
          {layout.boxes.map((box) => {
            const pct = box.spans ? (100 * box.errors) / box.spans : 0;
            const tint = box.inferred ? "var(--neutral-400)" : serviceColor(box.label);
            return <g key={box.id} className={`obs-graph-node${box.inferred ? " is-inferred" : ""}${box.errors ? " is-error" : ""}${open?.id === box.id ? " is-open" : ""}`} transform={`translate(${box.x} ${box.y})`} opacity={near && !near.has(box.id) ? 0.25 : 1}
              tabIndex={0} role="button" aria-label={`${box.label}: ${box.spans} spans, ${box.errors} errors`}
              onMouseEnter={() => setHover(box.id)} onMouseLeave={() => setHover(null)} onClick={(e) => { e.stopPropagation(); setOpen(open?.id === box.id ? null : box); }}
              onKeyDown={(e) => { if (e.key === "Enter") setOpen(open?.id === box.id ? null : box); }}>
              <title>{box.members.map((m) => m.name).join(", ")}</title>
              <rect className="box" width={FLOW_BOX_W} height={FLOW_BOX_H} rx={8} />
              <rect x={10} y={14} width={34} height={34} rx={6} style={{ fill: `color-mix(in srgb, ${tint} 22%, var(--bg-card))` }} />
              <g transform="translate(18 22)"><Icon name={ICONS[box.kind] ?? "service"} /></g>
              <text x={54} y={box.errors ? 21 : 27}>{short(box.label, 24)}</text>
              <text className="sub" x={54} y={box.errors ? 37 : 44}>{boxLine(box)}</text>
              {box.errors > 0 && <text className="err" x={54} y={53}>{pct < 0.1 ? "under 0.1" : pct.toFixed(1)}% errors</text>}
            </g>;
          })}
        </svg>
      </div>
      <div className="obs-flow-foot"><span>Line width and % are the share of these traces passing through that call.</span><span>Hover to trace a path, click a box for details.</span></div>
      {open && <div className="obs-flow-pop">
        <h4>{open.label}</h4>
        <table><thead><tr><th>Service</th><th className="num">Spans</th><th className="num">Avg</th><th className="num">Errors</th></tr></thead>
          <tbody>{open.members.map((m) => <tr key={m.id}>
            <td title={m.name}>{m.inferred ? m.name : <button type="button" className="obs-link" onClick={() => { setOpen(null); onService(m.name); }}>{m.name}</button>}</td>
            <td className="num">{m.spans}</td><td className="num">{ms(m.avg_ms)}</td><td className="num">{m.errors ? `${((100 * m.errors) / (m.spans || 1)).toFixed(1)}%` : "-"}</td>
          </tr>)}</tbody></table>
      </div>}
    </>}
  </section>;
}
