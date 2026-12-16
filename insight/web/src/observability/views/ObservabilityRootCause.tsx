import { useEffect, useMemo, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { ObservabilityApi, ObsErrors, ObsHealth, ObsLogs, ObsServiceMap, ObsWorkspace } from "../api/observability.ts";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { layoutGraph, smoothPath } from "../domain/observabilityGraph.ts";
import { PEER_KINDS } from "../domain/observabilityPeers.ts";
import { absoluteRange, rangeBounds } from "../domain/observabilityQuery.ts";
import { correlate, rootCauseGraph, rootCauseVerdict, type CauseGraph, type CauseNode, type Correlation, type NodeRole } from "../domain/observabilityRootCause.ts";
import { useObsNav } from "./observabilityEntity.tsx";
import { useObsTime } from "./observabilityKit.tsx";
import { pct, timeLabel, usePageData } from "./observabilityShared.tsx";

// Home › root cause (2026-12-16): above the issue list, one answer to "where
// does it start and what changed just before". A correlation timeline puts
// releases, alerts, errors and error log lines on one clock and shades the
// window between the suspect release and the first sign of trouble; a mini
// dependency graph shows the failing part of the map with the most likely
// start ringed. Picking a node narrows the timeline to that service.
// The logic is domain/observabilityRootCause.ts; this file only draws it.

/** The extra reads ask again every few live beats, not on every one: the issue list stays the fast part. */
const BEATS_PER_READ = 6;

const ROLE_LABEL: Record<NodeRole, string> = { root: "Most likely start", symptom: "Reacting to it", failing: "Also failing", neighbor: "Healthy neighbour" };
const short = (s: string, n: number) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);
const num = (n: number) => n.toLocaleString("en-GB", { maximumFractionDigits: n < 10 ? 1 : 0 });
const lead = (s: number) => (s < 60 ? "under a minute" : s < 5400 ? `${Math.round(s / 60)} min` : `${Math.round(s / 3600)} h`);

function useWidth() {
  const [element, setElement] = useState<HTMLDivElement | null>(null);
  const [width, setWidth] = useState(0);
  useEffect(() => {
    if (!element) return;
    setWidth(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => setWidth(element.clientWidth));
    watcher.observe(element);
    return () => watcher.disconnect();
  }, [element]);
  return [setElement, width] as const;
}

// ---------------------------------------------------------------- timeline

const LABEL_W = 96, PAD_R = 12;
const LANES = [
  { key: "deploys", label: "Releases", h: 28 },
  { key: "alerts", label: "Alerts", h: 28 },
  { key: "errors", label: "Errors", h: 70 },
  { key: "logs", label: "Error logs", h: 46 },
] as const;
const AXIS_H = 20;
const TOP = LANES.reduce<Record<string, number>>((acc, l, i) => { acc[l.key] = i === 0 ? 0 : acc[LANES[i - 1].key] + LANES[i - 1].h; return acc; }, {});
const LANES_H = LANES.reduce((s, l) => s + l.h, 0);

