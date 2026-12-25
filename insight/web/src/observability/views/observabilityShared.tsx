import { timeTicks } from "../domain/timeTicks.ts";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode, type RefObject } from "react";
import { Area, CartesianGrid, ComposedChart, Line, ReferenceArea, ReferenceLine, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { absoluteRange, assignColors, clampBounds, isAbsolute, rangeBounds, spansDays } from "../domain/observabilityQuery.ts";
import { useObsTime } from "./observabilityKit.tsx";
import { AnimatedText, reducedMotion, useLiveTracker } from "./observabilityLive.tsx";
import { Icon, type IconName } from "../components/Icon.tsx";
import type { ObsBand, ObsSeries } from "../api/observability.ts";
import { NEAR_LIMIT } from "../domain/k8sPods.ts";
import { hostPlatform } from "../domain/hostPlatform.ts";
import { COVERAGE_HINT, coverageLabel } from "../domain/observabilityCoverage.ts";
import { RETRY_AFTER_MS, STACK_AFTER_MS, onlyRefreshChanged, refreshPressedSince, restAfter } from "../domain/observabilityRefresh.ts";
import { PENDING_REREADS, PENDING_REREAD_MS, STALE_REREADS, STALE_REREAD_MS, isPending, staleAgeOf } from "../domain/staleAge.ts";
import { METRIC_HUES, chartHue, metricHue, type MetricHue } from "../domain/observabilityHue.ts";
import { CHART_TWEEN_MS, blendRows, canTween, easeOut, type TweenRow } from "../domain/chartTween.ts";

// Formatting, charts and data loading shared by the Observability tabs.

/**
 * Series colours: identity only, never state (DESIGN.md, 2026-11-13). Green, amber,
 * orange and red mean good, watch and bad on these pages, so a series never wears
 * them: a line coloured like "bad" reads as an alert when it is only the third pod.
 */
export const SERIES_COLORS = Array.from({ length: 8 }, (_, i) => `var(--series-${i + 1})`);

/** A horizontal threshold on a chart (a vital's good and poor bands); tone is the state it starts. */
export interface ChartThreshold { value: number; label: string; tone: "ok" | "warn" | "bad" }
const THRESHOLD_COLOR: Record<ChartThreshold["tone"], string> = { ok: "var(--green-500)", warn: "var(--amber-500)", bad: "var(--red-500)" };

export { METRIC_HUES, metricHue, type MetricHue };

/** A service keeps its colour wherever it shows: on the map, in the breakdown, in tags. */
export function serviceColor(name: string): string {
  let hash = 0;
  for (const c of name) hash = (hash * 31 + c.charCodeAt(0)) | 0;
  return SERIES_COLORS[Math.abs(hash) % SERIES_COLORS.length];
}

/** How often an open page re-reads (see observabilityLive.tsx). */

export const workspaceKey = (w: { cluster: string; project: string }) => `${w.cluster}/${w.project}`;

export function fixed(value: number | null | undefined, digits: number, suffix = ""): string {
  return value === null || value === undefined ? "-" : `${value.toFixed(digits)}${suffix}`;
}

/** Requests per second; a trickle that would round to 0.00 reads "< 0.01", so it is not taken for none. */
export const rps = (value: number | null | undefined) => (value !== null && value !== undefined && value > 0 && value < 0.005 ? "< 0.01" : fixed(value, value !== null && value !== undefined && value < 10 ? 2 : 1));
export const pct = (value: number | null | undefined) => fixed(value, 1, "%");
// Under 1 ms keeps two decimals: a fast call read "0 ms", as if it never ran.
export const ms = (value: number | null | undefined) => (value === null || value === undefined ? "-" : value >= 1000 ? `${(value / 1000).toFixed(2)} s` : value > 0 && value < 1 ? `${value.toFixed(2)} ms` : `${Math.round(value)} ms`);
/** Thousandths of a core; below 10m one decimal, so a quiet pod's axis does not read 1m, 1m, 2m, 2m. */
export const millicores = (value: number | null | undefined) => {
  if (value === null || value === undefined) return "-";
  const m = value * 1000;
  return `${m > 0 && m < 10 ? String(Math.round(m * 10) / 10) : Math.round(m)}m`;
};

export function bytes(value: number | null | undefined): string {
  if (value === null || value === undefined) return "-";
  if (value >= 1 << 30) return `${(value / (1 << 30)).toFixed(2)} GiB`;
  // Under 1 MiB read as KiB (an index of 212 KiB was "0 MiB").
  if (value >= 1 << 20) return `${Math.round(value / (1 << 20))} MiB`;
  if (value >= 1024) return `${Math.round(value / 1024)} KiB`;
  return `${Math.round(value)} B`;
}

export function timeLabel(rangeKey: string) {
  const long = spansDays(rangeKey);
  return (t: number) => {
    const date = new Date(t * 1000);
    const time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
    return long ? `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time;
  };
}

/** One row per timestamp, one column per series, for recharts. */
type ChartRow = Record<string, number | [number, number]> & { t: number };

const bandKey = (name: string) => `${name} · expected`;
const forecastKey = (name: string) => `${name} · forecast`;
const compareKey = (name: string, label: string) => `${name} · ${label}`;

/** The same lines one day or week earlier, already moved forward to line up (phase 15.3); drawn dashed. */
export interface ChartCompare { label: string; series: ObsSeries[] }

function chartRows(series: ObsSeries[], bands: ObsBand[] = [], forecast: ObsSeries[] = [], compare?: ChartCompare): ChartRow[] {
  const rows = new Map<number, ChartRow>();
  const row = (t: number) => {
    const found = rows.get(t) ?? { t };
    rows.set(t, found);
    return found;
  };
  for (const line of series) for (const point of line.points) row(point.t)[line.name] = point.v;
  for (const band of bands) for (const point of band.points) row(point.t)[bandKey(band.name)] = [point.lo, point.hi];
  for (const line of forecast) for (const point of line.points) row(point.t)[forecastKey(line.name)] = point.v;
  for (const line of compare?.series ?? []) for (const point of line.points) row(point.t)[compareKey(line.name, compare!.label)] = point.v;
  return [...rows.values()].sort((a, b) => a.t - b.t);
}

/** Frames of a chart's ease at most this often: ~30 a second keeps a page of charts light. */
const TWEEN_FRAME_MS = 32;

/**
 * The rows a chart draws: on a live refresh they ease from what is on screen
 * to the new answer (domain/chartTween.ts), lines moving to their new values
 * and a new point growing out of the line's end; otherwise the answer as it
 * is. A refresh that lands mid-ease starts from where the lines are.
 */
function useTweenedRows<R extends TweenRow>(rows: R[], on: boolean): R[] {
  const [shown, setShown] = useState(rows);
  const onScreen = useRef<R[]>(rows);
  useEffect(() => {
    const from = onScreen.current;
    if (!on || !canTween(from, rows) || document.visibilityState !== "visible") {
      onScreen.current = rows;
      setShown(rows);
      return;
    }
    let frame = 0, drawnAt = 0;
    const start = performance.now();
    const step = (now: number) => {
      const k = Math.min(1, (now - start) / CHART_TWEEN_MS);
      if (k < 1 && now - drawnAt < TWEEN_FRAME_MS) { frame = requestAnimationFrame(step); return; }
      drawnAt = now;
      const next = (k < 1 ? blendRows(from, rows, easeOut(k)) : rows) as R[];
      onScreen.current = next;
      setShown(next);
      if (k < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [rows, on]);
  return on ? shown : rows;
}

/** Whether an element is on screen; true where the browser cannot tell. */
function useOnScreen(element: RefObject<Element | null>) {
  const [seen, setSeen] = useState(true);
  useEffect(() => {
    const node = element.current;
    if (!node || typeof IntersectionObserver === "undefined") return;
    const watch = new IntersectionObserver((entries) => setSeen(entries.some((entry) => entry.isIntersecting)));
    watch.observe(node);
    return () => watch.disconnect();
  }, [element]);
  return seen;
}

/** Most lines one tooltip lists; a chart of one line per version or pod would otherwise fill the page. */
const TOOLTIP_ROWS = 8;

type TooltipEntry = { name?: unknown; value?: unknown; color?: string; stroke?: string; fill?: string };

const tooltipValue = (value: unknown) => (Array.isArray(value) ? Number(value[1]) : Number(value));

/** The hovered time's largest lines, highest first, and how many more there are. */
function TimeTooltip({ active, payload, label, timeLabel: toLabel, format }: { active?: boolean; payload?: readonly TooltipEntry[]; label?: unknown; timeLabel: (t: number) => string; format: (value: number) => string }): ReactNode {
  if (!active || !payload?.length) return null;
  // A filled chart draws each line twice (its area and its stroke): one row per name.
  const seen = new Set<string>();
  const entries = payload.filter((entry) => Number.isFinite(tooltipValue(entry.value)))
    .sort((a, b) => tooltipValue(b.value) - tooltipValue(a.value) || Number(Boolean(b.stroke && b.stroke !== "none")) - Number(Boolean(a.stroke && a.stroke !== "none")))
    .filter((entry) => { const name = String(entry.name); if (seen.has(name)) return false; seen.add(name); return true; });
  const shown = entries.slice(0, TOOLTIP_ROWS);
  const more = entries.length - shown.length;
  return <div className="obs-chart-tooltip">
    <b>{toLabel(Number(label))}</b>
    {shown.map((entry) => <div key={String(entry.name)}>
      <i style={{ background: entry.stroke && entry.stroke !== "none" ? entry.stroke : entry.fill ?? entry.color }} />
      <span title={String(entry.name)}>{String(entry.name)}</span>
      <strong>{Array.isArray(entry.value) ? `${format(Number(entry.value[0]))} – ${format(Number(entry.value[1]))}` : format(Number(entry.value))}</strong>
    </div>)}
    {more > 0 && <small className="muted">+{more} more</small>}
  </div>;
}

/** A vertical mark on a chart: a deployment. t is Unix seconds; label is the tooltip. */
export interface ChartMarker { t: number; label: string; faulty?: boolean }

/** The diamond at the top of a marker line; the browser shows its title as a tooltip. */
function MarkerLabel({ viewBox, label, faulty }: { viewBox?: { x?: number; y?: number }; label: string; faulty?: boolean }) {
  const x = viewBox?.x ?? 0, y = (viewBox?.y ?? 0) + 6;
  return <g className="obs-chart-marker" style={{ cursor: "help" }}>
    <title>{label}</title>
    <path d={`M${x} ${y - 6} l5 6 l-5 6 l-5 -6 z`} fill={faulty ? "var(--red-500)" : "var(--accent-color)"} stroke="var(--bg-card)" strokeWidth={1} />
  </g>;
}

/** A value-axis label on one line: recharts' own tick breaks a label into words when it measures it wide. */
function ValueTick(props: unknown) {
  const { x, y, payload, tickFormatter } = props as { x: number; y: number; payload: { value: number }; tickFormatter?: (value: number) => string };
  return <text x={x} y={y} dy="0.32em" textAnchor="end" fill="var(--text-muted)" fontSize={11}>{tickFormatter ? tickFormatter(payload.value) : String(payload.value)}</text>;
}

export function TimeChart({ title, hint, series, rangeKey, format, unit, bands, forecast, markers, compare, colorOf, thresholds, integer, totals, zoom }: { integer?: boolean; title: string; hint?: string; series: ObsSeries[]; rangeKey: string; format: (value: number) => string; unit?: string; bands?: ObsBand[]; forecast?: ObsSeries[]; markers?: ChartMarker[]; compare?: ChartCompare;
  /** A colour that carries meaning (a vital's rating) instead of the name's identity colour. */
  colorOf?: (name: string) => string | undefined; thresholds?: ChartThreshold[];
  /** Each point counts what happened in its own step: the legend adds them up instead of averaging them. */
  totals?: boolean;
  /** For a share that stays near 100%: the axis spans the values, not 0 to 100, so a dip of a point shows. */
  zoom?: boolean }) {
  const answer = useMemo(() => chartRows(series, bands, forecast, compare), [series, bands, forecast, compare]);
  const label = timeLabel(rangeKey);
  // The value axis is as wide as its longest label ("2.79 GiB", "3000m"):
  // a fixed width wrapped the longer ones onto two clipped lines.
  const axisWidth = useMemo(() => {
    let top = 0;
    for (const line of [...series, ...(forecast ?? [])]) for (const p of line.points) if (Number.isFinite(p.v)) top = Math.max(top, Math.abs(p.v));
    const sample = [top, top * 0.75, top / 3].map((v) => `${format(v)}${unit ?? ""}`);
    const chars = Math.max(...sample.map((t) => t.length));
    return Math.min(104, Math.max(40, Math.round(chars * 6.6) + 16));
  }, [series, forecast, format, unit]);
  // Every value 0 (no errors at all): one "0" tick on the floor, not an invented 0–4 % scale.
  const flat = useMemo(() => {
    let any = false;
    for (const line of [...series, ...(forecast ?? []), ...(compare?.series ?? [])]) for (const p of line.points) {
      if (!Number.isFinite(p.v)) continue;
      if (p.v !== 0) return false;
      any = true;
    }
    return any && !(bands ?? []).some((b) => b.points.some((p) => p.hi > 0)) && !(thresholds ?? []).length;
  }, [series, forecast, compare, bands, thresholds]);
  const zoomed = useMemo((): [number, number] => {
    const values = series.flatMap((line) => line.points.map((p) => p.v)).filter((v) => Number.isFinite(v));
    const low = Math.min(...values, 100), high = Math.max(...values, low);
    const room = Math.max((high - low) * 0.25, 0.1);
    return [Math.max(0, Math.floor((low - room) * 10) / 10), Math.min(100, Math.ceil((high + room) * 10) / 10)];
  }, [series]);
  // A name keeps its colour on every chart (Datadog keeps a service's colour).
  const colors = useMemo(() => {
    const assigned = assignColors(series.map((line) => line.name), SERIES_COLORS);
    // A chart of one line is one metric: it wears that metric's colour, as its tile does.
    if (series.length === 1 && !colorOf) assigned.set(series[0].name, METRIC_HUES[chartHue(title, series[0].name)]);
    if (colorOf) for (const line of series) { const own = colorOf(line.name); if (own) assigned.set(line.name, own); }
    return assigned;
  }, [series, colorOf, title]);
  // Up to three lines are filled with a soft gradient (a monitoring chart's look); more stay lines.
  const fillId = `obs-fill-${useId().replace(/:/g, "")}`;
  const filled = series.length <= 3;
  // Dragging across a chart zooms the page into that window.
  const time = useObsTime();
  const [drag, setDrag] = useState<{ from: number; to: number } | null>(null);
  // The legend: a hovered name brings its line forward, a clicked one shows it alone.
  const [focus, setFocus] = useState<string | null>(null);
  const [only, setOnly] = useState<string | null>(null);
  // A chart that follows the current time marks its newest point with a pulse, and its lines
  // ease to new data; many lines (one per pod) stay still to keep the page light.
  const following = time !== null && !isAbsolute(time.range);
  // Draw in once. Recharts animates every data change, so a live refresh every
  // few seconds kept redrawing the lines from the left (cut lines, a lone dot).
  const drawn = useRef(false);
  const hasPoints = series.some((line) => line.points.length > 0);
  useEffect(() => { if (hasPoints) drawn.current = true; }, [hasPoints]);
  const animate = !drawn.current && series.length <= 12 && !reducedMotion();
  const box = useRef<HTMLElement>(null);
  // After it is drawn in, a chart on screen eases to each new answer (a live
  // refresh) instead of jumping; many lines, long series or reduced motion
  // stay still.
  const onScreen = useOnScreen(box);
  const rows = useTweenedRows(answer, drawn.current && onScreen && series.length <= 12 && answer.length <= 1500 && !reducedMotion());
  // One pulse per view (DESIGN.md › Motion): only the first chart on the page marks "now";
  // the others show it on hover. Checked after each render, as charts come and go.
  const [lead, setLead] = useState(false);
  useEffect(() => {
    const first = box.current !== null && document.querySelector(".obs-chart") === box.current;
    if (first !== lead) setLead(first);
  });
  const last = rows.length - 1;
  // The axis spans the chosen range, not just the data: charts on one page share
  // it, and 7 days with data in the last 4 hours read as 7 days, not 4 hours.
  const bounds = rangeBounds(rangeKey);
  const xDomain: [(min: number) => number, (max: number) => number] | [string, string] = bounds
    ? [(min: number) => Math.min(min, bounds.from), (max: number) => Math.max(max, bounds.to)]
    : ["dataMin", "dataMax"];
  // Labels across the whole range, not only where the data is.
  const xTicks = bounds ? timeTicks(bounds.from, bounds.to) : undefined;
  // A line with one point draws no segment: it gets a dot, or its legend entry shows nothing.
  const lone = useMemo(() => new Set(series.filter((line) => line.points.filter((p) => Number.isFinite(p.v)).length === 1).map((line) => line.name)), [series]);
  const loneDot = (props: unknown) => {
    const { cx, cy, stroke, key, value } = props as { cx?: number; cy?: number; stroke?: string; key?: string; value?: unknown };
    if (cx === undefined || cy === undefined || !Number.isFinite(cy) || value === undefined || value === null) return <g key={key} />;
    return <circle key={key} cx={cx} cy={cy} r={3} fill={stroke} />;
  };
  const nowDot = (props: unknown) => {
    const { cx, cy, index, stroke, key } = props as { cx?: number; cy?: number; index?: number; stroke?: string; key?: string };
    if (index !== last || cx === undefined || cy === undefined || !Number.isFinite(cy)) return <g key={key} />;
    return <g key={key} className="obs-chart-now"><circle cx={cx} cy={cy} r={6} fill={stroke} className="obs-chart-now-ring" /><circle cx={cx} cy={cy} r={3} fill={stroke} /></g>;
  };
  // recharts reports the hovered point by index; its row carries the time.
  const at = (state: unknown) => {
    const hovered = state as { activeTooltipIndex?: unknown; activeLabel?: unknown } | null;
    const row = rows[Number(hovered?.activeTooltipIndex)];
    const value = row ? row.t : Number(hovered?.activeLabel);
    return Number.isFinite(value) ? value : null;
  };
  const finish = () => {
    if (drag && time && drag.from !== drag.to) {
      const zoomed = clampBounds({ from: Math.min(drag.from, drag.to), to: Math.max(drag.from, drag.to) });
      if (zoomed) time.setRange(absoluteRange(zoomed.from, zoomed.to));
    }
    setDrag(null);
  };
  return <article ref={box} className={`card obs-chart obs-time-chart${lead ? " is-lead" : ""}`}>
    <div className="obs-chart-heading"><h3>{title}</h3>{hint && <small className="muted">{hint}</small>}</div>
    {rows.length < 2
      ? <EmptyState kind="no-data" />
      : <ResponsiveContainer width="100%" height="100%" minHeight={220}>
        <ComposedChart data={rows} margin={{ top: 6, right: 12, left: 0, bottom: 0 }} syncId="obs" style={time ? { cursor: "crosshair", userSelect: "none" } : undefined}
          onMouseDown={(state) => { const t = at(state); if (time && t !== null) setDrag({ from: t, to: t }); }}
          onMouseMove={(state) => { const t = at(state); if (drag && t !== null) setDrag({ ...drag, to: t }); }}
          onMouseUp={finish} onMouseLeave={() => setDrag(null)}>
          <defs>{filled && series.map((line, i) => <linearGradient key={line.name} id={`${fillId}-${i}`} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor={colors.get(line.name)} stopOpacity={series.length === 1 ? 0.28 : 0.16} /><stop offset="100%" stopColor={colors.get(line.name)} stopOpacity={0} /></linearGradient>)}</defs>
          <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
          <XAxis dataKey="t" type="number" domain={xDomain} scale="time" ticks={xTicks} tickFormatter={label} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} minTickGap={36} />
          <YAxis width={axisWidth} axisLine={false} tickLine={false} allowDecimals={!integer} {...(flat ? { domain: [0, 1], ticks: [0] } : zoom ? { domain: zoomed } : {})} tick={ValueTick} tickFormatter={(value: number) => `${format(value)}${unit ?? ""}`} />
          <Tooltip wrapperStyle={{ zIndex: 5, outline: "none" }} content={(props) => <TimeTooltip active={props.active} payload={props.payload as readonly TooltipEntry[] | undefined} label={props.label} timeLabel={label} format={format} />} />
          {bands?.map((band) => <Area key={bandKey(band.name)} type="monotone" dataKey={bandKey(band.name)} stroke="none" fill={colors.get(band.name)} fillOpacity={0.14} isAnimationActive={false} connectNulls legendType="none" />)}
          {forecast?.map((line) => <Line key={forecastKey(line.name)} type="linear" dataKey={forecastKey(line.name)} stroke={colors.get(line.name)} strokeWidth={1.5} strokeDasharray="5 4" dot={false} isAnimationActive={false} connectNulls legendType="none" />)}
          {compare?.series.map((line) => <Line key={compareKey(line.name, compare.label)} type="monotone" dataKey={compareKey(line.name, compare.label)} stroke={colors.get(line.name) ?? SERIES_COLORS[0]} strokeOpacity={0.55} strokeWidth={1.5} strokeDasharray="5 4" dot={false} activeDot={{ r: 3 }} isAnimationActive={false} connectNulls />)}
          {filled && series.map((line, i) => <Area key={`fill:${line.name}`} type="monotone" dataKey={line.name} stroke="none" fill={`url(#${fillId}-${i})`} hide={only !== null && only !== line.name}
            fillOpacity={focus && focus !== line.name ? 0.2 : 1} isAnimationActive={animate} animationDuration={700} animationEasing="ease-out" connectNulls legendType="none" tooltipType="none" activeDot={false} />)}
          {series.map((line) => <Line key={line.name} type="monotone" dataKey={line.name} stroke={colors.get(line.name)} strokeWidth={focus === line.name ? 2.6 : 1.8}
            strokeOpacity={focus && focus !== line.name ? 0.15 : 1} hide={only !== null && only !== line.name} dot={lone.has(line.name) ? loneDot : following && series.length <= 12 ? nowDot : false} activeDot={{ r: 4 }} isAnimationActive={animate} animationDuration={500} animationEasing="ease-out" connectNulls />)}
          {rows.length > 1 && markers?.filter((m) => m.t >= rows[0].t && m.t <= rows[last].t).map((m) => <ReferenceLine key={`${m.t}:${m.label}`} x={m.t} ifOverflow="hidden"
            stroke={m.faulty ? "var(--red-500)" : "var(--accent-color)"} strokeOpacity={0.6} strokeDasharray="3 3" label={<MarkerLabel label={m.label} faulty={m.faulty} />} />)}
          {thresholds?.map((th) => <ReferenceLine key={`th:${th.label}`} y={th.value} ifOverflow="extendDomain" stroke={THRESHOLD_COLOR[th.tone]} strokeOpacity={0.9} strokeDasharray="4 4"
            label={{ value: th.label, position: "insideBottomLeft", fill: "var(--text-muted)", fontSize: 11 }} />)}
          {drag && drag.from !== drag.to && <ReferenceArea x1={drag.from} x2={drag.to} fill="var(--accent-tint)" stroke="var(--accent-color)" strokeOpacity={0.4} />}
        </ComposedChart>
      </ResponsiveContainer>}
    {rows.length >= 2 && series.length > 1 && <ChartLegend series={series} colors={colors} format={format} totals={totals} focus={focus} only={only} compare={compare?.label}
      onFocus={setFocus} onOnly={(name) => setOnly((current) => (current === name ? null : name))} />}
  </article>;
}

