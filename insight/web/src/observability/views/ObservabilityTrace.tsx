import { useEffect, useMemo, useRef, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { rate as perSecond } from "../domain/rate.ts";
import type { ObservabilityApi, ObsEndpointDetail, ObsPodMetrics, ObsProfile, ObsServiceDetail, ObsSpan, ObsTraceDetail, ObsWorkspace } from "../api/observability.ts";
import { observationLink } from "../api/observabilityConnections.ts";
import { absoluteRange, assignColors, clampBounds } from "../domain/observabilityQuery.ts";
import { SERIES_COLORS, TimeChart, bytes, millicores, ms, usePageData } from "./observabilityShared.tsx";
import { SidePanel, Tabs, useObsTime } from "./observabilityKit.tsx";
import { LogTable } from "./ObservabilityTelemetry.tsx";
import { FlameGraph as ProfileFlame } from "./observabilityFlame.tsx";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { browserSessionOf, sessionRangeFor } from "../domain/rumTraceLink.ts";
import { rootCause } from "../domain/observabilityDiagnose.ts";
import { flameLabelFit, flameRows } from "../domain/flameLayout.ts";
import { childCover, initiallyCollapsed, slowSpans, waterfallRows, zoomWindow } from "../domain/waterfallTree.ts";
import { DiagnosisCard, StackView, type StackSource } from "./observabilityErrorParts.tsx";
import { sourceOfResource } from "../domain/observabilitySource.ts";
import { databaseName, databaseSystem, formatSql, hasMonitoredQueries, isDatabaseSpan, statementOf } from "../domain/observabilitySql.ts";
import { QueryMatchLink } from "./ObservabilityDbm.tsx";
import { criticalPath } from "../domain/observabilityCritical.ts";
import { dbCallName, repeatedInTrace } from "../domain/observabilityBreakdown.ts";
import { CriticalPathView, TraceMap } from "./observabilityTraceMap.tsx";
import { ALONE_NOTE, capturedAlone } from "../domain/observabilityServicePage.ts";
import { HTTP_SHOWN, httpRequestOf, type HttpRequest } from "../domain/observabilityHttp.ts";
import { CONFIDENCE_HINT, CONFIDENCE_LABEL, confidenceById, isJoined, joinedSummary, needsConnected, normalizeTraceId, originTraceId, plainTraceId, type StitchConfidence } from "../domain/observabilityStitch.ts";

// Observability phase 10.1: the trace side panel, after Datadog's — flame
// graph, waterfall, span list and map, % exec time per service, and a span
// pane with Overview, Errors, Infrastructure, Metrics, Logs, SQL and Profiles.

export type TraceViewKind = View;
type View = "flame" | "waterfall" | "list" | "critical" | "map";
type SpanTab = "overview" | "errors" | "infra" | "metrics" | "logs" | "sql" | "profiles";

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" }) + "." + String(new Date(iso).getMilliseconds()).padStart(3, "0");
const durationText = (value: number) => (value < 1 ? `${value.toFixed(2)} ms` : ms(value));

/** A database span's label with its table, as the N+1 list names it ("SELECT db.table"), when the instrumentation named it by database only. */
function spanLabel(span: ObsSpan): string {
  return isDatabaseSpan(span.attributes) ? dbCallName(span.name, span.attributes) : span.name;
}

/** What a span talks to, as Datadog's inferred service: a database, queue or peer. */
function inferred(span: ObsSpan): { kind: string; name: string } | null {
  const a = span.attributes;
  if (a["db.system"]) return { kind: a["db.system"], name: a["db.name"] || a["net.peer.name"] || a["db.system"] };
  if (a["messaging.system"]) return { kind: a["messaging.system"], name: a["messaging.destination.name"] || a["messaging.system"] };
  if (a["peer.service"]) return { kind: "service", name: a["peer.service"] };
  if (span.kind === "client" && (a["net.peer.name"] || a["http.url"])) {
    try { return { kind: "http", name: a["net.peer.name"] || new URL(a["http.url"]).host }; } catch { return { kind: "http", name: a["net.peer.name"] }; }
  }
  return null;
}

function statusOf(span: ObsSpan): string {
  return span.attributes["http.status_code"] || span.attributes["http.response.status_code"] || "";
}

/** A short tag for what a span calls: the database, queue or host, read from its attributes. */
function callTag(span: ObsSpan): { label: string; title: string } | null {
  const peer = inferred(span);
  if (!peer) return null;
  if (peer.kind === "service") return { label: `→ ${peer.name}`, title: `Calls ${peer.name}` };
  if (peer.kind === "http") return { label: `→ ${peer.name}`, title: `HTTP call to ${peer.name}` };
  return { label: `${peer.kind} · ${peer.name}`, title: `${peer.kind === span.attributes["db.system"] ? "Database" : "Queue"} ${peer.name} (${peer.kind})` };
}

/** A span id as logs and other tools print it: 16 hex. Tempo's JSON gives base64. */
/** The header's clock-skew badge: 10 ms or more, or at least 5% of the trace. */
export const skewShown = (skewMs: number, durationMs: number) => skewMs >= 1 && (skewMs >= 10 || skewMs >= 0.05 * durationMs);

export function spanIdHex(id: string): string {
  if (/^[0-9a-f]{16}$/i.test(id)) return id.toLowerCase();
  try {
    const bytes = atob(id);
    if (bytes.length !== 8) return id;
    return [...bytes].map((c) => c.charCodeAt(0).toString(16).padStart(2, "0")).join("");
  } catch { return id; }
}

/** Hover text for a waterfall row: when it started, how long, own time and share of the trace. */
function rowTitle(span: ObsSpan, total: number, crit?: number): string {
  const own = span.self_ms ?? span.duration_ms;
  const lines = [
    `${span.service} · ${span.name}`,
    `Starts at +${durationText(span.start_ms)} · lasts ${durationText(span.duration_ms)} (${((100 * span.duration_ms) / Math.max(total, 0.001)).toFixed(1)}% of the trace)`,
    `Own time ${durationText(own)}, waiting on child spans ${durationText(Math.max(span.duration_ms - own, 0))}`,
    `Kind ${span.kind}${statusOf(span) ? ` · HTTP ${statusOf(span)}` : ""}${span.error ? " · failed" : ""}`,
  ];
  if (span.events.length) lines.push(`${span.events.length} event${span.events.length === 1 ? "" : "s"}: ${[...new Set(span.events.map((e) => e.name))].slice(0, 4).join(", ")}`);
  if (crit) lines.push(`On the critical path: ${durationText(crit)} of the request waited on this span`);
  return lines.join("\n");
}

/** Span text that a search can match: name, service, attributes and where it ran. */
function haystack(span: ObsSpan): string {
  return [span.name, span.service, span.kind, ...Object.entries(span.attributes).map(([k, v]) => `${k}:${v}`), ...Object.entries(span.resource ?? {}).map(([k, v]) => `${k}:${v}`)].join(" ").toLowerCase();
}

/** Window around a span for its metrics: 15 minutes each side, not past now. */
function spanRange(traceStart: string, span: ObsSpan, minutes = 15): string {
  const at = new Date(traceStart).getTime() / 1000 + span.start_ms / 1000;
  const bounds = clampBounds({ from: at - minutes * 60, to: at + minutes * 60 });
  return bounds ? absoluteRange(bounds.from, bounds.to) : "1h";
}

// --- Flame graph ---

// Row pitch: a 24px bar and a 2px gap.
const FLAME_ROW = 26;

function FlameGraph({ spans, total, colorOf, matches, selected, onSelect }: {
  spans: ObsSpan[]; total: number; colorOf: (span: ObsSpan) => string; matches: (span: ObsSpan) => boolean; selected: string | null; onSelect: (id: string) => void;
}) {
  const [view, setView] = useState<{ from: number; to: number }>({ from: 0, to: total });
  const canvas = useRef<HTMLDivElement>(null);
  const [canvasPx, setCanvasPx] = useState(0);
  useEffect(() => {
    const el = canvas.current;
    if (!el) return;
    const measure = () => setCanvasPx(el.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const layout = useMemo(() => flameRows(spans), [spans]);
  const width = Math.max(view.to - view.from, 0.001);
  const depth = layout.rows;
  const rowOf = (span: ObsSpan) => layout.row.get(span.id) ?? span.depth;
  const ticks = Array.from({ length: 9 }, (_, i) => view.from + (width * i) / 8);
  const zoomed = view.from > 0 || view.to < total;
  const place = (from: number, to: number) => ({ left: `${((from - view.from) / width) * 100}%`, width: `${Math.max(((to - from) / width) * 100, 0.15)}%` });
  return <div className="obs-flame">
    <div className="obs-flame-ruler" aria-hidden="true">{ticks.map((t, i) => <span key={i} style={{ left: `${(i / 8) * 100}%` }}>{durationText(t)}</span>)}</div>
    <div ref={canvas} className="obs-flame-canvas" style={{ height: depth * FLAME_ROW }} role="list" aria-label="Flame graph">
      {spans.map((span) => {
        const end = span.start_ms + span.duration_ms;
        if (end < view.from || span.start_ms > view.to) return null;
        const from = Math.max(span.start_ms, view.from), to = Math.min(end, view.to);
        const fit = canvasPx ? flameLabelFit(((to - from) / width) * canvasPx) : "none";
        return <button key={span.id} type="button" role="listitem" title={`${span.service} · ${span.name} · ${durationText(span.duration_ms)}`} aria-label={`${span.service} ${span.name} ${durationText(span.duration_ms)}`}
          className={`obs-flame-span${span.id === selected ? " is-selected" : ""}${span.error ? " is-error" : ""}${matches(span) ? "" : " is-dim"}${fit === "none" ? " is-bare" : ""}`}
          style={{ ...place(from, to), top: rowOf(span) * FLAME_ROW, ["--c" as string]: colorOf(span) }}
          onClick={() => onSelect(span.id)} onDoubleClick={() => setView({ from: span.start_ms, to: end })}>
          {fit !== "none" && <span className="obs-flame-label">{spanLabel(span)}</span>}
          {fit === "full" && <span className="obs-flame-time">{durationText(span.duration_ms)}</span>}
        </button>;
      })}
    </div>
    <div className="obs-flame-foot">
      <div className="obs-flame-minimap" aria-hidden="true">
        {spans.map((span) => <span key={span.id} style={{ left: `${(span.start_ms / total) * 100}%`, width: `${Math.max((span.duration_ms / total) * 100, 0.3)}%`, top: `${(rowOf(span) / depth) * 100}%`, background: colorOf(span) }} />)}
        <span className="obs-flame-window" style={{ left: `${(view.from / total) * 100}%`, width: `${(width / total) * 100}%` }} />
      </div>
      <small className="muted">Double-click a span to zoom in.</small>
      {zoomed && <button type="button" className="btn btn-secondary" onClick={() => setView({ from: 0, to: total })}>Reset zoom</button>}
    </div>
  </div>;
}

type WaterfallChip = "critical" | "errors" | "slow";
const WF_CHIPS: Array<[WaterfallChip, string, string]> = [
  ["critical", "Critical path", "Spans the request waited on end to end"],
  ["errors", "Errors", "Spans that failed, with the calls leading to them"],
  ["slow", "High latency", "Spans whose own time (less their children) is in the slowest tenth of this trace, 1 ms or more"],
];
const WF_INDENT = 14;

/** The whole trace in miniature; drag across it to zoom the timeline, double-click to reset. */
function WaterfallOverview({ spans, total, colorOf, zoom, onZoom }: { spans: ObsSpan[]; total: number; colorOf: (span: ObsSpan) => string; zoom: { from: number; to: number } | null; onZoom: (z: { from: number; to: number } | null) => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ a: number; b: number } | null>(null);
  const at = (x: number) => { const r = box.current!.getBoundingClientRect(); return (x - r.left) / Math.max(r.width, 1); };
  const ticks = [0, 0.25, 0.5, 0.75, 1];
  const step = Math.max(1, Math.ceil(spans.length / 120));
  const shown = drag ? zoomWindow(drag.a, drag.b, 0) : zoom;
  return <div className="obs-wf-overview">
    <div className="obs-wf-overview-ruler" aria-hidden="true">{ticks.map((t) => <span key={t} style={{ left: `${t * 100}%` }}>{durationText(t * total)}</span>)}</div>
    <div ref={box} className="obs-wf-overview-canvas" role="slider" aria-label="Zoom the timeline: drag to pick a range, double-click to reset" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round((zoom?.from ?? 0) * 100)} tabIndex={0}
      onPointerDown={(e) => { e.currentTarget.setPointerCapture(e.pointerId); const x = at(e.clientX); setDrag({ a: x, b: x }); }}
      onPointerMove={(e) => drag && setDrag({ a: drag.a, b: at(e.clientX) })}
      onPointerUp={() => { if (drag) { const z = zoomWindow(drag.a, drag.b); if (z) onZoom(z); } setDrag(null); }}
      onDoubleClick={() => onZoom(null)}
      onKeyDown={(e) => { if (e.key === "Escape") onZoom(null); }}>
      {ticks.slice(1, -1).map((t) => <i key={t} className="obs-wf-overview-tick" style={{ left: `${t * 100}%` }} />)}
      {spans.filter((_, i) => i % step === 0).map((span, i, list) => <span key={span.id} style={{ left: `${(span.start_ms / total) * 100}%`, width: `${Math.max((span.duration_ms / total) * 100, 0.3)}%`, top: `${6 + (i / Math.max(list.length, 1)) * 34}px`, background: span.error ? "var(--red-500)" : colorOf(span) }} />)}
      {shown && <b className="obs-wf-overview-window" style={{ left: `${shown.from * 100}%`, width: `${(shown.to - shown.from) * 100}%` }} />}
    </div>
  </div>;
}

function Waterfall({ spans, total, colorOf, matches, filtering, selected, onSelect, critical, joined }: { spans: ObsSpan[]; total: number; colorOf: (span: ObsSpan) => string; matches: (span: ObsSpan) => boolean; filtering: boolean; selected: string | null; onSelect: (id: string) => void; critical?: Map<string, number>; joined?: Map<string, StitchConfidence> }) {
  const [collapsed, setCollapsed] = useState<Set<string>>(() => initiallyCollapsed(spans));
  const [chips, setChips] = useState<Set<WaterfallChip>>(new Set());
  const [zoom, setZoom] = useState<{ from: number; to: number } | null>(null);
  const slow = useMemo(() => slowSpans(spans), [spans]);
  const cover = useMemo(() => childCover(spans), [spans]);
  // A child in its parent's service names only the operation: the service colour is enough.
  const serviceOf = useMemo(() => new Map(spans.map((s) => [s.id, s.service])), [spans]);
  const chipHit = (chip: WaterfallChip, span: ObsSpan) => chip === "critical" ? !!critical?.get(span.id) : chip === "errors" ? span.error : slow.has(span.id);
  const counts = useMemo(() => Object.fromEntries(WF_CHIPS.map(([c]) => [c, spans.filter((s) => chipHit(c, s)).length])) as Record<WaterfallChip, number>, [spans, critical, slow]);
  const keep = filtering || chips.size ? (span: ObsSpan) => matches(span) && [...chips].every((c) => chipHit(c, span)) : undefined;
  const rows = waterfallRows(spans, filtering || chips.size ? new Set() : collapsed, keep);
  const from = (zoom?.from ?? 0) * total;
  const width = ((zoom?.to ?? 1) - (zoom?.from ?? 0)) * total || 1;
  const toggle = (id: string, open?: boolean) => setCollapsed((prev) => { const next = new Set(prev); if (open ?? next.has(id)) next.delete(id); else next.add(id); return next; });
  const parents = spans.filter((_, i) => spans[i + 1]?.depth > spans[i].depth).map((s) => s.id);
  const ticks = [0, 0.25, 0.5, 0.75, 1];
  return <div className="obs-waterfall">
    <WaterfallOverview spans={spans} total={total} colorOf={colorOf} zoom={zoom} onZoom={setZoom} />
    <div className="obs-wf-filters" role="group" aria-label="Show only">
      {WF_CHIPS.map(([chip, label, hint]) => <button key={chip} type="button" className={`obs-wf-chip${chips.has(chip) ? " is-on" : ""}`} aria-pressed={chips.has(chip)} title={hint} disabled={!counts[chip]}
        onClick={() => setChips((prev) => { const next = new Set(prev); if (next.has(chip)) next.delete(chip); else next.add(chip); return next; })}>{label} <span className="obs-tab-count">{counts[chip]}</span></button>)}
      <span className="obs-wf-filters-end">
        {zoom && <button type="button" className="obs-link" onClick={() => setZoom(null)}>Reset zoom ({durationText(from)} – {durationText(from + width)})</button>}
        {!filtering && !chips.size && parents.length > 0 && <>
          <button type="button" className="obs-link" onClick={() => setCollapsed(new Set())}>Expand all</button>
          <button type="button" className="obs-link" onClick={() => setCollapsed(new Set(parents))}>Collapse all</button>
        </>}
      </span>
    </div>
    <div className="obs-wf-head" aria-hidden="true">
      <span>{filtering || chips.size ? `${rows.length} of ${spans.length} span${spans.length === 1 ? "" : "s"}` : `${spans.length} span${spans.length === 1 ? "" : "s"}`}</span>
      <span className="obs-wf-ruler">{ticks.map((t) => <span key={t} style={{ left: `${t * 100}%` }}>{durationText(from + t * width)}</span>)}</span>
    </div>
    <div className="obs-wf-rows" role="tree" aria-label="Waterfall trace">
      {rows.length === 0 && <p className="muted obs-wf-empty">No span matches these filters.</p>}
      {rows.map(({ span, children, descendants, guides, last }) => {
        const open = !collapsed.has(span.id) || filtering || chips.size > 0;
        const left = ((span.start_ms - from) / width) * 100;
        const right = ((span.start_ms + span.duration_ms - from) / width) * 100;
        const visible = right >= 0 && left <= 100;
        const barLeft = Math.max(left, 0);
        const barWidth = Math.max(Math.min(right, 100) - barLeft, 0.3);
        const crit = critical?.get(span.id);
        const tag = callTag(span);
        const status = statusOf(span);
        // Child time inside the bar, faded, so the solid part is the span's own work.
        const spanTo = span.start_ms + span.duration_ms;
        const faded = span.duration_ms > 0 ? (cover.get(span.id) ?? []).map(([a, b]) => [((a - span.start_ms) / span.duration_ms) * 100, ((b - a) / span.duration_ms) * 100] as const) : [];
        const marks = span.events.filter((e) => e.offset_ms >= 0 && span.start_ms + e.offset_ms <= spanTo + 0.001);
        return <div key={span.id} role="treeitem" aria-level={span.depth + 1} aria-selected={span.id === selected} aria-expanded={children ? open : undefined} tabIndex={span.id === selected ? 0 : -1}
          className={`obs-wf-row${span.id === selected ? " is-selected" : ""}${filtering && !matches(span) ? " is-dim" : ""}${crit ? " is-critical" : ""}${span.error ? " is-error" : ""}`}
          title={rowTitle(span, total, crit)}
          onClick={() => onSelect(span.id)}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSelect(span.id); }
            else if (e.key === "ArrowRight" && children) toggle(span.id, true);
            else if (e.key === "ArrowLeft" && children) toggle(span.id, false);
            else if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); const sib = (e.key === "ArrowDown" ? e.currentTarget.nextElementSibling : e.currentTarget.previousElementSibling) as HTMLElement | null; sib?.focus(); }
          }}>
          <span className="obs-wf-name">
            {guides.map((on, l) => <i key={l} className={`obs-wf-guide${on ? " is-on" : ""}`} style={{ left: `${l * WF_INDENT + 7}px` }} />)}
            {span.depth > 0 && <i className={`obs-wf-elbow${last ? " is-last" : ""}`} style={{ left: `${(span.depth - 1) * WF_INDENT + 7}px` }} />}
            <span className="obs-wf-label" style={{ paddingLeft: `${span.depth * WF_INDENT}px` }}>
              {children > 0
                ? <span className="obs-wf-toggle" aria-hidden="true" onClick={(e) => { e.stopPropagation(); if (!filtering && !chips.size) toggle(span.id); }}>{open ? "▾" : "▸"}</span>
                : <span className="obs-wf-toggle is-leaf" aria-hidden="true">–</span>}
              {serviceOf.get(span.parent_id) === span.service
                ? <span className="obs-wf-service is-same" style={{ borderColor: colorOf(span) }} title={span.service} />
                : <span className="obs-wf-service" style={{ borderColor: colorOf(span) }}>{span.service}</span>}
              <span className="obs-wf-op">{spanLabel(span)}</span>
              {tag && <span className="obs-wf-tag" title={tag.title}>{tag.label}</span>}
              {status && Number(status) >= 400 && <span className={statusClass(status)}>{status}</span>}
              <span className="obs-wf-dur">({durationText(span.duration_ms)})</span>
              {!open && descendants > 0 && <small className="obs-badge" title={`${descendants} spans folded`}>+{descendants}</small>}
              {joined?.get(span.id) && <JoinTag confidence={joined.get(span.id)!} />}
            </span>
          </span>
          <span className="obs-wf-track">
            {visible && <span className={`obs-wf-bar${span.error ? " is-error" : ""}`} style={{ left: `${barLeft}%`, width: `${barWidth}%`, background: span.error ? "var(--red-500)" : colorOf(span) }} />}
            {visible && faded.length > 0 && <span className="obs-wf-bar-inner" style={{ left: `${left}%`, width: `${right - left}%` }}>
              {faded.map(([at, w], i) => <i key={i} className="obs-wf-wait" style={{ left: `${at}%`, width: `${w}%` }} />)}
            </span>}
            {visible && marks.map((e, i) => {
              const at = ((span.start_ms + e.offset_ms - from) / width) * 100;
              if (at < 0 || at > 100) return null;
              const bad = e.name === "exception" || !!e.attributes["exception.type"];
              return <i key={`e${i}`} className={`obs-wf-event${bad ? " is-bad" : ""}`} style={{ left: `${at}%` }} title={`${bad ? e.attributes["exception.type"] || "exception" : e.name} at +${durationText(span.start_ms + e.offset_ms)}${e.attributes["exception.message"] ? `: ${e.attributes["exception.message"].slice(0, 160)}` : ""}`} />;
            })}
            {visible && <span className={`obs-wf-time${right > 82 ? (left > 18 ? " is-before" : " is-on-bar") : ""}`} style={right <= 82 ? { left: `calc(${right}% + 6px)` } : left > 18 ? { right: `calc(${100 - left}% + 6px)` } : { right: `calc(${100 - Math.min(right, 100)}% + 4px)` }}>{durationText(span.duration_ms)}</span>}
          </span>
        </div>;
      })}
    </div>
  </div>;
}