export function CorrelationTimeline({ c, rangeKey, focus }: { c: Correlation; rangeKey: string; focus?: string }) {
  const [ref, width] = useWidth();
  const [hover, setHover] = useState<number | null>(null);
  const time = useObsTime();
  const W = Math.max(320, width);
  const span = Math.max(1, c.to - c.from);
  const plot = W - LABEL_W - PAD_R;
  const x = (t: number) => LABEL_W + ((t - c.from) / span) * plot;
  const barW = Math.max(1, (c.step / span) * plot - 1.5);
  const maxErr = Math.max(1, ...c.buckets.map((b) => b.errors));
  const maxLog = Math.max(1, ...c.buckets.map((b) => b.logs));
  const label = timeLabel(rangeKey);
  const ticks = useMemo(() => {
    const n = Math.max(2, Math.min(7, Math.floor(plot / 110)));
    return Array.from({ length: n + 1 }, (_, i) => c.from + (span * i) / n);
  }, [c.from, span, plot]);
  const logPath = useMemo(() => {
    const base = TOP.logs + LANES[3].h - 4, top = TOP.logs + 6;
    const pts = c.buckets.map((b) => [x(b.t + c.step / 2), base - (b.logs / maxLog) * (base - top)] as const);
    if (!pts.length) return "";
    return `M${pts[0][0]} ${base} ${pts.map(([px, py]) => `L${px} ${py}`).join(" ")} L${pts[pts.length - 1][0]} ${base} Z`;
  }, [c.buckets, c.step, maxLog, W]);
  const move = (e: ReactPointerEvent<SVGSVGElement>) => {
    const box = e.currentTarget.getBoundingClientRect();
    const px = ((e.clientX - box.left) / box.width) * W;
    if (px < LABEL_W) return setHover(null);
    const t = c.from + ((px - LABEL_W) / plot) * span;
    const i = Math.floor((t - c.buckets[0].t) / c.step);
    setHover(i >= 0 && i < c.buckets.length ? i : null);
  };
  const hovered = hover !== null ? c.buckets[hover] : null;
  const within = (t: number) => hovered !== null && t >= hovered.t && t < hovered.t + c.step;
  const s = c.suspect;
  const zoom = s && time ? () => time.setRange(absoluteRange(Math.floor(s.deploy.t - 10 * 60), Math.ceil(s.start + 20 * 60))) : undefined;
  const errLane = TOP.errors, errH = LANES[2].h;
  return <div className="obs-rc-timeline" ref={ref}>
    <div className="obs-rc-sub">
      <h4>What happened, on one clock{focus && <small className="muted"> · {focus} only</small>}</h4>
      {zoom && <button type="button" className="obs-link" onClick={zoom}>Zoom to the suspect window</button>}
    </div>
    {width > 0 && <svg className="obs-rc-svg" viewBox={`0 0 ${W} ${LANES_H + AXIS_H}`} width="100%" height={LANES_H + AXIS_H} role="img"
      aria-label={`Timeline: ${c.deploys.length} releases, ${c.alerts.length} alerts, ${num(c.buckets.reduce((a, b) => a + b.errors, 0))} errors`}
      onPointerMove={move} onPointerLeave={() => setHover(null)}>
      {LANES.map((l, i) => <g key={l.key}>
        {i % 2 === 0 && <rect x={LABEL_W} y={TOP[l.key]} width={plot} height={l.h} className="obs-rc-lane-bg" />}
        <text x={LABEL_W - 10} y={TOP[l.key] + l.h / 2} dy="0.32em" textAnchor="end" className="obs-rc-lane-label">{l.key === "logs" && c.logsLabel === "log lines" ? "Log lines" : l.label}</text>
      </g>)}
      {s && <g className="obs-rc-window">
        <title>{`Suspect window: release “${s.deploy.title}”, then trouble ${lead(s.lead)} later`}</title>
        <rect x={x(s.deploy.t)} y={0} width={Math.max(4, x(s.start) - x(s.deploy.t))} height={LANES_H} />
      </g>}
      {c.deploys.map((d) => <line key={`dl-${d.t}-${d.title}`} x1={x(d.t)} x2={x(d.t)} y1={TOP.alerts} y2={LANES_H} className={`obs-rc-deploy-line${s?.deploy === d ? " is-suspect" : ""}`} />)}
      {c.firstAlert && <line x1={x(c.firstAlert.t)} x2={x(c.firstAlert.t)} y1={TOP.errors} y2={LANES_H} className="obs-rc-alert-line" />}
      {c.buckets.map((b, i) => {
        const h = (b.errors / maxErr) * (errH - 8);
        return b.errors > 0 ? <rect key={b.t} className={`obs-rc-bar${c.errorOnset !== null && b.t >= c.errorOnset ? " is-after" : ""}${hover === i ? " is-hover" : ""}`} style={{ ["--i" as string]: i }}
          x={x(b.t) + 0.75} y={errLane + errH - 2 - h} width={barW} height={Math.max(1, h)} rx={Math.min(2, barW / 2)} /> : null;
      })}
      {logPath && <path d={logPath} className="obs-rc-logs" />}
      {c.deploys.map((d, i) => <g key={`d-${d.t}-${d.title}`} className={`obs-rc-deploy${s?.deploy === d ? " is-suspect" : ""}${within(d.t) ? " is-hover" : ""}`} style={{ ["--i" as string]: i }} transform={`translate(${x(d.t)} ${TOP.deploys + LANES[0].h / 2})`}>
        <title>{`${label(d.t)} · release ${d.title}${d.who ? ` (${d.who})` : ""}`}</title>
        <path d="M0 -7 L7 0 L0 7 L-7 0 Z" />
      </g>)}
      {c.alerts.map((a, i) => <g key={`a-${a.t}-${a.who}-${i}`} className={`obs-rc-alert is-${a.severity}${within(a.t) ? " is-hover" : ""}`} style={{ ["--i" as string]: i }} transform={`translate(${x(a.t)} ${TOP.alerts + LANES[1].h / 2})`}>
        <title>{`${label(a.t)} · ${a.who}: ${a.title}`}</title>
        <circle r={5.5} />
      </g>)}
      {hovered && <line className="obs-rc-guide" x1={x(hovered.t + c.step / 2)} x2={x(hovered.t + c.step / 2)} y1={0} y2={LANES_H} />}
      {ticks.map((t, i) => <text key={t} x={x(t)} y={LANES_H + 14} textAnchor={i === 0 ? "start" : i === ticks.length - 1 ? "end" : "middle"} className="obs-rc-tick">{label(t)}</text>)}
    </svg>}
    {hovered && <div className="obs-rc-tip" style={{ left: `${(x(hovered.t + c.step / 2) / W) * 100}%` }} role="status">
      <b>{label(hovered.t)}–{label(hovered.t + c.step)}</b>
      <span><i className="is-errors" />{num(hovered.errors)} errors</span>
      <span><i className="is-logs" />{num(hovered.logs)} {c.logsLabel}</span>
      {c.deploys.filter((d) => within(d.t)).map((d) => <span key={d.title}><i className="is-deploy" />Release {d.title}</span>)}
      {c.alerts.filter((a) => within(a.t)).slice(0, 3).map((a, i) => <span key={`${a.who}-${i}`}><i className={`is-alert is-${a.severity}`} />{a.who}: {short(a.title, 48)}</span>)}
    </div>}
    <div className="obs-rc-legend muted">
      <span><i className="is-deploy" />Release</span><span><i className="is-alert is-critical" />Critical</span><span><i className="is-alert is-warning" />Warning</span>
      <span><i className="is-errors" />Errors</span><span><i className="is-logs" />{c.logsLabel === "log lines" ? "Log lines" : "Error log lines"}</span>
      {s && <span><i className="is-window" />Suspect window</span>}
    </div>
  </div>;
}