const LEGEND_ROWS = 8;

/** Mean (or total) of a series' finite points, for ranking the legend. */
function statOf(points: ObsSeries["points"], totals?: boolean): number | null {
  const values = points.map((p) => p.v).filter((v): v is number => typeof v === "number" && Number.isFinite(v));
  return values.length ? values.reduce((sum, v) => sum + v, 0) / (totals ? 1 : values.length) : null;
}

/**
 * Every line is named under its chart, largest first, as Datadog lists a
 * graph's series: hovering a name brings its line forward, clicking shows it
 * alone. Past eight names the rest fold behind "+N more".
 */
function ChartLegend({ series, colors, format, totals, focus, only, compare, onFocus, onOnly }: {
  series: ObsSeries[]; colors: Map<string, string>; format: (value: number) => string; totals?: boolean; focus: string | null; only: string | null; compare?: string;
  onFocus: (name: string | null) => void; onOnly: (name: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const ranked = useMemo(() => series.map((line) => ({ name: line.name, stat: statOf(line.points, totals) }))
    .sort((a, b) => (b.stat ?? -Infinity) - (a.stat ?? -Infinity)), [series, totals]);
  const shown = open ? ranked : ranked.slice(0, LEGEND_ROWS);
  return <div className="obs-legend" onMouseLeave={() => onFocus(null)}>
    <ul>
      {shown.map((item) => <li key={item.name}>
        <button type="button" className={only === item.name ? "is-only" : only ? "is-hidden" : undefined} aria-pressed={only === item.name}
          title={only === item.name ? "Show every line" : `Show ${item.name} alone`}
          onMouseEnter={() => onFocus(item.name)} onFocus={() => onFocus(item.name)} onBlur={() => onFocus(null)} onClick={() => onOnly(item.name)}>
          <i style={{ background: colors.get(item.name) }} />
          <span className="obs-legend-name">{item.name}</span>
          {item.stat !== null && <span className="obs-legend-value">{totals ? "total" : "avg"} {format(item.stat)}</span>}
        </button>
      </li>)}
    </ul>
    <div className="obs-legend-foot">
      {ranked.length > LEGEND_ROWS && <button type="button" className="obs-legend-more" onClick={() => setOpen(!open)}>{open ? "Show fewer" : `+${ranked.length - LEGEND_ROWS} more`}</button>}
      {compare && <small className="muted">Dashed: {compare}</small>}
    </div>
  </div>;
}

/** A KPI tile: label, the number, an optional note and, under them, the trend over the range. */
export function Stat({ label, value, note, state, trend, color, title, delta, hue }: { label: string; value: string; note?: string; state?: "bad" | "warn"; trend?: ObsSeries["points"]; color?: string; title?: string; delta?: ReactNode; hue?: MetricHue }) {
  const kind = hue ?? metricHue(label);
  return <article className={`card obs-stat is-hue-${kind}${state ? ` is-${state}` : ""}${trend ? " has-trend" : ""}`} title={title}>
    <small>{label}</small><p className="obs-stat-value"><AnimatedText text={value} /></p>{delta}{note && <small className="muted">{note}</small>}
    {trend && <span className="obs-stat-trend"><Sparkline points={trend} color={color ?? (state === "bad" ? "var(--red-500)" : state === "warn" ? "var(--amber-500)" : METRIC_HUES[kind])} /></span>}
  </article>;
}

/** Adds series point by point (by timestamp), for a workspace-wide trend. */
/** A short utilisation bar for a 0–100 value, amber from 75 and red from 90. */
export function Meter({ value }: { value: number | null }) {
  if (value === null || !Number.isFinite(value)) return null;
  const state = value >= 90 ? " is-bad" : value >= 75 ? " is-warn" : "";
  return <span className={`obs-meter${state}`} aria-hidden="true"><span style={{ width: `${Math.max(0, Math.min(100, value))}%` }} /></span>;
}

/** A page or section with nothing to show yet: a mark, a line saying so, and what to do next. */
/** A view or section that could not be read: what happened, and that it retries by itself. */
export function LoadError({ message }: { message: string }) {
  return <div className="card obs-all-clear is-bad" role="alert"><span className="obs-all-clear-mark" aria-hidden="true"><Icon name="alert" /></span>
    <div className="obs-all-clear-body"><strong>This could not be loaded</strong><small className="muted">{message}</small>
      <small className="muted">It tries again at the next refresh; the refresh button at the top tries now.</small></div></div>;
}

export function EmptyCard({ icon, title, children, tone = "accent" }: { icon: IconName; title: string; children?: ReactNode; tone?: "accent" | "ok" | "bad" }) {
  return <div className={`card obs-all-clear is-${tone}`}><span className="obs-all-clear-mark" aria-hidden="true"><Icon name={icon} /></span>
    <div className="obs-all-clear-body"><strong>{title}</strong>{children}</div></div>;
}

export type EmptyKind = "no-data" | "not-collected" | "no-access";
const EMPTY_COPY: Record<EmptyKind, { title: string; hint: string | null }> = {
  "no-data": { title: "Nothing in this range", hint: "Try a wider time range." },
  "not-collected": { title: "Not collected in this workspace", hint: null },
  "no-access": { title: "You do not have access", hint: "Ask an administrator for the permission." },
};

/** An empty page says which of three it is: no data yet in the range, not collected here, or not allowed. */
export function EmptyState({ kind, what, children }: { kind: EmptyKind; what?: string; children?: ReactNode }) {
  const copy = EMPTY_COPY[kind];
  return <div className={`obs-empty-kind is-${kind}`} role="status">
    <strong>{copy.title}</strong>
    {(what || copy.hint) && <p>{what}{what && copy.hint ? " " : ""}{copy.hint}</p>}
    {children}
  </div>;
}

/** A code sample with a Copy button (Add Tracing, the setup guides). */
export function CopyBlock({ code, label }: { code: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    }).catch(() => undefined);
  };
  return <div className="obs-code">
    <div className="obs-code-head"><small className="muted">{label}</small><button type="button" className="btn btn-secondary obs-code-copy" onClick={copy} aria-label={`Copy ${label ?? "code"}`}>{copied ? "Copied" : "Copy"}</button></div>
    <pre tabIndex={0}><code>{code}</code></pre>
  </div>;
}

