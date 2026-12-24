import { useMemo, useRef, useState, type PointerEvent } from "react";
import { rangeBounds, spansDays } from "../domain/observabilityQuery.ts";
import { durationScale, inBox, slowest, standouts, type ScatterBox, type ScatterTrace } from "../domain/traceScatter.ts";
import { ms } from "./observabilityShared.tsx";

const TICKS = 5;
type Corner = { x: number; y: number };

/** Every listed request by when it started and how long it took. Dragging a box lists only those inside and says what sets them apart. */
export function TraceScatter({ traces, range, box, onBox, onTrace }: { traces: ScatterTrace[]; range: string; box: ScatterBox | null; onBox: (box: ScatterBox | null) => void; onTrace: (id: string) => void }) {
  const area = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ a: Corner; b: Corner } | null>(null);
  const scale = useMemo(() => durationScale(traces.map((t) => t.duration_ms)), [traces]);
  const { from, to } = useMemo(() => {
    const starts = traces.map((t) => Date.parse(t.start)), bounds = rangeBounds(range);
    return { from: Math.min(bounds ? bounds.from * 1000 : Infinity, ...starts), to: Math.max(bounds ? bounds.to * 1000 : -Infinity, ...starts) };
  }, [traces, range]);
  const picked = useMemo(() => (box ? traces.filter((t) => inBox(t, box)) : slowest(traces)), [traces, box]);
  const apart = useMemo(() => { const set = new Set(picked); return standouts(picked, traces.filter((t) => !set.has(t))); }, [picked, traces]);
  if (traces.length < 2) return null;
  const x = (at: number) => (at - from) / Math.max(1, to - from);
  const long = spansDays(range);
  const clock = (t: number) => new Date(t).toLocaleString("en-GB", long ? { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" } : { hour: "2-digit", minute: "2-digit" });
  const corner = (e: PointerEvent): Corner => { const r = area.current!.getBoundingClientRect(); return { x: Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)), y: Math.min(1, Math.max(0, 1 - (e.clientY - r.top) / r.height)) }; };
  const down = (e: PointerEvent<HTMLDivElement>) => { if (e.button !== 0 || (e.target as Element).tagName === "BUTTON") return; e.preventDefault(); e.currentTarget.setPointerCapture(e.pointerId); const c = corner(e); setDrag({ a: c, b: c }); };
  const up = () => {
    if (!drag) return;
    const { a, b } = drag;
    setDrag(null);
    if (Math.abs(a.x - b.x) < 0.01 && Math.abs(a.y - b.y) < 0.04) { onBox(null); return; }
    onBox({ from: from + Math.min(a.x, b.x) * (to - from), to: from + Math.max(a.x, b.x) * (to - from), min: Math.min(a.y, b.y) <= 0.01 ? 0 : scale.ms(Math.min(a.y, b.y)), max: Math.max(a.y, b.y) >= 0.99 ? Infinity : scale.ms(Math.max(a.y, b.y)) });
  };
  const shape = drag ? { left: Math.min(drag.a.x, drag.b.x), right: Math.max(drag.a.x, drag.b.x), bottom: Math.min(drag.a.y, drag.b.y), top: Math.max(drag.a.y, drag.b.y) }
    : box ? { left: Math.max(0, x(box.from)), right: Math.max(0, Math.min(1, x(box.to))), bottom: box.min ? scale.at(box.min) : 0, top: box.max === Infinity ? 1 : scale.at(box.max) } : null;
  const inside = box ? new Set(picked.map((t) => t.trace_id)) : null;
  return <section className="card obs-trace-scatter">
    <div className="obs-chart-heading"><h3>Duration of each request</h3>{box ? <button type="button" className="btn btn-secondary" onClick={() => onBox(null)}>Clear the selection</button> : <small className="muted">drag a box to compare those inside with the rest</small>}</div>
    <p className="obs-trace-apart">{box ? <><strong>{picked.length} selected.</strong> </> : null}{apart.length ? <>{box ? "Unlike the others: " : `Of the ${picked.length} slowest: `}{apart.map((s, i) => <span key={s.label}>{i ? "; " : ""}<strong>{s.inside} of {s.of}</strong> {s.label === "status" ? "failed" : <>{s.label === "resource" ? "are" : s.label === "root service" ? "enter at" : "spent most time in"} <code>{s.value}</code></>} <span className="muted">(others {s.outside} of {s.ofRest})</span></span>)}.</> : box ? "Nothing sets them apart from the others." : picked.length ? "Nothing sets the slowest requests apart from the others." : ""}</p>
    <div className="obs-trace-scatter-plot">
      <div className="obs-trace-scatter-y" aria-hidden="true">{scale.ticks.map((t) => <small key={t} style={{ bottom: `${scale.at(t) * 100}%` }}>{ms(t)}</small>)}</div>
      <div ref={area} className="obs-trace-scatter-area" onPointerDown={down} onPointerMove={(e) => { if (drag) setDrag({ ...drag, b: corner(e) }); }} onPointerUp={up} onPointerCancel={() => setDrag(null)}>
        {scale.ticks.map((t) => <i key={t} style={{ bottom: `${scale.at(t) * 100}%` }} aria-hidden="true" />)}
        {traces.map((t) => <button key={t.trace_id} type="button" tabIndex={-1} className={`${t.errors ? "is-error" : ""}${inside && !inside.has(t.trace_id) ? " is-out" : ""}`} style={{ left: `${x(Date.parse(t.start)) * 100}%`, bottom: `${scale.at(t.duration_ms) * 100}%` }}
          title={`${t.root_name || t.root_service} · ${ms(t.duration_ms)}${t.errors ? " · failed" : ""} · ${clock(Date.parse(t.start))}`} aria-label={`Open the request ${t.root_name || t.root_service}, ${ms(t.duration_ms)}`} onClick={() => onTrace(t.trace_id)} />)}
        {shape && <span className="obs-trace-scatter-box" style={{ left: `${shape.left * 100}%`, width: `${(shape.right - shape.left) * 100}%`, bottom: `${shape.bottom * 100}%`, height: `${(shape.top - shape.bottom) * 100}%` }} aria-hidden="true" />}
      </div>
      <div className="obs-trace-scatter-x" aria-hidden="true">{Array.from({ length: TICKS }, (_, i) => (i + 0.5) / TICKS).map((p) => <small key={p} style={{ left: `${p * 100}%` }}>{clock(from + p * (to - from))}</small>)}</div>
    </div>
  </section>;
}