/** Marks a span the join attached from another trace, and says it was inferred. */
function JoinTag({ confidence }: { confidence: StitchConfidence }) {
  return <small className="obs-badge" title={CONFIDENCE_HINT[confidence]}>{CONFIDENCE_LABEL[confidence]}</small>;
}

function SpanList({ spans, totalSelf, onSelect }: { spans: ObsSpan[]; totalSelf: number; onSelect: (id: string) => void }) {
  const groups = useMemo(() => {
    const map = new Map<string, { service: string; name: string; count: number; total: number; self: number; errors: number; first: string }>();
    for (const s of spans) {
      const key = `${s.service}\u0000${s.name}`;
      const g = map.get(key) ?? { service: s.service, name: s.name, count: 0, total: 0, self: 0, errors: 0, first: s.id };
      g.count++; g.total += s.duration_ms; g.self += s.self_ms ?? 0; g.errors += s.error ? 1 : 0;
      map.set(key, g);
    }
    return [...map.values()].sort((a, b) => b.self - a.self);
  }, [spans]);
  return <div className="table-wrap ui-analytics-table-shell">
    <table className="ui-analytics-table obs-table">
      <thead><tr><th>Resource</th><th>Service</th><th className="num">Span</th><th className="num">Average</th><th className="num">Total</th><th className="num">% exec</th><th className="num">Error</th></tr></thead>
      <tbody>{groups.map((g) => <tr key={`${g.service}/${g.name}`}>
        <td><button type="button" className="obs-link" onClick={() => onSelect(g.first)}><code>{g.name}</code></button></td>
        <td>{g.service}</td><td className="num">{g.count}</td><td className="num">{durationText(g.total / g.count)}</td><td className="num">{durationText(g.total)}</td>
        <td className="num">{totalSelf ? `${((100 * g.self) / totalSelf).toFixed(1)}%` : "-"}</td>
        <td className={`num${g.errors ? " is-bad" : ""}`}>{g.errors}</td>
      </tr>)}</tbody>
    </table>
  </div>;
}