export function sumSeries(series: ObsSeries[] | undefined): ObsSeries["points"] {
  const totals = new Map<number, number>();
  for (const line of series ?? []) for (const p of line.points) if (Number.isFinite(p.v)) totals.set(p.t, (totals.get(p.t) ?? 0) + p.v);
  return [...totals].sort((a, b) => a[0] - b[0]).map(([t, v]) => ({ t, v }));
}

/** The highest value of any series at each timestamp. */
export function maxSeries(series: ObsSeries[] | undefined): ObsSeries["points"] {
  const peaks = new Map<number, number>();
  for (const line of series ?? []) for (const p of line.points) if (Number.isFinite(p.v)) peaks.set(p.t, Math.max(peaks.get(p.t) ?? -Infinity, p.v));
  return [...peaks].sort((a, b) => a[0] - b[0]).map(([t, v]) => ({ t, v }));
}

/**
 * A table row's trend (phase 11.1, Datadog's inline sparklines): a line over
 * the range, scaled between its own minimum and maximum so the shape shows,
 * with no axes. A flat series is a line through the middle; empty when the
 * series has fewer than two points.
 */
export function Sparkline({ points, color = "var(--blue-500)", label }: { points?: ObsSeries["points"]; color?: string; label?: string }) {
  const gradient = `spark-${useId().replace(/:/g, "")}`;
  const values = (points ?? []).filter((p) => Number.isFinite(p.v));
  if (values.length < 2) return <span className="obs-sparkline is-empty" aria-hidden="true" />;
  const w = 72, h = 20;
  const t0 = values[0].t, span = Math.max(1, values[values.length - 1].t - t0);
  const max = Math.max(...values.map((p) => p.v)), min = Math.min(...values.map((p) => p.v));
  const flat = max - min < Math.max(1e-9, Math.abs(max) * 1e-3);
  const y = (v: number) => (flat ? h / 2 : h - 2 - ((v - min) / (max - min)) * (h - 4));
  const line = values.map((p) => `${(((p.t - t0) / span) * w).toFixed(1)},${y(p.v).toFixed(1)}`).join(" ");
  const number = (v: number) => (Math.abs(v) >= 100 ? v.toFixed(0) : Math.abs(v) >= 1 ? v.toFixed(1) : v.toFixed(3));
  return <span className="obs-sparkline-box" title={`${label ? `${label}: ` : ""}now ${number(values[values.length - 1].v)}, low ${number(min)}, high ${number(max)}`}><svg className="obs-sparkline" viewBox={`0 0 ${w} ${h}`} width={w} height={h} role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true} preserveAspectRatio="none">
    <defs><linearGradient id={gradient} x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stopColor={color} stopOpacity={0.32} /><stop offset="100%" stopColor={color} stopOpacity={0} /></linearGradient></defs>
    <polygon className="obs-sparkline-fill" points={`0,${h} ${line} ${w},${h}`} fill={`url(#${gradient})`} />
    <polyline className="obs-sparkline-line" points={line} fill="none" stroke={color} strokeWidth={1.6} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
  </svg><span className="obs-sparkline-now" style={{ top: `calc(${(y(values[values.length - 1].v) / h) * 100}% - 2px)`, background: color }} aria-hidden="true" /></span>;
}

