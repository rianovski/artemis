import { useEffect, useMemo, useRef, useState } from "react";
import { callGraph, splitFunctionName, type FlameData } from "../domain/observabilityProfile.ts";
import { layoutGraph, smoothPath } from "../domain/observabilityGraph.ts";
import { profileValue } from "./observabilityFlame.tsx";

const BOX_W = 208;
const BOX_H = 66;
const START = 25;
const MORE = 80;

const clip = (text: string, length: number) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);
const leftClip = (text: string, length: number) => (text.length > length ? `…${text.slice(text.length - length + 1)}` : text);
const pct = (value: number, total: number) => { const p = (100 * value) / (total || 1); return p >= 10 ? `${p.toFixed(0)}%` : p >= 0.1 ? `${p.toFixed(1)}%` : "0%"; };

/**
 * Who calls whom, top to bottom, heaviest functions only. The tint follows a
 * function's own time and the bar along its foot its total, as in Datadog.
 */
export function CallGraph({ data, unit, perMinute, selected, onSelect }: { data: FlameData; unit: string; perMinute: number; selected: string | null; onSelect: (name: string) => void }) {
  const [all, setAll] = useState(false);
  const [needle, setNeedle] = useState("");
  const [zoom, setZoom] = useState<number | null>(null);
  const [focus, setFocus] = useState<string | null>(null);
  const [hover, setHover] = useState<string | null>(null);
  const canvas = useRef<HTMLDivElement>(null);
  const [room, setRoom] = useState(0);
  useEffect(() => { setFocus(null); }, [data]);
  useEffect(() => {
    const element = canvas.current;
    if (!element) return;
    setRoom(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => setRoom(element.clientWidth));
    watcher.observe(element);
    return () => watcher.disconnect();
  }, []);
  const graph = useMemo(() => callGraph(data, all ? MORE : START, focus), [data, all, focus]);
  const drawn = useMemo(() => layoutGraph(graph.nodes.map((n) => ({ id: n.name, width: BOX_W, height: BOX_H })),
    graph.edges.map((e) => ({ from: e.from, to: e.to, weight: Math.max(1, Math.round((100 * e.value) / (data.total || 1))) })), { direction: "TB", nodeGap: 22, rankGap: 54 }), [graph, data.total]);
  const maxSelf = Math.max(1, ...graph.nodes.map((n) => n.self));
  const maxTotal = Math.max(1, ...graph.nodes.map((n) => n.total));
  const maxEdge = Math.max(1, ...graph.edges.map((e) => e.value));
  const match = needle.trim().toLowerCase();
  const near = useMemo(() => {
    if (!hover) return null;
    const ids = new Set([hover]);
    for (const e of graph.edges) { if (e.from === hover) ids.add(e.to); if (e.to === hover) ids.add(e.from); }
    return ids;
  }, [hover, graph.edges]);
  const fit = room ? Math.max(0.6, Math.min(1, (room - 16) / drawn.width)) : 1;
  const scale = zoom ?? fit;
  const value = (v: number) => profileValue(v * perMinute, unit);
  return <div className="obs-callgraph-card">
    <div className="obs-callgraph-tools">
      <input type="search" aria-label="Find a function in the call graph" placeholder="Find a function" value={needle} onChange={(event) => setNeedle(event.target.value)} />
      {selected && <button type="button" className="btn btn-secondary" aria-pressed={focus === selected} onClick={() => setFocus(focus === selected ? null : selected)}>{focus === selected ? "Show all" : `Focus on ${clip(splitFunctionName(selected).short, 28)}`}</button>}
      <span className="is-end">
        <span className="muted">{graph.nodes.length} functions{graph.hidden ? `, ${graph.hidden} smaller hidden` : ""}</span>
        {(graph.hidden > 0 || all) && !focus && <button type="button" className="btn btn-secondary" onClick={() => setAll(!all)}>{all ? "Heaviest only" : "Reveal more"}</button>}
        <span className="obs-graph-tools">
          <button type="button" aria-label="Zoom out" onClick={() => setZoom(Math.max(0.4, scale - 0.15))}>−</button>
          <button type="button" aria-label="Fit to width" title="Fit to width" onClick={() => setZoom(null)}>⊡</button>
          <button type="button" aria-label="Zoom in" onClick={() => setZoom(Math.min(1.5, scale + 0.15))}>+</button>
        </span>
      </span>
    </div>
    <div ref={canvas} className="obs-flow-canvas">
      {!graph.nodes.length ? <p className="muted obs-empty">No function holds at least 0.5% of this profile.</p> :
      <svg className="obs-graph-svg" width={drawn.width * scale} height={drawn.height * scale} viewBox={`0 0 ${drawn.width} ${drawn.height}`} role="img" aria-label={`Call graph of ${graph.nodes.length} functions`}>
        <defs><marker id="obs-call-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" markerUnits="userSpaceOnUse" orient="auto"><path className="obs-graph-arrow" d="M0 1 L9 5 L0 9 z" /></marker></defs>
        {graph.edges.map((edge) => {
          const route = drawn.routes.get(`${edge.from}\0${edge.to}`);
          if (!route) return null;
          const dim = near && !(near.has(edge.from) && near.has(edge.to) && (edge.from === hover || edge.to === hover));
          const lit = hover && (edge.from === hover || edge.to === hover);
          const mid = route[Math.floor(route.length / 2)];
          const big = edge.value >= data.total * 0.05;
          return <g key={`${edge.from}>${edge.to}`} opacity={dim ? 0.08 : 1}>
            <path className={`obs-graph-edge${edge.indirect ? " is-indirect" : ""}${lit ? " is-hot" : ""}`} d={smoothPath(route)} strokeWidth={1 + 4 * (edge.value / maxEdge)} markerEnd="url(#obs-call-arrow)"><title>{edge.from} {edge.indirect ? "reaches" : "calls"} {edge.to}: {value(edge.value)} per minute</title></path>
            {big && mid && <text className="obs-graph-edgelabel" x={mid.x + 6} y={mid.y + 3}>{pct(edge.value, data.total)}</text>}
          </g>;
        })}
        {graph.nodes.map((node) => {
          const at = drawn.at.get(node.name)!;
          const name = splitFunctionName(node.name);
          const heat = node.self / maxSelf;
          const dim = (match && !node.name.toLowerCase().includes(match)) || (near && !near.has(node.name));
          return <g key={node.name} className={`obs-graph-node${selected === node.name ? " is-open" : ""}`} transform={`translate(${at.x} ${at.y})`} opacity={dim ? 0.22 : 1} tabIndex={0} role="button"
            aria-label={`${node.name}: ${pct(node.self, data.total)} self, ${pct(node.total, data.total)} total`}
            onMouseEnter={() => setHover(node.name)} onMouseLeave={() => setHover(null)} onClick={() => onSelect(node.name)} onKeyDown={(e) => { if (e.key === "Enter") onSelect(node.name); }}>
            <title>{node.name}{"\n"}Own time {value(node.self)} per minute, with what it calls {value(node.total)}</title>
            <rect className="box" width={BOX_W} height={BOX_H} rx={8} style={{ fill: `color-mix(in srgb, var(--accent-color) ${Math.round(heat * 34)}%, var(--bg-card))` }} />
            <text x={10} y={19}>{clip(name.short, 29)}</text>
            <text className="sub" x={10} y={34}>{name.home ? leftClip(name.home, 32) : " "}</text>
            <text className="sub" x={10} y={50}>{pct(node.self, data.total)} self, {pct(node.total, data.total)} total</text>
            <rect x={10} y={56} width={BOX_W - 20} height={3} rx={1.5} style={{ fill: "var(--bg-secondary)" }} />
            <rect x={10} y={56} width={Math.max(2, (BOX_W - 20) * (node.total / maxTotal))} height={3} rx={1.5} style={{ fill: "var(--accent-color)" }} />
          </g>;
        })}
      </svg>}
    </div>
    <div className="obs-flow-foot"><span>Darker box: more of its own time. Bar: time including what it calls. Dashed line: smaller frames in between are hidden.</span><span>Click a function for its callers and callees.</span></div>
  </div>;
}