function Attributes({ entries }: { entries: Array<[string, string]> }) {
  if (!entries.length) return null;
  return <div className="obs-attrs">{entries.map(([key, value]) => <div key={key} className="obs-attr"><span>{key}</span><code>{value}</code></div>)}</div>;
}

const ATTRIBUTE_GROUPS: Array<[string, RegExp]> = [["HTTP", /^(http|url|user_agent)\./], ["Database", /^db\./], ["Messaging", /^messaging\./], ["Network", /^(net|server|client|network)\./]];

const statusClass = (status: string) => `obs-status${Number(status) >= 500 ? " is-bad" : Number(status) >= 400 ? " is-warn" : " is-ok"}`;
const CLIENT_LABEL: Record<string, string> = { bot: "Bot", probe: "Health check", tool: "Script or tool", browser: "Browser", app: "App" };

function CopyButton({ text, label }: { text: string; label: string }) {
  return <button type="button" className="obs-icon-btn" title={`Copy ${label}`} aria-label={`Copy ${label}`} onClick={() => void navigator.clipboard?.writeText(text)}>⧉</button>;
}

/** Datadog's "HTTP Requests" section: what was asked, by whom, and the URL taken apart. */
function HttpSection({ http }: { http: HttpRequest }) {
  return <section className="obs-http">
    <h4>HTTP Request</h4>
    <dl className="obs-kv">
      {http.method && <><dt>Method</dt><dd><span className={`obs-method is-${http.method.toLowerCase()}`}>{http.method}</span></dd></>}
      {http.status && <><dt>Status code</dt><dd><span className={statusClass(http.status)}>{http.status}</span></dd></>}
      {http.url && <><dt>URL</dt><dd className="obs-http-url"><code>{http.url}</code><CopyButton text={http.url} label="URL" /></dd></>}
      {http.userAgent && <><dt>User agent</dt><dd className="obs-http-ua">
        <code>{http.userAgent}</code>
        {http.client && <span className={`obs-badge obs-client is-${http.client.kind}`} title="Read from the User-Agent, which a client can set to anything">{CLIENT_LABEL[http.client.kind]}: {http.client.name}</span>}
      </dd></>}
    </dl>
    {(http.host || http.path) && <>
      <h5>URL details</h5>
      <dl className="obs-kv">
        {http.host && <><dt>Host</dt><dd><code>{http.host}</code></dd></>}
        {http.path && <><dt>Path</dt><dd><code>{http.path}</code></dd></>}
        {http.route && http.route !== http.path && <><dt>Route</dt><dd><code>{http.route}</code></dd></>}
        {http.query.length > 0 && <><dt>Query</dt><dd><ul className="obs-http-query">{http.query.map(([k, v], i) => <li key={i}><code>{k}</code>{v !== "" && <> = <code className={v === "<redacted>" ? "muted" : undefined}>{v}</code></>}</li>)}</ul></dd></>}
      </dl>
    </>}
    {!http.userAgent && !http.host && http.path && <p className="muted obs-http-note">Host and User-Agent appear on spans from agent 0.16.7 onwards.</p>}
  </section>;
}