/** Looks a series up by name, for a table built from rows and a series list. */
export const seriesOf = (series: ObsSeries[] | undefined, name: string) => series?.find((s) => s.name === name)?.points;

export const errorState = (value: number | null) => (value === null ? undefined : value >= 5 ? "bad" : value >= 1 ? "warn" : undefined);
/** A trend line's colour: red or amber only when its state needs attention, quiet grey otherwise. */
export const stateTone = (state?: "bad" | "warn") => (state === "bad" ? "var(--red-500)" : state === "warn" ? "var(--amber-500)" : "var(--neutral-400)");

/**
 * Loads one page's data and re-loads it when its inputs change. A failed read
 * is retried once quietly; if the retry fails too and only the refresh beat
 * moved since the last answer, that answer stays on screen (the live badge
 * says the update failed) instead of the page turning into an error.
 */
let lastLoader = 0;

export function usePageData<T>(load: () => Promise<T>, deps: unknown[]): { data: T | null; error: string; stale: boolean } {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState("");
  // An older answer the server sent while it reads a newer one
  // (domain/staleAge.ts): the page asks again shortly, up to STALE_REREADS
  // times in a row, and the live badge says how old the data on screen is.
  const [again, setAgain] = useState(0);
  const rereads = useRef(0);
  const rereadTimer = useRef(0);
  // A part of an answer still being read (domain/staleAge.ts): the page
  // shows it and asks again at once, past the pacing a live beat keeps.
  const pendingRereads = useRef(0);
  const askNow = useRef(false);
  const loader = useRef(0);
  if (loader.current === 0) loader.current = ++lastLoader;
  // The inputs of the answer on screen.
  const answered = useRef<readonly unknown[] | null>(null);
  // deps names what load reads; load itself is a new closure every render.
  const run = useCallback(load, deps);
  // The live badge counts reads in flight and when the last one answered.
  const live = useLiveTracker();
  // The read in flight and when it left. A live beat that comes while a slow read is
  // still out waits for that answer instead of stacking another request behind it.
  const flight = useRef<{ asked: readonly unknown[]; at: number } | null>(null);
  // Only the newest read may write: a change of question starts a new one.
  const generation = useRef(0);
  // When the last read landed and how long it took: a slow read rests before the beat asks again.
  const pace = useRef<{ landed: number; took: number } | null>(null);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => () => { window.clearTimeout(rereadTimer.current); live?.stale?.(loader.current, null); }, [live]);
  useEffect(() => {
    const asked = deps;
    const out = flight.current;
    const pushed = askNow.current;
    askNow.current = false;
    if (out && Date.now() - out.at < STACK_AFTER_MS && onlyRefreshChanged(out.asked, asked)) return;
    const rested = pace.current;
    if (!pushed && !out && rested && onlyRefreshChanged(answered.current, asked) && Date.now() - rested.landed < restAfter(rested.took) && !refreshPressedSince(rested.landed)) return;
    const mine = ++generation.current;
    const startedAt = Date.now();
    flight.current = { asked, at: startedAt };
    let timer = 0;
    const current = () => mounted.current && generation.current === mine;
    const land = () => {
      if (generation.current !== mine) return;
      flight.current = null;
      pace.current = { landed: Date.now(), took: Date.now() - startedAt };
    };
    const ok = (value: T) => {
      live?.end(true);
      land();
      if (!current()) return;
      if (!onlyRefreshChanged(answered.current, asked)) { rereads.current = 0; pendingRereads.current = 0; }
      answered.current = asked;
      setData(value);
      setError("");
      const age = staleAgeOf(value);
      live?.stale?.(loader.current, age > 0 ? Date.now() - age * 1000 : null);
      window.clearTimeout(rereadTimer.current);
      if (isPending(value)) {
        if (pendingRereads.current < PENDING_REREADS) {
          pendingRereads.current += 1;
          rereadTimer.current = window.setTimeout(() => { askNow.current = true; setAgain((n) => n + 1); }, PENDING_REREAD_MS);
        }
        return;
      }
      pendingRereads.current = 0;
      if (age === 0) rereads.current = 0;
      else if (rereads.current < STALE_REREADS) {
        rereads.current += 1;
        // A slow answer rests first, as a live beat would (restAfter).
        const took = pace.current?.took ?? 0;
        rereadTimer.current = window.setTimeout(() => setAgain((n) => n + 1), Math.max(STALE_REREAD_MS, restAfter(took) + 50));
      }
    };
    const failed = (err: Error) => {
      live?.end(false);
      land();
      if (current() && !onlyRefreshChanged(answered.current, asked)) {
        setError(err.message);
        live?.stale?.(loader.current, null);
      }
    };
    live?.begin();
    run().then(ok).catch(() => {
      if (!current()) { live?.end(false); land(); return; }
      timer = window.setTimeout(() => {
        timer = 0;
        if (!current()) { live?.end(false); land(); return; }
        run().then(ok).catch(failed);
      }, RETRY_AFTER_MS);
    });
    return () => {
      // A retry that never ran still has to leave the badge's count.
      if (timer) { window.clearTimeout(timer); timer = 0; live?.end(false); land(); }
      // The next read asks anyway.
      window.clearTimeout(rereadTimer.current);
    };
    // deps is what run was built from; run changes exactly when they do.
    // again asks the same question once more after an older answer.
  }, [run, live, again]);
  // The answer on screen is for another question (search, range, workspace) while the new one is out.
  const stale = data !== null && !error && !onlyRefreshChanged(answered.current, deps);
  return { data, error, stale };
}