// ------------------------------------------------------------------- graph

const NODE_W = 140, NODE_H = 46;

export function CauseMap({ graph, selected, onSelect }: { graph: CauseGraph; selected: string | null; onSelect: (id: string | null) => void }) {
  const layout = useMemo(() => layoutGraph(
    graph.nodes.map((n) => ({ id: n.id, width: NODE_W, height: NODE_H })),
    graph.edges.map((e) => ({ from: e.source, to: e.target, weight: e.failing ? 3 : 1 })),
    { direction: "LR", nodeGap: 16, rankGap: 44 },
  ), [graph]);
  const markerId = "obs-rc-arrow";
  return <div className="obs-rc-map-wrap">
    <svg className="obs-rc-map" viewBox={`0 0 ${layout.width} ${layout.height}`} width="100%" style={{ maxHeight: 300, aspectRatio: `${layout.width} / ${layout.height}` }} role="group" aria-label="Failing part of the dependency map">
      <defs>
        <marker id={markerId} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="context-stroke" /></marker>
      </defs>
      {graph.edges.map((e) => {
        const route = layout.routes.get(`${e.source}\0${e.target}`);
        if (!route) return null;
        const lit = selected !== null && (e.source === selected || e.target === selected);
        return <path key={`${e.source}>${e.target}`} d={smoothPath(route)} className={`obs-rc-edge${e.failing ? " is-failing" : ""}${lit ? " is-lit" : ""}${selected && !lit ? " is-dim" : ""}`} markerEnd={`url(#${markerId})`}>
          <title>{`${graph.nodes.find((n) => n.id === e.source)?.name} → ${graph.nodes.find((n) => n.id === e.target)?.name}${e.error_pct !== null ? ` · ${pct(e.error_pct)} of calls fail` : ""}`}</title>
        </path>;
      })}
      {graph.nodes.map((n, i) => {
        const p = layout.at.get(n.id)!;
        const picked = selected === n.id;
        const sub = n.role === "root" ? "most likely start" : n.error_pct !== null && n.error_pct > 0 ? `${pct(n.error_pct)} errors` : ROLE_LABEL[n.role].toLowerCase();
        return <g key={n.id} className={`obs-rc-node is-${n.role} health-${n.health}${picked ? " is-picked" : ""}${selected && !picked ? " is-dim" : ""}`} style={{ ["--i" as string]: i }}
          transform={`translate(${p.x} ${p.y})`} tabIndex={0} role="button" aria-pressed={picked} aria-label={`${n.name}: ${ROLE_LABEL[n.role]}`}
          onClick={() => onSelect(picked ? null : n.id)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(picked ? null : n.id); } }}>
          <title>{`${n.name} · ${ROLE_LABEL[n.role]}`}</title>
          {n.role === "root" && <rect className="obs-rc-halo" x={-4} y={-4} width={NODE_W + 8} height={NODE_H + 8} rx={12} />}
          <rect className="obs-rc-box" width={NODE_W} height={NODE_H} rx={9} />
          <rect className="obs-rc-kind" x={0} y={8} width={3} height={NODE_H - 16} rx={1.5} style={{ fill: PEER_KINDS[n.kind as keyof typeof PEER_KINDS]?.color ?? "var(--neutral-400)" }} />
          <text x={12} y={19} className="obs-rc-node-name">{short(n.name, 17)}</text>
          <text x={12} y={35} className="obs-rc-node-sub">{sub}</text>
        </g>;
      })}
    </svg>
    {graph.hidden > 0 && <small className="muted">{graph.hidden} more failing {graph.hidden === 1 ? "node is" : "nodes are"} left out to keep this small.</small>}
  </div>;
}

