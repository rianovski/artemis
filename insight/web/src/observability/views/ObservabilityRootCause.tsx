import { useEffect, useId, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { ObservabilityApi, ObsErrors, ObsHealth, ObsLogs, ObsServiceMap, ObsWorkspace } from "../api/observability.ts";
import { Icon, type IconName } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import { layoutGraph, smoothPath } from "../domain/observabilityGraph.ts";
import { PEER_KINDS } from "../domain/observabilityPeers.ts";
import { absoluteRange, rangeBounds } from "../domain/observabilityQuery.ts";
import { correlate, rootCauseGraph, rootCauseVerdict, spreadChain, storyOf, type CauseGraph, type CauseNode, type Correlation, type NodeRole, type SpreadStep } from "../domain/observabilityRootCause.ts";
import { useObsNav } from "./observabilityEntity.tsx";
import { useObsTime } from "./observabilityKit.tsx";
import { reducedMotion } from "./observabilityLive.tsx";
import { PeerGlyph } from "./observabilityPeerGlyph.tsx";
import { pct, timeLabel, usePageData } from "./observabilityShared.tsx";

// Home › root cause (2026-12-16): above the issue list, one answer to "where
// does it start and what changed just before".
//
// - A strip of figures (errors since it began, blast radius, how long ago,
//   how long after the release) that count up as they arrive.
// - The spread chain: release → most likely start → what reacted → first alert.
// - A correlation timeline: releases, alerts, errors and error log lines on one
//   clock, drawn in from the left, with the suspect window bracketed.
// - A mini dependency graph of the failing part of the map: traffic flows along
//   the lines (red where calls fail), each node wears its error rate as a ring,
//   and the most likely start sends out a ripple. Picking a node narrows the
//   timeline to that service.
// The logic is domain/observabilityRootCause.ts; this file only draws it.

/** The extra reads ask again every few live beats, not on every one: the issue list stays the fast part. */
const BEATS_PER_READ = 6;

const ROLE_LABEL: Record<NodeRole, string> = { root: "Most likely start", symptom: "Reacting to it", failing: "Also failing", neighbor: "Healthy neighbour" };
const short = (s: string, n: number) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);
const num = (n: number) => n.toLocaleString("en-GB", { maximumFractionDigits: n < 10 ? 1 : 0 });
/** A gap between two steps: "+5 min", or "<1 min" with no plus sign in front. */
const later = (s: number) => (s < 60 ? "<1 min" : `+${lead(s)}`);
const lead = (s: number) => (s < 60 ? "<1 min" : s < 5400 ? `${Math.round(s / 60)} min` : `${Math.round(s / 3600)} h`);