function Timing({ span, total }: { span: ObsSpan; total: number }) {
  const own = span.self_ms ?? span.duration_ms;
  return <section className="obs-span-timing">
    <h4>Timing</h4>
    <dl className="obs-kv">
      <dt>Starts</dt><dd>+{durationText(span.start_ms)} <small className="muted">after the trace began</small></dd>
      <dt>Duration</dt><dd>{durationText(span.duration_ms)} <small className="muted">{((100 * span.duration_ms) / Math.max(total, 0.001)).toFixed(1)}% of the trace</small></dd>
      <dt>Own time</dt><dd>{durationText(own)} <small className="muted">waiting on child spans {durationText(Math.max(span.duration_ms - own, 0))}</small></dd>
      {(span.skew_ms ?? 0) >= 1 && <><dt>Clock skew</dt><dd>moved {durationText(span.skew_ms ?? 0)} to sit inside its parent</dd></>}
      <dt>Span ID</dt><dd className="obs-kv-copy"><code>{spanIdHex(span.id)}</code><CopyButton text={spanIdHex(span.id)} label="span id" /></dd>
      {span.parent_id && <><dt>Parent ID</dt><dd className="obs-kv-copy"><code>{spanIdHex(span.parent_id)}</code><CopyButton text={spanIdHex(span.parent_id)} label="parent span id" /></dd></>}
    </dl>
    {span.events.length > 0 && <>
      <h5>Events</h5>
      <ul className="obs-span-events">{span.events.map((e, i) => <li key={i} className={e.name === "exception" || e.attributes["exception.type"] ? "is-bad" : undefined}>
        <small className="muted">+{durationText(span.start_ms + e.offset_ms)}</small> <code>{e.name}</code>
        {Object.entries(e.attributes).filter(([k]) => k !== "exception.stacktrace").slice(0, 6).map(([k, v]) => <span key={k} className="obs-span-event-attr"><span className="muted">{k}</span> {v.length > 160 ? `${v.slice(0, 160)}…` : v}</span>)}
      </li>)}</ul>
    </>}
  </section>;
}

