import { useMemo, useState } from "react";
import { readLogLine, type LogLineView } from "../domain/observabilityLogLine.ts";
import { Bar, BarChart, CartesianGrid, Legend, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { Skeleton } from "../components/Skeleton.tsx";
import { usePaged } from "../components/Pager.tsx";
import type {
  ObservabilityApi,
  ObsLogLine,
  ObsLogs,
  ObsRum,
  ObsRumEvent,
  ObsSeries,
  ObsVital,
  ObsWorkspace,
} from "../api/observability.ts";
import { Stat, TimeChart, ms, usePageData, LoadError } from "./observabilityShared.tsx";
import { RumSetup } from "./ObservabilitySetupGuide.tsx";
import { GlobeMark } from "./mobileBrand.tsx";
import { RumProblems } from "./ObservabilityRumProblems.tsx";
import { BrowserLogo, SystemLogo } from "./webBrand.tsx";
import { VITAL_SCALES, vitalPosition } from "../domain/webVitals.ts";
import { EntityLink } from "./observabilityEntity.tsx";
import { rangeText, spansDays } from "../domain/observabilityQuery.ts";

// Observability phase 3: logs, traces and real user monitoring.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

/** Levels carry state, so they take the state colours; anything else is neutral. */
/** Worst first: it sits at the foot of the stack and leads the legend. */
const LEVEL_RANK: Record<string, number> = { fatal: 0, critical: 0, error: 1, warn: 2, warning: 2, info: 3, debug: 4, trace: 5 };
const levelRank = (name: string) => LEVEL_RANK[name.toLowerCase()] ?? 9;
const LEVEL_COLORS: Record<string, string> = { error: "var(--red-500)", warn: "var(--amber-500)", warning: "var(--amber-500)", info: "var(--blue-500)", debug: "var(--neutral-500)" };

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

function levelClass(level: string): string {
  if (level.startsWith("err") || level === "fatal" || level === "critical") return " is-bad";
  if (level.startsWith("warn")) return " is-warn";
  return "";
}

/** The row's level edge: error, warn, info, or neutral for debug and anything unlabelled. */
export function levelKey(level: string): string {
  const l = level.toLowerCase();
  const state = levelClass(l);
  return state === " is-bad" ? "error" : state === " is-warn" ? "warn" : l === "info" ? "info" : "other";
}

export function TraceLink({ id, onTrace }: { id: string; onTrace: (id: string) => void }) {
  if (!id) return <>-</>;
  return <button type="button" className="obs-link obs-mono" onClick={() => onTrace(id)} title="Open trace">{id.slice(0, 12)}…</button>;
}

// --- Logs ---

export function LogVolume({ volume, rangeKey, byLevel = true, note = "" }: { volume: ObsLogs["volume"]; rangeKey: string; byLevel?: boolean; note?: string }) {
  const rows = useMemo(() => {
    const byTime = new Map<number, Record<string, number>>();
    for (const line of volume) for (const p of line.points) {
      const row = byTime.get(p.t) ?? { t: p.t };
      row[line.name] = p.v;
      byTime.set(p.t, row);
    }
    return [...byTime.values()].sort((a, b) => a.t - b.t);
  }, [volume]);
  const long = spansDays(rangeKey);
  const label = (t: number) => {
    const date = new Date(t * 1000);
    const time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
    return long ? `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time;
  };
  const heading = <div className="obs-chart-heading"><h3>Log volume</h3><small className="muted">{byLevel ? `per level${volume.some((line) => line.name === "unknown") ? "; \"no level\" = not labelled by the store" : ""}` : note}</small></div>;
  if (rows.length < 2) return note ? <article className="card obs-chart">{heading}</article> : null;
  return <article className="card obs-chart">
    {heading}
    <ResponsiveContainer width="100%" height={160}>
      <BarChart data={rows} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
        <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
        <XAxis dataKey="t" tickFormatter={label} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} minTickGap={36} />
        <YAxis width={40} allowDecimals={false} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} />
        <Tooltip labelFormatter={(value) => label(Number(value))} />
        <Legend wrapperStyle={{ fontSize: 11 }} itemSorter={(item) => levelRank(String(item.dataKey ?? item.value ?? ""))} />
        {/* A few errors among thousands of info lines would be a sliver; they keep a visible height. */}
        {[...volume].sort((a, b) => levelRank(a.name) - levelRank(b.name)).map((line) => <Bar key={line.name} dataKey={line.name} name={line.name === "unknown" ? "no level" : line.name === "total" ? "all lines" : line.name} stackId="level" fill={LEVEL_COLORS[line.name.toLowerCase()] ?? (line.name === "total" ? "var(--blue-600)" : "var(--neutral-400)")} isAnimationActive={false}
          minPointSize={levelClass(line.name.toLowerCase()) ? (value) => (Number(value) > 0 ? 3 : 0) : undefined} />)}
      </BarChart>
    </ResponsiveContainer>
  </article>;
}

export function LogTable({ lines, onTrace, showService = true, footer }: { lines: ObsLogLine[]; onTrace: (id: string) => void; showService?: boolean; footer?: JSX.Element | null }) {
  const [open, setOpen] = useState<string | null>(null);
  const { page, pager } = usePaged(lines);
  return <>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-log-table">
        <thead><tr><th>Time</th>{showService && <th>Service</th>}<th>Level</th><th>Message</th><th>Trace</th></tr></thead>
        <tbody>{page.map((line, index) => { const v = readLogLine(line.level, line.message); const id = `${line.time}|${line.pod}|${index}`; return <tr key={id} className={`obs-log-row is-${levelKey(v.level)}${open === id ? " is-open" : ""}`}>
          <td className="obs-nowrap">{clock(line.time)}</td>
          {showService && <td>{line.service ? <EntityLink entity={{ kind: "service", name: line.service }} className="obs-service-tag" /> : "-"}</td>}
          <td><LogLevel view={v} /></td>
          <td className="obs-log-cell"><button type="button" className="obs-log-message" onClick={() => setOpen(open === id ? null : id)} aria-expanded={open === id}>{v.message}{v.fields > 0 && <span className="obs-log-fields">+{v.fields} fields</span>}</button>
            {open === id && <>{v.fields > 0 && <pre className="obs-log-raw">{line.message}</pre>}<small className="muted obs-log-meta">{[line.namespace, line.pod].filter(Boolean).join(" · ")}</small></>}</td>
          <td className="obs-log-trace"><TraceLink id={line.trace_id} onTrace={onTrace} /></td>
        </tr>; })}</tbody>
      </table>
    </div>
    {(pager || footer) && <div className="obs-trace-foot">{footer}{pager}</div>}
  </>;
}

/** The level a row shows; one read from the line itself (Loki said "unknown") is marked. */
export function LogLevel({ view }: { view: LogLineView }) {
  if (!view.level) return <span className="obs-log-level is-none">-</span>;
  return <span className={`obs-log-level${view.inferred ? " is-inferred" : ""}`} title={view.inferred ? "Read from the line" : undefined}>{view.level}</span>;
}

// --- RUM ---

const RATING_LABELS: Record<string, string> = { good: "good", "needs-improvement": "needs improvement", poor: "poor" };

function vitalValue(value: number | null, unit: string): string {
  if (value === null) return "-";
  if (unit === "ms") return ms(value);
  return value.toFixed(3);
}

/** One Web Vital: its p75, a rating badge, and a three-band meter with a marker where it sits. */
function VitalMeter({ vital }: { vital: ObsVital }) {
  const scale = VITAL_SCALES[vital.name.toUpperCase()];
  const at = vitalPosition(vital.name, vital.p75);
  const tone = vital.rating === "poor" ? "is-poor" : vital.rating === "needs-improvement" ? "is-needs" : vital.rating === "good" ? "is-good" : "is-none";
  const limit = (v: number) => (scale?.unit === "ms" ? ms(v) : String(v));
  return <div className={`obs-web-vital ${tone}`} title={scale?.what}>
    <div className="obs-web-vital-top"><span className="obs-web-vital-name">{vital.name}</span>{vital.rating && <span className="obs-web-vital-badge">{RATING_LABELS[vital.rating]}</span>}</div>
    <strong className="obs-web-vital-value">{vitalValue(vital.p75, vital.unit)}</strong>
    {scale && <><div className="obs-web-meter" role="img" aria-label={`${vital.name} ${vitalValue(vital.p75, vital.unit)}: good up to ${limit(scale.good)}, poor from ${limit(scale.poor)}`}>
      <span className="is-good" /><span className="is-needs" /><span className="is-poor" />
      {at !== null && <i style={{ left: `${at}%` }} />}
    </div>
    <div className="obs-web-meter-scale" aria-hidden="true"><span>{limit(scale.good)}</span><span>{limit(scale.poor)}</span></div></>}
  </div>;
}

function RumTable({ title, hint, rows, total, onTrace }: { title: string; hint: string; rows: ObsRumEvent[]; total?: number; onTrace: (id: string) => void }) {
  const [all, setAll] = useState(false);
  const cut = total !== undefined && total > rows.length;
  return <div className="obs-section">
    <div className="ui-analytics-section-heading"><div><h3>{title}{cut && <small className="muted"> · latest {rows.length} of {Math.round(total).toLocaleString("en-GB")}</small>}</h3><p className="muted">{hint}</p></div></div>
    {!rows.length ? <p className="muted obs-empty">None in this range.</p> : <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-rum-events">
        <thead><tr><th>Time</th><th>Application</th><th>Event</th><th>Page</th><th>Session</th><th>Trace</th></tr></thead>
        <tbody>{(all ? rows : rows.slice(0, 10)).map((row, index) => <tr key={`${row.time}-${index}`}>
          <td className="obs-nowrap">{clock(row.time)}</td>
          <td>{row.app}{(row.browser || row.os) && <span className="obs-web-agent">{row.browser && <span title={row.browser}><BrowserLogo name={row.browser} size={13} /></span>}{row.os && <span title={row.os}><SystemLogo name={row.os} size={13} /></span>}</span>}</td>
          <td className="obs-rum-event"><code title={row.message || undefined}>{row.message || "-"}</code>{row.status && !(row.message ?? "").includes(String(row.status)) ? <span className={`obs-web-status${row.status >= 500 ? " is-bad" : " is-warn"}`}>{row.status}</span> : null}</td>
          <td className="obs-break" title={row.page}>{row.page ? pagePath(row.page) : "-"}</td>
          <td className="obs-mono">{row.session || "-"}</td>
          <td><TraceLink id={row.trace_id} onTrace={onTrace} /></td>
        </tr>)}</tbody>
      </table>
    </div>}
    {rows.length > 10 && <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all ${rows.length}`}</button>}
  </div>;
}