function NodeDetail({ node, onClose }: { node: CauseNode; onClose?: () => void }) {
  const nav = useObsNav();
  const d = node.diagnosis;
  return <div className={`obs-rc-detail is-${node.role}`}>
    <div className="obs-rc-detail-head">
      <span className={`obs-chip ${node.role === "root" ? "is-bad" : node.role === "neighbor" ? "" : "is-warn"}`}>{ROLE_LABEL[node.role]}</span>
      <strong>{node.name}</strong>
      {onClose && <button type="button" className="obs-link" onClick={onClose} aria-label="Back to the most likely start"><Icon name="close" /></button>}
    </div>
    {d ? <>
      <p><b>{d.title}</b> <span className="muted">· {d.side === "this service" ? "in this service" : `most likely ${d.side}`}</span></p>
      <p className="muted obs-rc-evidence" title={d.message}>“{short(d.message, 140)}” <small>({num(d.count)}×)</small></p>
      {d.steps[0] && <p className="obs-rc-step"><Icon name="chevron" />{d.steps[0]}</p>}
    </> : node.blamedBy ? <>
      <p><b>{node.blamedBy.error_pct !== null ? `${pct(node.blamedBy.error_pct)} of calls from ${node.blamedBy.name} fail` : `Calls from ${node.blamedBy.name} fail`}</b>{node.blamedBy.diagnosis && <span className="muted"> · {node.blamedBy.diagnosis.title.toLowerCase()}</span>}</p>
      {node.blamedBy.diagnosis && <p className="muted obs-rc-evidence" title={node.blamedBy.diagnosis.message}>“{short(node.blamedBy.diagnosis.message, 140)}” <small>({num(node.blamedBy.diagnosis.count)}× in {node.blamedBy.name})</small></p>}
      {node.blamedBy.diagnosis?.steps[1] && <p className="obs-rc-step"><Icon name="chevron" />{node.blamedBy.diagnosis.steps[1]}</p>}
    </> : node.issue ? <p>{node.issue.title}</p>
      : <p className="muted">{node.role === "neighbor" ? "Healthy: shown for context, it shares a call with the failing part." : "No error group names a cause here yet."}</p>}
    {nav && <div className="obs-rc-actions">
      {node.kind === "service" && <button type="button" className="btn btn-secondary" onClick={() => nav.open({ kind: "service", name: node.name })}>Open service</button>}
      {nav.view && d && <button type="button" className="btn btn-secondary" onClick={() => nav.view?.("errors")}>Error Inbox</button>}
      {nav.view && <button type="button" className="obs-link" onClick={() => nav.view?.("map")}>Full map →</button>}
    </div>}
  </div>;
}