function Overview({ span, total }: { span: ObsSpan; total: number }) {
  const peer = inferred(span);
  const http = httpRequestOf(span.attributes);
  const entries = Object.entries(span.attributes).filter(([k]) => !http || !HTTP_SHOWN.has(k)).sort(([a], [b]) => a.localeCompare(b));
  const grouped = ATTRIBUTE_GROUPS.map(([label, re]) => [label, entries.filter(([k]) => re.test(k))] as const);
  const rest = entries.filter(([k]) => !ATTRIBUTE_GROUPS.some(([, re]) => re.test(k)));
  const replay = observationLink(span.attributes["openreplay.session_url"] ?? "", "replay");
  return <div className="obs-span-overview">
    <dl className="obs-kv">
      <dt>Service</dt><dd>{span.service}</dd>
      {peer && <><dt>Inferred service</dt><dd>{peer.name} <small className="muted">({peer.kind})</small></dd></>}
      <dt>Span kind</dt><dd>{span.kind}</dd>
      {span.resource?.["service.version"] && <><dt>Version</dt><dd>{span.resource["service.version"]}</dd></>}
      {span.resource?.["deployment.environment.name"] && <><dt>Env</dt><dd>{span.resource["deployment.environment.name"]}</dd></>}
      {span.resource?.["k8s.pod.name"] && <><dt>Pod</dt><dd>{span.resource["k8s.namespace.name"]}/{span.resource["k8s.pod.name"]}</dd></>}
      {span.resource?.["k8s.node.name"] && <><dt>Node</dt><dd>{span.resource["k8s.node.name"]}</dd></>}
    </dl>
    <Timing span={span} total={total} />
    {http && <HttpSection http={http} />}
    {replay && <p><a className="btn btn-secondary" href={replay} target="_blank" rel="noopener noreferrer">Open the OpenReplay session recording</a></p>}
    {grouped.map(([label, list]) => list.length > 0 && <section key={label}><h4>{label}</h4><Attributes entries={[...list]} /></section>)}
    {rest.length > 0 && <section><h4>Other</h4><Attributes entries={rest} /></section>}
  </div>;
}

function Errors({ api, workspace, trace, span }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan }) {
  const exceptions = span.events.filter((e) => e.name === "exception" || e.attributes["exception.type"]);
  const ref = useMemo(() => {
    const code = sourceOfResource(span.resource);
    return code && { ...code, trace_id: originTraceId(span, trace) };
  }, [span, trace]);
  const source = useMemo<StackSource | null>(() => ref ? { ref, read: (f) => api.source(workspace.cluster, workspace.project, ref, f) } : null, [api, workspace.cluster, workspace.project, ref]);
  if (!span.error && !exceptions.length) return <p className="muted obs-empty">This span has no error.</p>;
  return <div className="obs-span-errors">
    {span.error && <div className="notice error">{span.status_message || "This span ended in an error."}{statusOf(span) ? ` · HTTP ${statusOf(span)}` : ""}</div>}
    <DiagnosisCard type={exceptions[0]?.attributes["exception.type"] ?? ""} message={exceptions[0]?.attributes["exception.message"] || span.status_message} status={statusOf(span)} />
    {exceptions.map((e, i) => <article key={i} className="card obs-span-event">
      <strong>{e.attributes["exception.type"] || e.name}</strong> <small className="muted">+{durationText(e.offset_ms)}</small>
      {e.attributes["exception.message"] && <p>{e.attributes["exception.message"]}</p>}
      {e.attributes["exception.stacktrace"] && <StackView text={e.attributes["exception.stacktrace"]} source={source} />}
    </article>)}
    {span.error && !exceptions.length && <p className="muted">The span recorded no exception, so there is no stack. Its logs (Logs tab) usually hold one; an OpenTelemetry SDK in the app records exceptions on spans.</p>}
  </div>;
}

function Infrastructure({ api, workspace, trace, span }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan }) {
  const ns = span.resource?.["k8s.namespace.name"], pod = span.resource?.["k8s.pod.name"];
  const range = spanRange(trace.start, span);
  const { data, error } = usePageData<ObsPodMetrics | null>(() => ns && pod ? api.pod(workspace.cluster, workspace.project, range, ns, pod) : Promise.resolve(null), [api, workspace.cluster, workspace.project, range, ns, pod]);
  if (!ns || !pod) return <p className="muted obs-empty">This span carries no pod name.</p>;
  if (error) return <p className="muted obs-empty">{error === "pod not found" ? "This pod is no longer seen in the workspace." : error}</p>;
  if (!data) return <Skeleton lines={4} />;
  return <div className="obs-page">
    <dl className="obs-kv">
      <dt>Pod</dt><dd><EntityLink entity={{ kind: "namespace", name: data.namespace }} />/<EntityLink entity={{ kind: "pod", namespace: data.namespace, name: data.pod }} code /></dd><dt>Node</dt><dd>{data.node ? <EntityLink entity={{ kind: "node", name: data.node }} /> : "-"}</dd><dt>Phase</dt><dd>{data.phase || "-"}</dd><dt>Restart</dt><dd>{data.restarts ?? "-"}</dd>
    </dl>
    <p className="muted">15 minutes before and after the span (it ran at {new Date(new Date(trace.start).getTime() + span.start_ms).toLocaleTimeString("en-GB")}).</p>
    <div className="obs-chart-grid">
      <TimeChart title="CPU" hint={data.cpu_limit_cores ? `limit ${Math.round(data.cpu_limit_cores * 1000)}m` : "core"} series={data.cpu} rangeKey={data.range} format={millicores} />
      <TimeChart title="Memory" hint={data.memory_limit_bytes ? `limit ${bytes(data.memory_limit_bytes)}` : "working set"} series={data.memory} rangeKey={data.range} format={(v) => bytes(v)} />
    </div>
  </div>;
}