/** A ranked list with bars, as Datadog's RUM summary widgets. */
export function RankList({ title, hint, rows, empty, format = (n) => Math.round(n).toLocaleString("en-GB"), icon }: { title: string; hint?: string; rows: Array<{ name: string; count: number }>; empty: string; format?: (n: number) => string; icon?: (name: string) => React.ReactNode }) {
  const max = Math.max(1, ...rows.map((r) => r.count));
  return <div className="card obs-rank">
    <h3>{title}{hint && <small className="muted"> · {hint}</small>}</h3>
    {!rows.length ? <p className="muted obs-empty">{empty}</p> : <ol className="obs-toplist obs-toplist-wide">{rows.map((r) => <li key={r.name}>
      <span className="obs-break" title={r.name}>{icon && <span className="obs-rank-icon">{icon(r.name)}</span>}{r.name}</span><span className="obs-toplist-bar"><span style={{ width: `${(r.count / max) * 100}%` }} /></span><strong>{format(r.count)}</strong></li>)}</ol>}
  </div>;
}

const pagePath = (url: string) => { try { return new URL(url).pathname || "/"; } catch { return url; } };
/** Page names for a list: the path alone, or host and path once pages come from more than one host (sit and uat). */
function pageNames(urls: string[]): (url: string) => string {
  const hosts = new Set(urls.map((u) => { try { return new URL(u).host; } catch { return ""; } }));
  if (hosts.size <= 1) return pagePath;
  // Path first, then the host's first label: "sit.shop.example.com/c/…" cut every row
  // to the same "sit-shop.auto2…". The full URL is the row's title.
  return (url) => { try { const u = new URL(url); return `${u.pathname || "/"} · ${u.host.split(".")[0]}`; } catch { return url; } };
}
/** Rows with the same name (two URLs with one path) added together, largest first. */
const mergeByName = (rows: Array<{ name: string; count: number }>) => [...rows.reduce((m, r) => m.set(r.name, (m.get(r.name) ?? 0) + r.count), new Map<string, number>())].map(([name, count]) => ({ name, count })).sort((a, b) => b.count - a.count);
const sumOf = (series: ObsSeries[] | undefined) => (series ?? []).reduce((total, line) => total + line.points.reduce((sum, p) => sum + p.v, 0), 0);