/** "Data since <date time>" when the trace store measured only the later part of the range; nothing otherwise. */
export function CoverageChip({ coveredFrom }: { coveredFrom?: string | null }) {
  const label = coverageLabel(coveredFrom);
  return label ? <span className="obs-chip" title={COVERAGE_HINT}>{label}</span> : null;
}

/** A share of a limit as a thin bar under the number: amber from 75%, red from 90%; nothing when there is no limit. */
export function LimitBar({ share, none = "No limit set" }: { share: number | null; none?: string }) {
  if (share === null) return <span className="obs-k8s-bar is-none" title={none} />;
  const tone = share >= NEAR_LIMIT ? " is-bad" : share >= 0.75 ? " is-warn" : "";
  return <span className={`obs-k8s-bar${tone}`} title={`${Math.round(share * 100)}%`}><span style={{ width: `${Math.min(100, share * 100)}%` }} /></span>;
}

/** What a node's pods request of what it can give, with the share as a bar; a node whose pods request nothing says so. */
export function NodeRequested({ used, total, format }: { used: number | null; total: number | null; format: (v: number | null) => string }) {
  const share = used === null || !total ? null : used / total;
  return <>
    {used === null ? <span className="muted" title="No pod of this workspace on this node sets a request">none</span> : format(used)}
    <span className="muted"> / {format(total)}</span>
    {share !== null && <small className="muted"> · {Math.round(share * 100)}%</small>}
    <LimitBar share={share} none="No requests on this node" />
  </>;
}

/** A node's roles; managed clusters label none, so the node pool stands in. */
export function NodeRole({ roles, node }: { roles: string[]; node: string }) {
  if (roles.length) return <>{roles.join(", ")}</>;
  const pool = hostPlatform(node, "").pool;
  return pool ? <span title="Managed nodes carry no role label; this is the node pool">worker <small className="muted">· pool {pool}</small></span> : <>-</>;
}