function Metrics({ api, workspace, trace, span }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan }) {
  const range = spanRange(trace.start, span, 30);
  const entry = span.kind === "server" || span.kind === "consumer";
  const { data, error } = usePageData<ObsEndpointDetail | ObsServiceDetail>(() => entry ? api.endpoint(workspace.cluster, workspace.project, range, span.service, span.name) : api.service(workspace.cluster, workspace.project, span.service, range),
    [api, workspace.cluster, workspace.project, range, span.service, span.name, entry]);
  if (error) return <p className="muted obs-empty">This {entry ? "endpoint" : "service"}'s metrics are not available.</p>;
  if (!data) return <Skeleton lines={4} />;
  const errorSeries = "error_pct_series" in data ? data.error_pct_series : data.error_pct;
  return <div className="obs-page">
    <p className="muted">{entry ? `Endpoint ${span.name}` : `Service ${span.service}`}, 30 minutes before and after the span.</p>
    <div className="obs-chart-grid is-three">
      <TimeChart title="Requests/s" series={data.requests} rangeKey={data.range} format={perSecond} />
      <TimeChart title="Error rate" series={errorSeries} rangeKey={data.range} format={(v) => `${v.toFixed(1)}%`} />
      <TimeChart title="Latency" hint="p50 · p95 · p99" series={data.latency} rangeKey={data.range} format={(v) => ms(v)} />
    </div>
  </div>;
}


function Sql({ api, workspace, trace, span }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan }) {
  const queries = trace.spans.filter((s) => isDatabaseSpan(s.attributes) && (s.id === span.id || s.parent_id === span.id));
  if (!queries.length) return <p className="muted obs-empty">This span carries no query.</p>;
  return <div className="obs-page">{queries.map((q) => <article key={q.id} className="card obs-sql">
    <div className="obs-chart-heading"><h3>{databaseSystem(q.attributes) || "query"}{databaseName(q.attributes) ? ` · ${databaseName(q.attributes)}` : ""}</h3><small className="muted">{durationText(q.duration_ms)}</small></div>
    {statementOf(q.attributes) ? <pre>{formatSql(statementOf(q.attributes))}</pre> : <p className="muted">{[q.attributes["db.operation.name"] ?? q.attributes["db.operation"], q.attributes["db.collection.name"] ?? q.attributes["db.sql.table"]].filter(Boolean).join(" ")}</p>}
    {hasMonitoredQueries(q.attributes) && <QueryMatchLink api={api} workspace={workspace} traceId={trace.trace_id} spanId={q.id} />}
  </article>)}</div>;
}

function Profiles({ api, workspace, trace, span }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan }) {
  const range = spanRange(trace.start, span, 5);
  const own = usePageData<ObsProfile>(() => api.profile(workspace.cluster, workspace.project, range, span.service, { trace_id: originTraceId(span, trace) }), [api, workspace.cluster, workspace.project, range, span.service, trace.trace_id, span.id]);
  const around = usePageData<ObsProfile>(() => api.profile(workspace.cluster, workspace.project, range, span.service), [api, workspace.cluster, workspace.project, range, span.service]);
  if (own.data && own.data.total > 0) return <div className="obs-page">
    <p className="muted">CPU samples {span.service} took while running this trace ({ms(own.data.total / 1e6)} of CPU). The profiler samples about every 50 ms, so a short request shows only part of its work.</p>
    <ProfileFlame data={{ names: own.data.names, nodes: own.data.nodes, total: own.data.total }} />
  </div>;
  if (around.error) return <p className="muted obs-empty">No CPU profile for {span.service} around this time.</p>;
  if (!around.data || !own.data && !own.error) return <Skeleton lines={4} />;
  if (!around.data.functions.length) return <p className="muted obs-empty">The profile is empty in this range.</p>;
  return <div className="obs-page">
    <p className="muted">The profiler took no sample inside this trace. These are the functions using the most CPU in {span.service}, 5 minutes before and after the span.</p>
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Function</th><th className="num">Self</th><th className="num">Total</th></tr></thead>
      <tbody>{around.data.functions.slice(0, 15).map((f) => <tr key={f.name}><td><code className="obs-break">{f.name}</code></td><td className="num">{f.self_pct.toFixed(1)}%</td><td className="num">{f.total_pct.toFixed(1)}%</td></tr>)}</tbody>
    </table></div>
  </div>;
}

function SpanPane({ api, workspace, trace, span, totalSelf, colorOf, onTrace, joined }: { api: ObservabilityApi; workspace: ObsWorkspace; trace: ObsTraceDetail; span: ObsSpan; totalSelf: number; colorOf: (span: ObsSpan) => string; onTrace: (id: string) => void; joined?: StitchConfidence }) {
  const [tab, setTab] = useState<SpanTab>("overview");
  const at = new Date(trace.start).getTime() / 1000 + span.start_ms / 1000;
  const { data: rank } = usePageData(() => api.spanPercentile(workspace.cluster, workspace.project, span.service, span.name, span.duration_ms, at), [api, workspace.cluster, workspace.project, span.id]);
  const peer = inferred(span);
  const logs = trace.logs.filter((l) => !l.service || l.service === span.service);
  // No line carries the trace id: what the span's pod wrote in the same seconds.
  const spanAt = new Date(trace.start).getTime() + span.start_ms;
  const nearby = logs.length ? [] : (trace.nearby_logs ?? []).filter((l) => l.pod === span.resource?.["k8s.pod.name"] && new Date(l.time).getTime() >= spanAt - 2000 && new Date(l.time).getTime() <= spanAt + span.duration_ms + 2000);
  const sqlCount = trace.spans.filter((s) => isDatabaseSpan(s.attributes) && (s.id === span.id || s.parent_id === span.id)).length;
  const errorCount = (span.error ? 1 : 0) + span.events.filter((e) => e.name === "exception").length;
  const share = totalSelf ? (100 * (span.self_ms ?? 0)) / totalSelf : 0;
  const tabs: Array<readonly [SpanTab, string, number?]> = [["overview", "Overview"], ["errors", "Errors", errorCount || undefined], ["infra", "Infrastructure"], ["metrics", "Metrics"], ["logs", "Logs", logs.length || nearby.length || undefined]];
  if (sqlCount) tabs.push(["sql", "SQL Queries", sqlCount]);
  tabs.push(["profiles", "Profiles"]);
  return <section className="obs-span-pane" aria-label="Selected span">
    <header className="obs-span-head">
      <span className="obs-span-service"><span className="obs-dot" style={{ background: colorOf(span) }} />{span.service}</span>
      {peer && <><span aria-hidden="true">→</span><span className="obs-span-service is-peer">{peer.name}</span><small className="muted">via {peer.kind}</small></>}
      <code className="obs-span-name">{spanLabel(span)}</code>
      {joined && <JoinTag confidence={joined} />}
      {rank?.percentile !== null && rank?.percentile !== undefined && <PercentileBadge p={rank.percentile} against="the same operation" />}
      <span className="obs-span-dur">{durationText(span.duration_ms)}</span>
      <span className="obs-span-share" title="This span's own time as a share of the whole trace"><span style={{ width: `${Math.min(100, share)}%` }} /></span>
      <small className="muted">{share.toFixed(2)}% total exec time</small>
    </header>
    <Tabs value={tab} onChange={setTab} tabs={tabs} label="Span details" />
    <div className="obs-span-body">
      {tab === "overview" && <Overview span={span} total={trace.duration_ms} />}
      {tab === "errors" && <Errors api={api} workspace={workspace} trace={trace} span={span} />}
      {tab === "infra" && <Infrastructure api={api} workspace={workspace} trace={trace} span={span} />}
      {tab === "metrics" && <Metrics api={api} workspace={workspace} trace={trace} span={span} />}
      {tab === "logs" && (logs.length ? <LogTable lines={logs} onTrace={onTrace} /> : nearby.length ? <>
        <p className="muted">{span.service} does not write the trace ID to its logs. These lines came from the same pod within 2 seconds of this span, so some may belong to other requests.</p>
        <LogTable lines={nearby} onTrace={onTrace} />
      </> : <p className="muted obs-empty">{trace.logs_pending ? "Reading logs…" : `No logs from ${span.service} around this span.`}</p>)}
      {tab === "sql" && <Sql api={api} workspace={workspace} trace={trace} span={span} />}
      {tab === "profiles" && <Profiles api={api} workspace={workspace} trace={trace} span={span} />}
    </div>
  </section>;
}