// Phase 11.4: Datadog's RUM summary — sessions and page views over time, Web
// Vitals now and over time, where users are (pages, browsers, systems), and
// what went wrong for them. The explorer holds the individual sessions.
export function RumTab({ api, workspace, range, tick, onTrace, onExplorer }: TabProps & { onTrace: (id: string) => void; onExplorer?: () => void }) {
  const { data, error } = usePageData<ObsRum>(() => api.rum(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const total = data.counts.reduce((sum, c) => sum + c.count, 0);
  if (!total) return <RumSetup workspace={workspace} />;
  const sessions = (data.browsers ?? []).reduce((sum, b) => sum + b.count, 0);
  // One note for the counted tiles ("in 24 hours"): a quiet morning is no
  // reason to claim the data starts later, so no "since" here.
  const span = `in ${rangeText(data.range)}`;
  const errors = data.counts.find((c) => c.name === "exception")?.count ?? 0;
  const msVitals = (data.vital_trend ?? []).filter((line) => line.name !== "CLS");
  const failedTotal = data.failed_total ?? data.failed_requests.length;
  const pageName = pageNames((data.top_pages ?? []).map((p) => p.name));
  const reading = (part: string) => data.pending?.includes(part) ?? false;
  const still = "still being read";
  return <div className="obs-page obs-web">
    <div className="obs-web-head">
      <span className="obs-web-product"><GlobeMark size={18} />Web Experience</span>
      <span className="obs-web-apps" aria-label="Applications">{data.apps.length ? data.apps.map((app) => <span key={app} className="obs-web-app">{app}</span>) : <span className="muted">{reading("apps") ? "Reading applications…" : "No application name sent"}</span>}</span>
      {onExplorer && <button type="button" className="btn btn-secondary obs-web-explore" onClick={onExplorer}>Open Web Explorer</button>}
    </div>
    <div className="card-grid obs-stats">
      {reading("sessions") ? <Stat label="Sessions" value="…" note={still} /> : <Stat label="Sessions" value={sessions.toLocaleString("en-GB")} note={span} />}
      {reading("pages") ? <Stat label="Page views" value="…" note={still} /> : <Stat label="Page views" value={Math.round(sumOf(data.page_views)).toLocaleString("en-GB")} note={span} />}
      <Stat label="JavaScript errors" value={Math.round(errors).toLocaleString("en-GB")} note={span} state={errors ? "warn" : undefined} />
      {reading("failed") ? <Stat label="Failed requests" value="…" note={still} /> : <Stat label="Failed requests" value={Math.round(failedTotal).toLocaleString("en-GB")} note={data.failed_total === undefined ? "max. 50 latest" : "fetch, XHR and documents, 4xx/5xx"} state={failedTotal ? "warn" : undefined} />}
    </div>
    {!reading("failed") && !reading("exceptions") && <RumProblems data={data} visitors={sessions} total={errors + failedTotal} onTrace={onTrace} />}
    {data.vitals.length > 0 && <section className="obs-web-vitals" aria-label="Web Vitals at p75">
      <h3>Web Vitals <small className="muted">75th percentile · empty when browsers sent none in this range</small></h3>
      {reading("vitals") ? <Skeleton lines={3} label="Loading Web Vitals" /> : <div className="obs-web-vital-grid">{data.vitals.map((vital) => <VitalMeter key={vital.name} vital={vital} />)}</div>}
    </section>}
    <div className="obs-chart-grid">
      {reading("sessions") ? <Skeleton lines={5} label="Loading sessions" /> : <TimeChart title="Active sessions" hint="distinct sessions per point" series={(data.sessions ?? []).map((l) => ({ ...l, name: "Session" }))} rangeKey={data.range} format={(value) => String(Math.round(value))} integer />}
      {reading("pages") ? <Skeleton lines={5} label="Loading page views" /> : <TimeChart title="Page views" series={(data.page_views ?? []).map((l) => ({ ...l, name: "Page views" }))} rangeKey={data.range} format={(value) => String(Math.round(value))} integer />}
      {reading("vitals") ? <Skeleton lines={5} label="Loading Web Vitals" /> : <TimeChart title="Web Vitals p75" hint="LCP and INP" series={msVitals} rangeKey={data.range} format={(value) => ms(value)} />}
      <TimeChart title="Browser activity" hint="events, measurements and errors per point" series={data.activity} rangeKey={data.range} format={(value) => String(Math.round(value))} integer />
    </div>
    <div className="obs-rank-grid">
      {reading("pages") ? <Skeleton lines={5} label="Loading top pages" /> : <RankList title="Top pages" hint="page views" rows={mergeByName((data.top_pages ?? []).map((p) => ({ name: pageName(p.name), count: p.count })))} empty="No page views yet." />}
      {reading("sessions") ? <Skeleton lines={5} label="Loading browsers" /> : <RankList title="Browser" rows={data.browsers ?? []} empty="No sessions yet." icon={(name) => <BrowserLogo name={name} />} />}
      {reading("sessions") ? <Skeleton lines={5} label="Loading operating systems" /> : <RankList title="Operating system" rows={data.systems ?? []} empty="No sessions yet." icon={(name) => <SystemLogo name={name} />} />}
    </div>
    {reading("failed") ? <Skeleton lines={4} label="Loading failed requests" /> : <RumTable title="Failed requests" hint="Browser requests (fetch, XHR, documents) answered with 4xx/5xx; the trace ID links to the backend." rows={data.failed_requests} total={failedTotal} onTrace={onTrace} />}
    {reading("exceptions") ? <Skeleton lines={4} label="Loading JavaScript errors" /> : <RumTable title="JavaScript errors" hint="Exceptions caught in the browser." rows={data.exceptions} total={errors} onTrace={onTrace} />}
  </div>;
}