// ------------------------------------------------------------------- panel

export function RootCausePanel({ api, workspace, range, tick, health }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; health: ObsHealth }) {
  const beat = Math.floor(tick / BEATS_PER_READ);
  const { cluster, project } = workspace;
  const errors = usePageData<ObsErrors>(() => api.errors(cluster, project, range), [api, cluster, project, range, beat]);
  const map = usePageData<ObsServiceMap>(() => api.serviceMap(cluster, project, range), [api, cluster, project, range, beat]);
  const logs = usePageData<ObsLogs>(() => api.logs(cluster, project, range, {}), [api, cluster, project, range, beat]);
  const [selected, setSelected] = useState<string | null>(null);

  const graph = useMemo(() => rootCauseGraph(map.data, health.issues, errors.data?.issues ?? []), [map.data, health.issues, errors.data]);
  const focusNode = graph?.nodes.find((n) => n.id === selected) ?? null;
  // The axis is the page's range, ending when the health answer was made.
  const bounds = useMemo(() => {
    const to = Math.floor(Date.parse(health.generated_at) / 1000);
    const b = rangeBounds(range, to);
    return b ?? { from: to - 3600, to };
  }, [range, health.generated_at]);
  const timeline = useMemo(() => correlate({
    from: bounds.from, to: bounds.to, releases: health.releases, issues: health.issues,
    errors: errors.data?.issues, logVolume: logs.data?.volume,
    focus: focusNode ? { name: focusNode.name, namespace: focusNode.namespace } : null,
  }), [bounds, health.releases, health.issues, errors.data, logs.data, focusNode]);
  const overall = useMemo(() => (focusNode ? correlate({ from: bounds.from, to: bounds.to, releases: health.releases, issues: health.issues, errors: errors.data?.issues, logVolume: logs.data?.volume }) : timeline), [focusNode, timeline, bounds, health, errors.data, logs.data]);
  const worst = health.issues.find((i) => i.severity !== "info");
  const verdict = rootCauseVerdict(graph, overall, worst);
  const loading = !errors.data && !errors.error || !map.data && !map.error;
  const unread = [errors.error && "errors", map.error && "the dependency map", logs.error && "logs"].filter(Boolean) as string[];
  const shown = focusNode ?? graph?.root ?? null;

  return <section className="card obs-rc" aria-label="Root cause">
    <header className="obs-rc-head">
      <span className="obs-rc-mark" aria-hidden="true"><Icon name="topology" /></span>
      <div>
        <h3>Where it starts</h3>
        {loading && !graph ? <Skeleton lines={1} /> : <p className="obs-rc-verdict">{verdict || "No single starting point stands out yet."}</p>}
        {graph?.reason && <small className="muted">{graph.reason}</small>}
        {unread.length > 0 && <small className="obs-home-unread"> Could not read {unread.join(", ")}, so this answer leaves them out.</small>}
      </div>
    </header>
    <div className="obs-rc-body">
      <CorrelationTimeline c={timeline} rangeKey={range} focus={focusNode?.name} />
      <div className="obs-rc-mapcol">
        <div className="obs-rc-sub"><h4>Failing part of the map</h4>{selected && <button type="button" className="obs-link" onClick={() => setSelected(null)}>Show all</button>}</div>
        {graph ? <>
          <CauseMap graph={graph} selected={selected} onSelect={setSelected} />
          {shown && <NodeDetail key={shown.id} node={shown} onClose={focusNode ? () => setSelected(null) : undefined} />}
        </> : map.data || map.error ? <p className="muted obs-rc-empty">{map.error ? "The dependency map could not be read." : "No service on the dependency map is failing: the issues are on hosts, workloads, volumes or checks. Open one below."}</p>
          : <Skeleton lines={5} />}
      </div>
    </div>
  </section>;
}