// --- Panel ---

/**
 * A trace as the agent captured it, and once read, the connected request its
 * spans join into (phase 15.8): joined when the join found calls, else plain.
 * A failure of the connected read keeps the plain trace, silently.
 */
export function useConnectedTrace(api: ObservabilityApi, workspace: ObsWorkspace, traceId: string) {
  // An old link or a pasted id may be short (Tempo drops leading zeros) or a traceparent: ask and compare in the 32-hex form the API answers with.
  const wanted = normalizeTraceId(traceId) ?? plainTraceId(traceId).toLowerCase();
  const plain = usePageData<ObsTraceDetail>(() => api.trace(workspace.cluster, workspace.project, wanted), [api, workspace.cluster, workspace.project, wanted]);
  // Ask for the connected request only when a span carries a key the join uses.
  const askConnected = !!plain.data && plain.data.trace_id === wanted && needsConnected(plain.data.spans);
  const connected = usePageData<ObsTraceDetail | null>(() => askConnected ? api.trace(workspace.cluster, workspace.project, wanted, true) : Promise.resolve(null), [api, workspace.cluster, workspace.project, wanted, askConnected]);
  const [aloneFor, setAloneFor] = useState("");
  useEffect(() => { setAloneFor(""); }, [wanted]);
  const joinedData = connected.data && plainTraceId(connected.data.trace_id) === wanted && isJoined(connected.data) ? connected.data : null;
  const showJoined = !!joinedData && aloneFor !== wanted;
  const data = showJoined ? joinedData : plain.data;
  // Still joining: the plain trace is in, the connected one is being read.
  const joining = askConnected && !connected.data && !connected.error;
  return { data, error: plain.error, wanted, joinedData, showJoined, joining, setAloneFor };
}

export function TracePanel({ api, workspace, traceId, onTrace, onClose, onCopyLink }: { api: ObservabilityApi; workspace: ObsWorkspace; traceId: string; onTrace: (id: string) => void; onClose: () => void; onCopyLink: () => void }) {
  const { data, error, wanted, joinedData, showJoined, setAloneFor } = useConnectedTrace(api, workspace, traceId);
  const spans = data?.spans ?? [];
  const colors = useMemo(() => assignColors([...new Set(spans.map((s) => s.service))], SERIES_COLORS), [spans]);
  const colorOf = (span: ObsSpan) => colors.get(span.service) ?? SERIES_COLORS[0];
  const root = spans[0];
  const status = root ? statusOf(root) : "";
  const rootHttp = root ? httpRequestOf(root.attributes) : null;
  // A trace a browser started leads back to that visitor's session and replay, at the request.
  const nav = useObsNav();
  const time = useObsTime();
  const visit = data && plainTraceId(data.trace_id) === wanted ? browserSessionOf(data) : null;
  const openVisit = () => {
    if (!visit || !nav?.view) return;
    if (time) {
      const next = sessionRangeFor(time.range, visit.at);
      if (next !== time.range) time.setRange(next);
    }
    nav.view("rum-explorer", { session: visit.session, sessionApp: visit.app, sessionAt: visit.at });
  };
  const header = !data || !root ? <strong>Trace <code>{traceId.slice(0, 16)}…</code></strong> : <div className="obs-trace-head">
    <div className="obs-trace-crumbs">
      <span className="obs-span-service"><span className="obs-dot" style={{ background: colorOf(root) }} />{root.service}</span>
      <span aria-hidden="true">›</span><code>{root.name}</code>
      <span aria-hidden="true">›</span><span className="muted">trace_id</span>
      <code className="obs-trace-id">{plainTraceId(data.trace_id)}</code>
      <button type="button" className="obs-icon-btn" title="Copy trace id" aria-label="Copy trace id" onClick={() => void navigator.clipboard?.writeText(plainTraceId(data.trace_id))}>⧉</button>
    </div>
    <div className="obs-trace-meta">
      {data.root_percentile !== null && data.root_percentile !== undefined && <PercentileBadge p={data.root_percentile} against="the same endpoint" />}
      <span className="obs-trace-dur">⏱ {durationText(data.duration_ms)}</span>
      <span className="muted">Services <strong>{new Set(spans.map((sp) => sp.service)).size}</strong></span>
      <span className="muted">Spans <strong>{spans.length}</strong></span>
      {rootHttp?.method && <span className={`obs-method is-${rootHttp.method.toLowerCase()}`}>{rootHttp.method}</span>}
      {rootHttp?.url && <code className="obs-trace-url" title={rootHttp.url}>{rootHttp.url}</code>}
      {status && <span className={statusClass(status)}>{status}</span>}
      <span className="muted">{clock(data.start)}</span>
      {data.hidden_spans > 0 && <span className="muted" title="Spans from other workspaces are not shown">+{data.hidden_spans} spans outside the workspace</span>}
      {/* A browser and a server a few ms apart is ordinary: the header says so only when the shift
          can mislead (10 ms or more, or 5% of the trace); each moved span still says it in its panel. */}
      {skewShown(data.clock_skew_ms ?? 0, data.duration_ms) && <span className="obs-badge" title="Clocks differ between services (e.g. browser and server), so child spans were moved inside their parent">Clock skew {durationText(data.clock_skew_ms ?? 0)}, positions adjusted</span>}
      {joinedData && <span className="obs-joined-line">
        <span className="muted">{showJoined ? joinedSummary(joinedData) : "Showing this span only"}{showJoined && joinedData.stitched?.partial ? " (partial: some calls could not be followed)" : ""}</span>
        <button type="button" className="btn btn-secondary" onClick={() => setAloneFor(showJoined ? wanted : "")}>{showJoined ? "This span only" : "Connected request"}</button>
      </span>}
    </div>
  </div>;
  return <SidePanel label="Trace" onClose={onClose} header={header} actions={<>{visit && nav?.view && <button type="button" className="btn btn-secondary" onClick={openVisit} title={`Browser session ${visit.session} of ${visit.app}, at this request`}>View session &amp; replay</button>}<button type="button" className="btn btn-secondary" onClick={onCopyLink} title="Copy a link to this trace">Copy link</button></>}>
    {error ? <div className="notice error">{error === "trace not found" ? "Trace not found in this workspace. It may be past retention, belong to another workspace, or not be written yet (a trace can take a minute to arrive)." : error}</div>
      : !data || plainTraceId(data.trace_id) !== wanted || !root ? <Skeleton lines={10} />
      : <TraceView key={data.trace_id} api={api} workspace={workspace} data={data} onTrace={onTrace} />}
  </SidePanel>;
}

/**
 * A loaded trace: flame graph, waterfall, span list and map with the span
 * pane. The root cause (the deepest failing span) is selected first, and a
 * banner names it when the trace failed.
 */