export function useWidth() {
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

/** A number that counts from where it was to where it is, eased, once per change. */
function useCountUp(value: number, duration = 900) {
  const [shown, setShown] = useState(reducedMotion() ? value : 0);
  const from = useRef(shown);
  useEffect(() => {
    if (reducedMotion()) { setShown(value); from.current = value; return; }
    const start = performance.now(), a = from.current;
    let frame = 0;
    const step = (now: number) => {
      const k = Math.min(1, (now - start) / duration);
      const eased = 1 - Math.pow(1 - k, 3);
      setShown(a + (value - a) * eased);
      if (k < 1) frame = requestAnimationFrame(step); else from.current = value;
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [value, duration]);
  return shown;
}

// ------------------------------------------------------------------ figures

function Spark({ values, tone }: { values: number[]; tone: "bad" | "accent" }) {
  const id = useId().replace(/:/g, "");
  if (values.length < 2) return null;
  const max = Math.max(1, ...values);
  const w = 120, h = 34;
  const pts = values.map((v, i) => [(i / (values.length - 1)) * w, h - 2 - (v / max) * (h - 6)] as const);
  const line = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join(" ");
  return <svg className={`obs-rc-spark is-${tone}`} viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" aria-hidden="true">
    <defs><linearGradient id={`sp${id}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor="currentColor" stopOpacity=".35" /><stop offset="100%" stopColor="currentColor" stopOpacity="0" /></linearGradient></defs>
    <path d={`${line} L${w} ${h} L0 ${h} Z`} fill={`url(#sp${id})`} className="obs-rc-spark-fill" />
    <path d={line} className="obs-rc-spark-line" />
  </svg>;
}

function Figure({ icon, label, value, format, note, tone = "neutral", spark, i }: { icon: IconName; label: string; value: number | null; format: (n: number) => string; note?: string; tone?: "bad" | "warn" | "accent" | "neutral"; spark?: number[]; i: number }) {
  const shown = useCountUp(value ?? 0);
  return <div className={`obs-rc-fig is-${tone}`} style={{ ["--i" as string]: i }}>
    <span className="obs-rc-fig-icon" aria-hidden="true"><Icon name={icon} /></span>
    <div className="obs-rc-fig-text">
      <small>{label}</small>
      <strong>{value === null ? "–" : format(shown)}</strong>
      {note && <span className="muted">{note}</span>}
    </div>
    {spark && <Spark values={spark} tone={tone === "bad" ? "bad" : "accent"} />}
  </div>;
}

function Figures({ c, graph }: { c: Correlation; graph: CauseGraph | null }) {
  const start = c.began;
  const since = start === null ? c.buckets : c.buckets.filter((b) => b.t + c.step > start);
  const errors = since.reduce((s, b) => s + b.errors, 0);
  const blast = graph ? graph.nodes.filter((n) => n.role !== "neighbor").length : null;
  const minutes = start === null ? null : Math.max(0, (c.to - start) / 60);
  const after = c.suspect ? c.suspect.lead / 60 : null;
  const whole = (n: number) => Math.round(n).toLocaleString("en-GB");
  return <div className="obs-rc-figs">
    <Figure i={0} icon="alert" tone="bad" label={start === null ? "Errors in range" : "Errors since it began"} value={errors} format={whole} spark={c.buckets.map((b) => b.errors)} />
    <Figure i={1} icon="topology" tone="warn" label="Blast radius" value={blast} format={(n) => `${Math.round(n)} ${Math.round(n) === 1 ? "node" : "nodes"}`} note={graph?.root ? `from ${short(graph.root.name, 22)}` : undefined} />
    <Figure i={2} icon="clock" tone="accent" label="Started" value={minutes} format={(n) => (c.before ? "Before this range" : n >= 90 ? `${(n / 60).toFixed(1)} h ago` : `${Math.round(n)} min ago`)} note={c.before ? "a longer range shows when" : start ? new Date(start * 1000).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }) : undefined} />
    <Figure i={3} icon="rocket" tone={after === null ? "neutral" : "bad"} label="After release" value={after} format={(n) => (n < 1 ? "<1 min" : `${Math.round(n)} min`)} note={c.suspect ? short(c.suspect.deploy.title, 26) : "no release just before"} />
  </div>;
}

// ------------------------------------------------------------------- chain

const STEP_ICON: Record<SpreadStep["kind"], IconName> = { release: "rocket", root: "database", symptom: "service", alert: "bell" };

function SpreadChain({ steps, onPick, graph }: { steps: SpreadStep[]; onPick: (id: string) => void; graph: CauseGraph | null }) {
  if (steps.length < 2) return null;
  const clock = (t: number) => new Date(t * 1000).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  const idOf = (name: string) => graph?.nodes.find((n) => n.name === name)?.id;
  return <ol className="obs-rc-chain" aria-label="How it spread">
    {steps.map((s, i) => {
      const prev = steps[i - 1];
      const gap = prev?.t != null && s.t != null ? s.t - prev.t : null;
      const id = s.kind === "root" ? idOf(s.title) : s.kind === "symptom" && s.names?.length === 1 ? idOf(s.names[0]) : undefined;
      return <li key={s.kind} className={`is-${s.kind}`} style={{ ["--i" as string]: i }}>
        {i > 0 && <span className="obs-rc-chain-link" aria-hidden="true"><i />{gap !== null && gap >= 0 && <small>{later(gap)}</small>}</span>}
        <button type="button" className="obs-rc-chain-step" disabled={!id} onClick={() => id && onPick(id)} title={s.names && s.names.length > 1 ? s.names.join(", ") : undefined}>
          <span className="obs-rc-chain-icon" aria-hidden="true"><Icon name={s.kind === "root" && graph?.root?.kind === "service" ? "service" : STEP_ICON[s.kind]} /></span>
          <span className="obs-rc-chain-text">
            <small>{s.kind === "release" ? "Release" : s.kind === "root" ? "Starts at" : s.kind === "symptom" ? "Spreads to" : "Alert fires"}{s.t !== null && <> · {clock(s.t)}</>}</small>
            <strong>{short(s.title, 28)}</strong>
            {s.detail && <span className="muted">{short(s.detail, 34)}</span>}
          </span>
        </button>
      </li>;
    })}
  </ol>;
}

// ---------------------------------------------------------------- timeline

const LABEL_W = 96, PAD_R = 14, ANN_H = 26;
const AXIS_H = 20;
/** The lanes of the timeline. Beside the map, on a wide page, the two charts are taller, so the cards end together. */
function lanesOf(tall: boolean) {
  const lanes = [
    { key: "deploys", label: "Releases", h: 28 },
    { key: "alerts", label: "Alerts", h: 28 },
    { key: "errors", label: "Errors", h: tall ? 200 : 118 },
    { key: "logs", label: "Error logs", h: tall ? 104 : 66 },
  ] as const;
  const top: Record<string, number> = {};
  let end = ANN_H;
  for (const l of lanes) { top[l.key] = end; end += l.h; }
  return { lanes, top, end };
}
const LANE_SETS = { tall: lanesOf(true), low: lanesOf(false) };

export function CorrelationTimeline({ c, rangeKey, focus }: { c: Correlation; rangeKey: string; focus?: string }) {
  const [ref, width] = useWidth();
  const [hover, setHover] = useState<number | null>(null);
  const time = useObsTime();
  const uid = useId().replace(/:/g, "");
  const W = Math.max(320, width);
  const { lanes: LANES, top: TOP, end: LANES_END } = W >= 520 ? LANE_SETS.tall : LANE_SETS.low;
  const span = Math.max(1, c.to - c.from);
  const plot = W - LABEL_W - PAD_R;
  const x = (t: number) => LABEL_W + ((t - c.from) / span) * plot;
  const barW = Math.max(1, (c.step / span) * plot - 1.5);
  const maxErr = Math.max(1, ...c.buckets.map((b) => b.errors));
  const maxLog = Math.max(1, ...c.buckets.map((b) => b.logs));
  const label = timeLabel(rangeKey);
  const errTop = TOP.errors, errH = LANES[2].h;
  const errY = (v: number) => errTop + errH - 3 - (v / maxErr) * (errH - 12);
  const ticks = useMemo(() => {
    const n = Math.max(2, Math.min(7, Math.floor(plot / 110)));
    return Array.from({ length: n + 1 }, (_, i) => c.from + (span * i) / n);
  }, [c.from, span, plot]);
  const { logPath, logLine, trend } = useMemo(() => {
    const base = TOP.logs + LANES[3].h - 4, top = TOP.logs + 6;
    const pts = c.buckets.map((b) => [x(b.t + c.step / 2), base - (b.logs / maxLog) * (base - top)] as const);
    const line = pts.map(([px, py], i) => `${i ? "L" : "M"}${px.toFixed(1)} ${py.toFixed(1)}`).join(" ");
    // The error trend: a smoothed line over the bars (3-bucket mean), drawn on.
    const mean = c.buckets.map((_, i) => { const w = c.buckets.slice(Math.max(0, i - 1), i + 2); return w.reduce((s, b) => s + b.errors, 0) / w.length; });
    const tr = smoothPath(c.buckets.map((b, i) => ({ x: x(b.t + c.step / 2), y: errY(mean[i]) })));
    return { logPath: pts.length ? `${line} L${pts[pts.length - 1][0]} ${base} L${pts[0][0]} ${base} Z` : "", logLine: line, trend: maxErr > 1 ? tr : "" };
  }, [c.buckets, c.step, maxLog, maxErr, W]);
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
  const last = [...c.buckets].reverse().find((b) => b.errors > 0);
  // Annotations above the lanes: the suspect release to the left of its line, the first alert to the right of its own.
  const sx = s ? x(s.deploy.t) : 0, ex = s ? x(s.start) : 0;
  const alertX = c.firstAlert ? x(c.firstAlert.t) : null;
  return <div className="obs-rc-timeline" ref={ref}>
    <div className="obs-rc-sub">
      <h4>What happened, on one clock{focus && <small className="muted"> · {focus} only</small>}</h4>
      {zoom && <button type="button" className="obs-link" onClick={zoom}><Icon name="search" />Zoom to the suspect window</button>}
    </div>
    {width > 0 && <svg className="obs-rc-svg" viewBox={`0 0 ${W} ${LANES_END + AXIS_H}`} width="100%" height={LANES_END + AXIS_H} role="img"
      aria-label={`Timeline: ${c.deploys.length} releases, ${c.alerts.length} alerts, ${num(c.buckets.reduce((a, b) => a + b.errors, 0))} errors`}
      onPointerMove={move} onPointerLeave={() => setHover(null)}>
      <defs>
        <linearGradient id={`eg${uid}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor="var(--red-500)" /><stop offset="100%" stopColor="var(--red-400, var(--red-500))" stopOpacity=".55" /></linearGradient>
        <linearGradient id={`egq${uid}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor="var(--red-500)" stopOpacity=".45" /><stop offset="100%" stopColor="var(--red-500)" stopOpacity=".15" /></linearGradient>
        <linearGradient id={`lg${uid}`} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor="var(--amber-500)" stopOpacity=".5" /><stop offset="100%" stopColor="var(--amber-500)" stopOpacity=".04" /></linearGradient>
        <linearGradient id={`wg${uid}`} x1="0" y1="0" x2="1" y2="0"><stop offset="0%" stopColor="var(--red-500)" stopOpacity=".05" /><stop offset="100%" stopColor="var(--red-500)" stopOpacity=".2" /></linearGradient>
        <clipPath id={`rv${uid}`}><rect className="obs-rc-reveal" x={LABEL_W} y={0} width={plot + PAD_R} height={LANES_END + 4} /></clipPath>
      </defs>
      {LANES.map((l, i) => <g key={l.key}>
        {i % 2 === 0 && <rect x={LABEL_W} y={TOP[l.key]} width={plot} height={l.h} rx={4} className="obs-rc-lane-bg" />}
        <text x={LABEL_W - 10} y={TOP[l.key] + l.h / 2} dy="0.32em" textAnchor="end" className="obs-rc-lane-label">{l.key === "logs" && c.logsLabel === "log lines" ? "Log lines" : l.label}</text>
      </g>)}
      {ticks.slice(1, -1).map((t) => <line key={`g${t}`} x1={x(t)} x2={x(t)} y1={ANN_H} y2={LANES_END} className="obs-rc-grid" />)}
      <g clipPath={`url(#rv${uid})`}>
        {s && <g className="obs-rc-window">
          <title>{`Suspect window: release “${s.deploy.title}”, then trouble ${lead(s.lead)} later`}</title>
          <rect x={sx} y={ANN_H} width={Math.max(4, ex - sx)} height={LANES_END - ANN_H} fill={`url(#wg${uid})`} />
        </g>}
        {c.deploys.map((d) => <line key={`dl-${d.t}-${d.title}`} x1={x(d.t)} x2={x(d.t)} y1={TOP.alerts} y2={LANES_END} className={`obs-rc-deploy-line${s?.deploy === d ? " is-suspect" : ""}`} />)}
        {alertX !== null && <line x1={alertX} x2={alertX} y1={TOP.errors} y2={LANES_END} className="obs-rc-alert-line" />}
        {c.buckets.map((b, i) => {
          const h = errTop + errH - 3 - errY(b.errors);
          const after = c.errorOnset !== null && b.t >= c.errorOnset;
          return b.errors > 0 ? <rect key={b.t} className={`obs-rc-bar${after ? " is-after" : ""}${hover === i ? " is-hover" : ""}`} style={{ ["--i" as string]: i }} fill={`url(#${after ? "eg" : "egq"}${uid})`}
            x={x(b.t) + 0.75} y={errY(b.errors)} width={barW} height={Math.max(1.5, h)} rx={Math.min(2.5, barW / 2)} /> : null;
        })}
        {trend && <path d={trend} pathLength={1} className="obs-rc-trend" />}
        {logPath && <path d={logPath} fill={`url(#lg${uid})`} className="obs-rc-logs" />}
        {logLine && <path d={logLine} className="obs-rc-logs-line" />}
      </g>
      {last && <g className="obs-rc-now" transform={`translate(${x(last.t + c.step / 2)} ${errY(last.errors)})`}><circle r={7} className="obs-rc-now-ring" /><circle r={3.2} /></g>}
      {c.deploys.map((d, i) => <g key={`d-${d.t}-${d.title}`} className={`obs-rc-deploy${s?.deploy === d ? " is-suspect" : ""}${within(d.t) ? " is-hover" : ""}`} style={{ ["--i" as string]: i }} transform={`translate(${x(d.t)} ${TOP.deploys + LANES[0].h / 2})`}>
        <title>{`${label(d.t)} · release ${d.title}${d.who ? ` (${d.who})` : ""}`}</title>
        {s?.deploy === d && <circle r={11} className="obs-rc-ripple" />}
        <path d="M0 -7 L7 0 L0 7 L-7 0 Z" />
      </g>)}
      {c.alerts.map((a, i) => <g key={`a-${a.t}-${a.who}-${i}`} className={`obs-rc-alert is-${a.severity}${within(a.t) ? " is-hover" : ""}`} style={{ ["--i" as string]: i }} transform={`translate(${x(a.t)} ${TOP.alerts + LANES[1].h / 2})`}>
        <title>{`${label(a.t)} · ${a.who}: ${a.title}`}</title>
        <circle r={5.5} />
      </g>)}
      {s && <g className="obs-rc-ann">
        <text x={sx - 6} y={13} textAnchor="end" className="obs-rc-ann-text is-release">{short(s.deploy.title, Math.max(8, Math.floor((sx - LABEL_W) / 6.4)))}</text>
        <path d={`M${sx} 20 V${ANN_H - 2} M${sx} 20 H${Math.max(sx + 4, ex)} M${Math.max(sx + 4, ex)} 20 V${ANN_H - 2}`} className="obs-rc-bracket" />
        <text x={Math.max(sx + 4, ex) + 6} y={13} className="obs-rc-ann-text is-lag">{later(s.lead)}{alertX !== null && alertX - ex < 4 ? " · first alert" : ""}</text>
      </g>}
      {!s && alertX !== null && <text x={alertX + 6} y={13} className="obs-rc-ann-text is-lag">first alert</text>}
      {hovered && <line className="obs-rc-guide" x1={x(hovered.t + c.step / 2)} x2={x(hovered.t + c.step / 2)} y1={ANN_H} y2={LANES_END} />}
      {ticks.map((t, i) => <text key={t} x={x(t)} y={LANES_END + 14} textAnchor={i === 0 ? "start" : i === ticks.length - 1 ? "end" : "middle"} className="obs-rc-tick">{label(t)}</text>)}
    </svg>}
    {hovered && <div className="obs-rc-tip" style={{ left: `${Math.min(88, Math.max(12, (x(hovered.t + c.step / 2) / W) * 100))}%` }} role="status">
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

const NODE_W = 164, NODE_H = 50;

export function CauseMap({ graph, selected, onSelect }: { graph: CauseGraph; selected: string | null; onSelect: (id: string | null) => void }) {
  const uid = useId().replace(/:/g, "");
  const layout = useMemo(() => layoutGraph(
    graph.nodes.map((n) => ({ id: n.id, width: NODE_W, height: NODE_H })),
    graph.edges.map((e) => ({ from: e.source, to: e.target, weight: e.failing ? 3 : 1 })),
    { direction: "LR", nodeGap: 16, rankGap: 52 },
  ), [graph]);
  const moving = !reducedMotion();
  const busiest = Math.max(1, ...graph.edges.map((e) => e.rps ?? 0));
  return <div className="obs-rc-map-wrap">
    <svg className="obs-rc-map" viewBox={`0 0 ${layout.width} ${layout.height}`} width="100%" style={{ maxHeight: 320, aspectRatio: `${layout.width} / ${layout.height}` }} role="group" aria-label="Failing part of the dependency map">
      <defs>
        <marker id={`ar${uid}`} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0 0 L10 5 L0 10 z" fill="context-stroke" /></marker>
        <filter id={`gl${uid}`} x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="3" /></filter>
        <pattern id={`dots${uid}`} width="14" height="14" patternUnits="userSpaceOnUse"><circle cx="1" cy="1" r="1" className="obs-rc-dot" /></pattern>
      </defs>
      <rect x={0} y={0} width={layout.width} height={layout.height} fill={`url(#dots${uid})`} />
      {graph.edges.map((e, i) => {
        const route = layout.routes.get(`${e.source}\0${e.target}`);
        if (!route) return null;
        const d = smoothPath(route);
        const lit = selected !== null && (e.source === selected || e.target === selected);
        const weight = 1.2 + Math.sqrt((e.rps ?? 0) / busiest) * 2.4;
        const dots = e.failing ? 3 : (e.rps ?? 0) > 0 ? 2 : 0;
        const dur = e.failing ? 1.8 : 3.2;
        return <g key={`${e.source}>${e.target}`} className={`obs-rc-edge-g${e.failing ? " is-failing" : ""}${lit ? " is-lit" : ""}${selected && !lit ? " is-dim" : ""}`} style={{ ["--i" as string]: i }}>
          <title>{`${graph.nodes.find((n) => n.id === e.source)?.name} → ${graph.nodes.find((n) => n.id === e.target)?.name}${e.error_pct !== null ? ` · ${pct(e.error_pct)} of calls fail` : ""}`}</title>
          {e.failing && <path d={d} className="obs-rc-edge-glow" filter={`url(#gl${uid})`} />}
          <path d={d} pathLength={1} className="obs-rc-edge" style={{ strokeWidth: weight }} markerEnd={`url(#ar${uid})`} />
          {moving && Array.from({ length: dots }, (_, k) => <circle key={k} r={e.failing ? 3 : 2.2} className="obs-rc-packet">
            <animateMotion dur={`${dur}s`} begin={`-${(k * dur) / dots}s`} repeatCount="indefinite" path={d} keyPoints="0;1" keyTimes="0;1" calcMode="linear" />
          </circle>)}
        </g>;
      })}
      {graph.nodes.map((n, i) => {
        const p = layout.at.get(n.id)!;
        const picked = selected === n.id;
        const err = Math.min(100, Math.max(0, n.error_pct ?? (n.blamedBy?.error_pct ?? 0)));
        const sub = n.role === "root" ? "most likely start" : n.error_pct !== null && n.error_pct > 0 ? `${pct(n.error_pct)} errors` : ROLE_LABEL[n.role].toLowerCase();
        return <g key={n.id} className={`obs-rc-node is-${n.role} health-${n.health}${picked ? " is-picked" : ""}${selected && !picked ? " is-dim" : ""}`} style={{ ["--i" as string]: i }}
          transform={`translate(${p.x} ${p.y})`} tabIndex={0} role="button" aria-pressed={picked} aria-label={`${n.name}: ${ROLE_LABEL[n.role]}`}
          onClick={() => onSelect(picked ? null : n.id)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(picked ? null : n.id); } }}>
          <title>{`${n.name} · ${ROLE_LABEL[n.role]}`}</title>
          <g className="obs-rc-node-in">
            {n.role === "root" && [0, 1, 2].map((k) => <rect key={k} className="obs-rc-halo" style={{ ["--k" as string]: k }} x={-3} y={-3} width={NODE_W + 6} height={NODE_H + 6} rx={13} />)}
            <rect className="obs-rc-box" width={NODE_W} height={NODE_H} rx={10} />
            <g transform="translate(10 9)"><PeerGlyph kind={n.kind} size={14} /></g>
            <text x={30} y={20} className="obs-rc-node-name">{short(n.name, 15)}</text>
            <text x={10} y={38} className="obs-rc-node-sub">{sub}</text>
            {(err > 0 || n.role !== "neighbor") && <g transform={`translate(${NODE_W - 20} ${NODE_H / 2})`} className="obs-rc-ring">
              <circle r={10} className="obs-rc-ring-track" />
              {err > 0 && <circle r={10} pathLength={100} className={`obs-rc-ring-arc${err >= 5 ? " is-bad" : err >= 1 ? " is-warn" : ""}`} style={{ ["--e" as string]: Math.max(4, err) }} transform="rotate(-90)" />}
              <text dy="0.34em" textAnchor="middle" className="obs-rc-ring-text">{err >= 10 ? Math.round(err) : err > 0 ? err.toFixed(1).replace(/\.0$/, "") : "0"}</text>
            </g>}
            <rect className="obs-rc-kind" x={0} y={10} width={3} height={NODE_H - 20} rx={1.5} style={{ fill: PEER_KINDS[n.kind as keyof typeof PEER_KINDS]?.color ?? "var(--neutral-400)" }} />
          </g>
        </g>;
      })}
    </svg>
    <div className="obs-rc-map-legend muted"><span><i className="is-root" />Most likely start</span><span><i className="is-symptom" />Reacting</span><span><i className="is-flow" />Failing calls</span><span className="obs-rc-ring-key">ring = error %</span></div>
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
      {nav.view && (d || node.blamedBy) && <button type="button" className="btn btn-secondary" onClick={() => nav.view?.("errors")}>Error Inbox</button>}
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
  const overall = useMemo(() => correlate({ from: bounds.from, to: bounds.to, releases: health.releases, issues: health.issues, errors: errors.data?.issues, logVolume: logs.data?.volume, story: storyOf(graph) }),
    [bounds, health.releases, health.issues, errors.data, logs.data, graph]);
  const timeline = useMemo(() => (focusNode ? correlate({
    from: bounds.from, to: bounds.to, releases: health.releases, issues: health.issues,
    errors: errors.data?.issues, logVolume: logs.data?.volume, focus: { name: focusNode.name, namespace: focusNode.namespace },
  }) : overall), [focusNode, overall, bounds, health.releases, health.issues, errors.data, logs.data]);
  const steps = useMemo(() => spreadChain(graph, overall), [graph, overall]);
  const worst = health.issues.find((i) => i.severity !== "info");
  const verdict = rootCauseVerdict(graph, overall, worst);
  const loading = !errors.data && !errors.error || !map.data && !map.error;
  const unread = [errors.error && "errors", map.error && "the dependency map", logs.error && "logs"].filter(Boolean) as string[];
  const shown = focusNode ?? graph?.root ?? null;

  return <section className="card obs-rc" aria-label="Root cause">
    <header className="obs-rc-head">
      <span className="obs-rc-mark" aria-hidden="true"><span className="obs-rc-mark-ping" /><Icon name="topology" /></span>
      <div>
        <h3>Where it starts</h3>
        {loading && !graph ? <Skeleton lines={1} /> : <p className="obs-rc-verdict">{verdict || "No single starting point stands out yet."}</p>}
        {graph?.reason && <small className="muted">{graph.reason}</small>}
        {unread.length > 0 && <small className="obs-home-unread"> Could not read {unread.join(", ")}, so this answer leaves them out.</small>}
      </div>
    </header>
    <Figures c={overall} graph={graph} />
    <SpreadChain steps={steps} graph={graph} onPick={(id) => setSelected((s) => (s === id ? null : id))} />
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