export function TraceView({ api, workspace, data, onTrace, initialView = "waterfall" }: { api: ObservabilityApi; workspace: ObsWorkspace; data: ObsTraceDetail; onTrace: (id: string) => void; initialView?: View }) {
  const [view, setView] = useState<View>(initialView);
  const [search, setSearch] = useState("");
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [colorBy, setColorBy] = useState<"service" | "host">("service");
  const [selected, setSelected] = useState<string | null>(null);
  const spans = data?.spans ?? [];
  const joined = useMemo(() => confidenceById(data), [data]);
  const colorKey = (span: ObsSpan) => (colorBy === "host" ? span.resource?.["k8s.pod.name"] || span.resource?.["k8s.node.name"] || "(unknown)" : span.service);
  const colors = useMemo(() => assignColors([...new Set(spans.map(colorKey))], SERIES_COLORS), [spans, colorBy]);
  const colorOf = (span: ObsSpan) => colors.get(colorKey(span)) ?? SERIES_COLORS[0];
  const needle = search.trim().toLowerCase();
  const matches = (span: ObsSpan) => (!errorsOnly || span.error) && (!needle || needle.split(/\s+/).every((word) => haystack(span).includes(word)));
  const exec = useMemo(() => {
    const total = spans.reduce((sum, s) => sum + (s.self_ms ?? 0), 0);
    const per = new Map<string, number>();
    for (const s of spans) per.set(colorKey(s), (per.get(colorKey(s)) ?? 0) + (s.self_ms ?? 0));
    return { total, rows: [...per.entries()].sort((a, b) => b[1] - a[1]) };
  }, [spans, colorBy]);
  const cause = useMemo(() => rootCause(spans), [spans]);
  const critical = useMemo(() => criticalPath(spans), [spans]);
  const repeated = useMemo(() => repeatedInTrace(spans), [spans]);
  const current = spans.find((s) => s.id === selected) ?? cause.cause ?? spans[0];
  const errorCount = spans.filter((s) => s.error).length;
  // One span from the agent even after the join: still drawn as a one-row
  // waterfall, with a note saying why its calls are not in it.
  return <>
    {capturedAlone(spans) && <div className="obs-callout" role="note">{ALONE_NOTE}</div>}
    {cause.cause && <div className="obs-callout is-bad obs-rootcause">
      <strong>The error starts at</strong>{" "}
      <button type="button" className="obs-link" onClick={() => setSelected(cause.cause!.id)}><span className="obs-dot" style={{ background: colorOf(cause.cause) }} />{cause.cause.service} › <code>{cause.cause.name}</code></button>
      {cause.cause.status_message && <span className="muted"> · {cause.cause.status_message.slice(0, 200)}</span>}
      {cause.chain.length > 1 && <small className="muted obs-block">{cause.chain.length - 1} span{cause.chain.length > 2 ? "s" : ""} above it failed with it: {cause.chain.slice(0, -1).map((s) => s.service).filter((v, i, a) => a.indexOf(v) === i).join(" → ")}.{cause.branches > 1 ? ` ${cause.branches} branches failed on their own; this is the deepest.` : ""}</small>}
    </div>}
    {repeated.length > 0 && <div className="obs-callout is-warn" role="note">
      <strong>{repeated.some((r) => r.kind === "database") ? "N+1 in this request" : "Repeated calls in this request"}</strong>
      {repeated.slice(0, 4).map((r) => <div key={`${r.requestId}/${r.kind}/${r.system}/${r.name}`}>
        <button type="button" className="obs-link" onClick={() => { setSelected(r.firstId); setSearch(r.name); setView("waterfall"); }}>{r.service} › <code>{r.name}</code></button>
        <span className="muted"> {r.count}× {r.system ? `on ${r.system} ` : ""}· {durationText(r.totalMs)} in total{r.kind === "database" ? ": one query per item; load them in one" : ""}</span>
      </div>)}
    </div>}
    <div className="obs-trace">
          <Tabs value={view} onChange={setView} label="Trace view" tabs={[["waterfall", "Waterfall"], ["flame", "Flame Graph"], ["list", "Span List", spans.length], ["critical", "Critical path"], ["map", "Map"]]} />
          {view !== "map" && view !== "critical" && <div className="obs-trace-toolbar">
            <input type="search" aria-label="Filter spans" placeholder="Filter spans by attribute, e.g. db.system:postgresql" value={search} onChange={(e) => setSearch(e.target.value)} />
            <label className="obs-check"><input type="checkbox" checked={errorsOnly} onChange={(e) => setErrorsOnly(e.target.checked)} /> Error {errorCount > 0 && <span className="obs-tab-count is-bad">{errorCount}</span>}</label>
            <label className="obs-inline-label"><span>Color by</span><select value={colorBy} onChange={(e) => setColorBy(e.target.value as "service" | "host")}><option value="service">Service</option><option value="host">Host / pod</option></select></label>
          </div>}
          <div className={`obs-trace-main${view === "flame" ? " has-legend" : ""}`}>
            <div className="obs-trace-graph">
              {view === "flame" && <FlameGraph key={data.trace_id} spans={spans} total={Math.max(data.duration_ms, 0.001)} colorOf={colorOf} matches={matches} selected={current?.id ?? null} onSelect={setSelected} />}
              {view === "waterfall" && <Waterfall key={data.trace_id} spans={spans} total={Math.max(data.duration_ms, 0.001)} colorOf={colorOf} matches={matches} filtering={errorsOnly || !!needle} selected={current?.id ?? null} onSelect={setSelected} critical={critical.byId} joined={joined} />}
              {view === "list" && <SpanList spans={spans.filter(matches)} totalSelf={exec.total} onSelect={(id) => { setSelected(id); setView("waterfall"); }} />}
              {view === "critical" && <CriticalPathView spans={spans} critical={critical} colorOf={colorOf} onSelect={(id) => { setSelected(id); setView("waterfall"); }} />}
              {view === "map" && <TraceMap spans={spans} colorOf={colorOf} peerOf={inferred} critical={critical} onSelect={(id) => setSelected(id)} />}
            </div>
            {view === "flame" && <aside className="obs-exec" aria-label="Percent of execution time">
              <div className="obs-exec-head"><span>{colorBy === "service" ? "Service" : "Host / pod"}</span><span>% Exec Time</span></div>
              {exec.rows.map(([name, self]) => <div key={name} className="obs-exec-row" title={`${durationText(self)} self time`}>
                <span className="obs-dot" style={{ background: colors.get(name) }} /><span className="obs-exec-name">{name}</span>
                <span className="obs-exec-pct">{exec.total ? ((100 * self) / exec.total).toFixed(2) : "0"}%</span>
                <span className="obs-exec-bar"><span style={{ width: `${exec.total ? (100 * self) / exec.total : 0}%`, background: colors.get(name) }} /></span>
              </div>)}
            </aside>}
          </div>
          {current && <SpanPane key={current.id} api={api} workspace={workspace} trace={data} span={current} totalSelf={exec.total} colorOf={colorOf} onTrace={onTrace} joined={joined.get(current.id)} />}
        </div>
  </>;
}

/** Where a duration falls among the same calls in the hour before: amber from p90, red from p99, in words on hover. */
function PercentileBadge({ p, against }: { p: number; against: string }) {
  const tone = p >= 99 ? " is-bad" : p >= 90 ? " is-warn" : "";
  return <span className={`obs-badge${tone}`} title={`Slower than ${p}% of ${against} in the hour before${p >= 90 ? ": unusually slow" : ""}`}>p{p}</span>;
}
