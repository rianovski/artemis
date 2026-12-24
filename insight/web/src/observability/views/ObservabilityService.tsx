import { useContext, useMemo, useState } from "react";
import { ObsCanManage } from "./ObservabilitySetupGuide.tsx";
import { setupLink } from "../domain/observabilitySetupCatalog.ts";
import { rate as perSecond } from "../domain/rate.ts";
import { traceLabel } from "../domain/traceLabel.ts";
import { Icon } from "../components/Icon.tsx";
import { issueTitle } from "../domain/observabilityIssue.ts";
import { CartesianGrid, ResponsiveContainer, Scatter, ScatterChart, Tooltip, XAxis, YAxis, ZAxis } from "recharts";
import { Skeleton } from "../components/Skeleton.tsx";
import { podLines } from "../domain/k8sPods.ts";
import type { ObsSlos,
  ObservabilityApi, ObsOverview, ObsDependency, ObsDeployments, ObsServiceLinks, ObsErrors, ObsLogs, ObsPodMetrics, ObsScorecards, ObsSecurity, ObsServiceDetail, ObsServiceInsights, ObsTraces, ObsWorkloads, ObsWorkspace, ObsServiceDeployment, ObsLatencyBucket, ObsEndpoint, ObsProbeSummary, ObsOutgoingOperation, ObsPoint } from "../api/observability.ts";
import { spansDays } from "../domain/observabilityQuery.ts";
import { UNNAMED_OPERATION_HINT, isUnnamedOperation, longPollNote, operationLabel } from "../domain/observabilityOperations.ts";
import { CoverageChip, EmptyState, Sparkline, Stat, TimeChart, type ChartMarker, bytes, errorState, stateTone, millicores, ms, pct, rps, seriesOf, usePageData, LoadError } from "./observabilityShared.tsx";
import { ServiceCallsSection } from "./ObservabilityBreakdown.tsx";
import { cappedNote } from "../domain/observabilityCoverage.ts";
import { countText, endpointErrorRate, mapSide, sortEndpoints, spentText, type EndpointSort, type MapNode } from "../domain/observabilityServiceTables.ts";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { ConnectedTo, EntityLink } from "./observabilityEntity.tsx";
import { workloadOfPod } from "../domain/observabilityEntity.ts";
import { LogTable } from "./ObservabilityTelemetry.tsx";
import { Spark } from "./ObservabilityApm.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { AttentionCard, StatusCodesSection } from "./ObservabilityServiceInsights.tsx";
import { apdexLabel, apdexTrend, sortTraces, TRACE_SORTS, type TraceSort } from "../domain/observabilityInsights.ts";
import { chartCompare, compareMode, delta } from "../domain/observabilityCompare.ts";
import { CompareSelect, DeltaChip, useCompareChoice } from "./ObservabilityCompare.tsx";
import { LatencyHeatmap } from "./ObservabilityHeatmap.tsx";
import { OwnerLine, ServiceFacts } from "./ObservabilityServicePreview.tsx";
import { ALONE_NOTE, allCapturedAlone, serviceHealth, serviceKindLabel } from "../domain/observabilityServicePage.ts";
import { TechMark, languageMark } from "./techBrand.tsx";

// Observability phase 10.2: a service as its own workspace, after Datadog's
// service page — a header with env and version pickers and favourite, and a
// sub-menu of Summary, Resources, Deployments, Dependencies, Traces, Errors,
// Infrastructure, Databases, Logs, Scorecard and Security.

export type ServiceTab = "summary" | "linked" | "resources" | "deployments" | "dependencies" | "traces" | "errors" | "infrastructure" | "databases" | "logs" | "scorecard" | "security";

// The seven used during an investigation lead; the rest sit under "More" (2026-11-13). Every id still opens by address.
export const SERVICE_TABS: ReadonlyArray<readonly [ServiceTab, string]> = [
  ["summary", "Summary"], ["resources", "Resources"], ["traces", "Traces"], ["errors", "Errors"], ["dependencies", "Dependencies"], ["infrastructure", "Infrastructure"], ["logs", "Logs"],
  ["deployments", "Deployments"], ["databases", "Databases"], ["linked", "Linked"], ["scorecard", "Scorecard"], ["security", "Security"],
];

interface Props { api: ObservabilityApi; workspace: ObsWorkspace; service: string; range: string; tick: number }

const FAVOURITES = "artemis.observability.favourite_services";
const OLD_FAVOURITES = "console_obs_favourite_services";
function readFavourites(): string[] {
  try { return JSON.parse(localStorage.getItem(FAVOURITES) ?? localStorage.getItem(OLD_FAVOURITES) ?? "[]") as string[]; } catch { return []; }
}

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

// --- Pod side panel (also used by Infrastructure views) ---

export { PodPanel } from "./ObservabilityPodPanel.tsx";
import { PodPanel } from "./ObservabilityPodPanel.tsx";
import { ServiceLinksTab } from "./ObservabilityServiceLinks.tsx";
import { PEER_KINDS, peerKind } from "../domain/observabilityPeers.ts";
import { usePaged } from "../components/Pager.tsx";
import { logPages, samplePages, useMorePages } from "../components/OlderPages.tsx";

// --- Pieces ---


function DependencyTable({ title, hint, rows, reading, onOpen }: { title: string; hint: string; rows: ObsDependency[]; reading?: boolean; onOpen: (name: string) => void }) {
  const sorted = [...rows].sort((x, y) => (y.rps ?? -1) - (x.rps ?? -1) || x.service.localeCompare(y.service));
  return <div className="obs-section">
    <div className="obs-section-head"><h3>{title} {!reading && <span className="obs-tab-count">{rows.length}</span>}</h3><small className="muted">{hint}</small></div>
    {reading ? <Skeleton lines={4} label={`Loading ${title.toLowerCase()}`} /> : !rows.length ? <EmptyState kind="no-data" what="No peers in this range." /> : <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-dependency-table">
        <thead><tr><th>Peer</th><th className="num" title="Last 5 minutes; the line is the range">Requests/s</th><th className="num" title="Last 5 minutes; the line is the range">Error</th><th className="num" title="Last 5 minutes; the line is the range">p95</th></tr></thead>
        <tbody>{sorted.map((row) => <tr key={row.id ?? row.service}>
          <td><span className="obs-dependency-peer">{row.kind === "service" ? <button type="button" className="obs-link" onClick={() => onOpen(row.service)}>{row.service}</button> : <span className="obs-peer-plain" title="Not a traced service, so it has no page of its own"><Icon name={row.kind === "database" || row.kind === "cache" ? "database" : row.kind === "queue" ? "queue" : "globe"} />{row.service}</span>}<span className={`obs-chip obs-kind is-${row.kind}`}>{peerKind(row.kind).label}</span>{row.via && <span className="obs-chip" title="Called through a public address (its own hostname) that leads back in here.">via public address</span>}</span></td>
          <td className="num"><span className="obs-trend-cell">{rps(row.rps)}<Sparkline points={row.rps_trend} label={`${row.service} requests/s`} /></span></td>
          <td className={`num${errorState(row.error_pct) ? ` is-${errorState(row.error_pct)}` : ""}`}><span className="obs-trend-cell">{pct(row.error_pct)}<Sparkline points={row.error_trend} color={stateTone(errorState(row.error_pct))} label={`${row.service} error %`} /></span></td>
          <td className="num"><span className="obs-trend-cell">{ms(row.p95_ms ?? null)}<Sparkline points={row.p95_trend} color="var(--purple-500)" label={`${row.service} p95 ms`} /></span></td>
        </tr>)}</tbody>
      </table>
    </div>}
  </div>;
}

/** One box of the service's neighbour map. */
function MapBox({ node, x, y, width, onOpen }: { node: MapNode; x: number; y: number; width: number; onOpen: (name: string) => void }) {
  const state = errorState(node.error_pct);
  const open = node.members.length === 1 && node.kind === "service" ? () => onOpen(node.label) : undefined;
  const title = node.members.length > 1 ? node.members.map((m) => `${m.service}: ${rps(m.rps)} req/s, ${pct(m.error_pct)} errors`).join("\n") : undefined;
  return <g className={`obs-depmap-node is-${node.kind}${state ? ` is-${state}` : ""}${open ? " is-link" : ""}`} transform={`translate(${x},${y})`}
    onClick={open} onKeyDown={open ? (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); open(); } } : undefined}
    role={open ? "link" : undefined} tabIndex={open ? 0 : undefined} aria-label={open ? `Open ${node.label}` : undefined}>
    {title && <title>{title}</title>}
    <rect width={width} height={MAP_BOX} rx={6} />
    <text x={10} y={20} className="obs-depmap-name">{node.label.length > 30 ? `${node.label.slice(0, 29)}…` : node.label}</text>
    <text x={10} y={39} className="obs-depmap-meta">{rps(node.rps)} req/s</text>
    <text x={width - 10} y={39} textAnchor="end" className="obs-depmap-meta obs-depmap-err">{pct(node.error_pct)} err</text>
  </g>;
}

const MAP_BOX = 50, MAP_GAP = 12, MAP_W = 820, MAP_SIDE = 220;
/** A side with more peers than this is grouped by type (when grouping is on). */
const MAP_CROWD = 6;

/** The service's neighbour map: callers on the left, the service in the middle, what it calls on the right. */
function DependencyMap({ service, upstream, downstream, rps: serviceRps, errorPct, onOpen }: { service: string; upstream: ObsDependency[]; downstream: ObsDependency[]; rps: number | null; errorPct: number | null; onOpen: (name: string) => void }) {
  const crowded = Math.max(upstream.length, downstream.length) > MAP_CROWD;
  const [grouped, setGrouped] = useState(crowded);
  const left = mapSide(upstream, grouped && upstream.length > MAP_CROWD), right = mapSide(downstream, grouped && downstream.length > MAP_CROWD);
  if (!left.length && !right.length) return null;
  const rows = Math.max(left.length, right.length, 1);
  const height = rows * (MAP_BOX + MAP_GAP) + MAP_GAP;
  const top = (count: number, i: number) => (height - count * (MAP_BOX + MAP_GAP) + MAP_GAP) / 2 + i * (MAP_BOX + MAP_GAP);
  const cx = (MAP_W - MAP_SIDE) / 2, cy = (height - MAP_BOX - 18) / 2;
  const curve = (x1: number, y1: number, x2: number, y2: number) => `M${x1},${y1} C${(x1 + x2) / 2},${y1} ${(x1 + x2) / 2},${y2} ${x2},${y2}`;
  const center: MapNode = { key: service, label: service, kind: "service", rps: serviceRps, error_pct: errorPct, members: [] };
  return <article className="card obs-depmap">
    <div className="obs-chart-heading"><h3>Map</h3>
      <label className="obs-check"><input type="checkbox" checked={grouped} onChange={(e) => setGrouped(e.target.checked)} /> Group by type</label>
    </div>
    <svg viewBox={`0 0 ${MAP_W} ${height}`} role="img" aria-label={`${service}: ${upstream.length} callers, ${downstream.length} dependencies`}>
      <defs><marker id="obs-depmap-arrow" viewBox="0 0 8 8" refX={7} refY={4} markerWidth={7} markerHeight={7} orient="auto"><path d="M0,0 L8,4 L0,8 z" /></marker></defs>
      {left.map((n, i) => <path key={`l-${n.key}`} className={`obs-depmap-edge${errorState(n.error_pct) ? ` is-${errorState(n.error_pct)}` : ""}`} d={curve(MAP_SIDE, top(left.length, i) + MAP_BOX / 2, cx, cy + (MAP_BOX + 18) / 2)} markerEnd="url(#obs-depmap-arrow)" />)}
      {right.map((n, i) => <path key={`r-${n.key}`} className={`obs-depmap-edge${errorState(n.error_pct) ? ` is-${errorState(n.error_pct)}` : ""}`} d={curve(cx + MAP_SIDE, cy + (MAP_BOX + 18) / 2, MAP_W - MAP_SIDE, top(right.length, i) + MAP_BOX / 2)} markerEnd="url(#obs-depmap-arrow)" />)}
      {left.map((n, i) => <MapBox key={n.key} node={n} x={0} y={top(left.length, i)} width={MAP_SIDE} onOpen={onOpen} />)}
      <g className="obs-depmap-self"><MapBox node={center} x={cx} y={cy} width={MAP_SIDE} onOpen={onOpen} /><text x={cx + MAP_SIDE / 2} y={cy + MAP_BOX + 16} textAnchor="middle" className="obs-depmap-meta">{left.length ? `${left.length} caller${left.length === 1 ? "" : "s"}` : "no callers"} · {right.length ? `${right.length} ${right.length === 1 ? "dependency" : "dependencies"}` : "no dependencies"}</text></g>
      {right.map((n, i) => <MapBox key={n.key} node={n} x={MAP_W - MAP_SIDE} y={top(right.length, i)} width={MAP_SIDE} onOpen={onOpen} />)}
    </svg>
  </article>;
}

/** The change against one range earlier, when it is big enough to mean something. */
function Change({ now, before, neutral }: { now: number | null; before?: number | null; neutral?: boolean }) {
  if (now === null || before === null || before === undefined || before <= 0) return null;
  const change = ((now - before) / before) * 100;
  if (Math.abs(change) < 20) return null;
  return <small className={`obs-change${neutral ? "" : change > 0 ? " is-bad" : " is-good"}`} title={`${change > 0 ? "Up" : "Down"} ${Math.abs(Math.round(change))}% on the range before`}>{change > 0 ? "▲" : "▼"} {Math.abs(Math.round(change))}%</small>;
}

/** How long requests took over the range: one bar per latency bucket. */
export function LatencyDistribution({ buckets }: { buckets: ObsLatencyBucket[] }) {
  const total = buckets.reduce((sum, b) => sum + b.count, 0);
  if (!total) return null;
  const max = Math.max(...buckets.map((b) => b.count));
  const shown = buckets.filter((b, i) => b.count > 0 || buckets.slice(i).some((x) => x.count > 0));
  return <div className="card obs-latency-dist">
    <div className="obs-chart-heading"><h3>Latency distribution</h3><small className="muted">{Math.round(total).toLocaleString("en-GB")} requests in this range</small></div>
    <ol>{shown.map((b, i) => <li key={b.upper_ms ?? "rest"} title={`${Math.round(b.count).toLocaleString("en-GB")} requests (${((100 * b.count) / total).toFixed(1)}%)`}>
      <span className="obs-latency-count">{((100 * b.count) / total).toFixed(0)}%</span>
      <span className="obs-latency-bar"><span style={{ "--obs-share": `${(b.count / max) * 100}%` } as React.CSSProperties} /></span>
      <small className="muted">{b.upper_ms === null ? `> ${ms(shown[i - 1]?.upper_ms ?? 0)}` : `≤ ${ms(b.upper_ms)}`}</small>
    </li>)}</ol>
  </div>;
}

const METHODS = /^(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+(.+)$/;

/** "GET /a/b" as Datadog shows it: the method as a chip, then the path. */
function ResourceName({ name, displayName }: { name: string; displayName?: string }) {
  if (isUnnamedOperation(name, displayName)) return <code className="obs-unnamed" title={UNNAMED_OPERATION_HINT}>{operationLabel(name, displayName)}</code>;
  const parts = METHODS.exec(name);
  if (!parts) return <code>{name}</code>;
  return <><span className={`obs-method is-${parts[1].toLowerCase()}`}>{parts[1]}</span><code>{parts[2]}</code></>;
}

function Endpoints({ data, onEndpoint, limit }: { data: ObsServiceDetail; onEndpoint: (name: string) => void; limit?: number }) {
  const ranged = data.endpoints.some((row) => row.requests !== undefined && row.requests !== null);
  const [sort, setSort] = useState<EndpointSort>(ranged ? "total_s" : "rps");
  // The short list stands beside the error traces: its requests over the range say enough.
  const short = limit !== undefined && ranged;
  const rows = sortEndpoints(data.endpoints, sort).slice(0, limit ?? data.endpoints.length);
  if (data.pending?.includes("endpoints")) return <Skeleton lines={limit ?? 6} label="Loading resources" />;
  if (!data.endpoints.length) return <EmptyState kind="no-data" what="No requests in this range." />;
  const top = (key: (row: ObsEndpoint) => number | null | undefined) => Math.max(...data.endpoints.map((row) => key(row) ?? 0), 0);
  const most = { requests: top((r) => r.requests), total: top((r) => r.total_s), p95: top((r) => r.range_p95_ms ?? r.p95_ms), errors: top((r) => r.errors) };
  const bar = (value: number | null | undefined, max: number, tone = "") => <span className={`obs-bar${tone}`} aria-hidden="true"><span style={{ width: `${max ? ((value ?? 0) / max) * 100 : 0}%` }} /></span>;
  const head = (key: EndpointSort, label: string, title?: string) => <th className="num" title={title} aria-sort={sort === key ? "descending" : "none"}><button type="button" className={`obs-sort${sort === key ? " is-active" : ""}`} aria-pressed={sort === key} onClick={() => setSort(key)}>{label}</button></th>;
  return <div className="table-wrap ui-analytics-table-shell">
    <table className="ui-analytics-table obs-table obs-endpoint-table">
      <thead><tr><th>Resource</th>
        {ranged && head("requests", "Requests", "Requests in the range")}
        {ranged && head("total_s", "Total time", "Requests times their duration: where the service spends its time")}
        {head("p95", "p95", ranged ? "95th percentile over the range" : "Last 5 minutes")}
        {ranged && head("errors", "Errors", "Failed requests in the range")}
        {head("error_rate", "Error rate", `${ranged ? "Errors as a share of the range's requests" : "Last 5 minutes"}. Counts requests the service answered with an error; its failed outgoing calls (e.g. a 401 from a peer) are in the Error Inbox, not here.`)}
        {!short && head("rps", "Req/s now", "Requests/s over the last 5 minutes; the change compares the same 5 minutes one range earlier")}
      </tr></thead>
      <tbody>{rows.map((row) => {
        const rate = endpointErrorRate(row);
        return <tr key={row.name}>
          <td className="obs-resource-cell"><span className="obs-resource-line"><span className={`obs-health-dot is-${errorState(rate) ?? (row.rps || row.requests ? "ok" : "idle")}`} aria-hidden="true" /><button type="button" className="obs-link" onClick={() => onEndpoint(row.name)}><ResourceName name={row.name} displayName={row.display_name} /></button>{longPollNote(row) && <span className="obs-chip is-quiet obs-kind-tag" title={longPollNote(row)!.title}>{longPollNote(row)!.text}</span>}</span></td>
          {ranged && <td className="num">{bar(row.requests, most.requests)}{countText(row.requests)}</td>}
          {ranged && <td className="num">{bar(row.total_s, most.total)}{spentText(row.total_s)}</td>}
          <td className="num">{bar(row.range_p95_ms ?? row.p95_ms, most.p95)}{ms(row.range_p95_ms ?? row.p95_ms)}</td>
          {ranged && <td className={`num${row.errors ? " is-bad" : ""}`}>{bar(row.errors, most.errors, " is-bad")}{countText(row.errors)}</td>}
          <td className={`num${errorState(rate) ? ` is-${errorState(rate)}` : ""}`}>{rate !== null && rate > 0 && rate < 0.1 ? "< 0.1%" : pct(rate)}</td>
          {!short && <td className="num">{rps(row.rps)}<Change now={row.rps} before={row.prev_rps} neutral /></td>}
        </tr>;
      })}</tbody>
    </table>
    {limit === undefined && <HealthCheckRow checks={data.health_checks} />}
    {limit === undefined && <ProbeRow probes={data.probes} />}
    {limit === undefined && <OutgoingRows rows={data.outgoing_operations} />}
  </div>;
}

/** Scanner traffic folded out of the table: one collapsed row. */
function ProbeRow({ probes }: { probes?: ObsProbeSummary | null }) {
  if (!probes || probes.count === 0) return null;
  return <details className="obs-probes">
    <summary>Suspicious probes · {probes.count.toLocaleString("en-GB")} {probes.count === 1 ? "operation" : "operations"} · {countText(probes.requests)} {probes.requests === 1 ? "request" : "requests"}</summary>
    <ul>{probes.top.map((name) => <li key={name}><code>{name}</code></li>)}</ul>
    <p className="muted">Scanner requests (dotfiles, PHP, CONNECT). Left out of latency and error rate.</p>
  </details>;
}

/** Kubelet probes folded out of the table: one collapsed row. */
function HealthCheckRow({ checks }: { checks?: ObsProbeSummary | null }) {
  if (!checks || checks.count === 0) return null;
  return <details className="obs-probes">
    <summary>Health checks · {checks.count.toLocaleString("en-GB")} {checks.count === 1 ? "operation" : "operations"} · {countText(checks.requests)} {checks.requests === 1 ? "request" : "requests"}</summary>
    <ul>{checks.top.map((name) => <li key={name}><code>{name}</code></li>)}</ul>
    <p className="muted">Requests that nearly only come from the cluster's own nodes (kubelet probes). Left out of latency, error rate, Apdex and what needs attention.</p>
  </details>;
}

/** Client operations the agent could not name, by where they go. */
function OutgoingRows({ rows }: { rows?: ObsOutgoingOperation[] }) {
  if (!rows || rows.length === 0) return null;
  return <details className="obs-probes">
    <summary>Outgoing requests without a path · {rows.length.toLocaleString("en-GB")}</summary>
    <ul>{rows.map((row) => <li key={row.name}><code className="obs-unnamed" title={UNNAMED_OPERATION_HINT}>{row.display_name}</code>{row.long_poll && <span className="obs-chip is-quiet obs-kind-tag" title="Its durations sit at a long, fixed wait; left out of dependency latency">long poll</span>} <span className="muted">{rps(row.rps)} · p95 {ms(row.p95_ms)}</span></li>)}</ul>
  </details>;
}

/** The deployments of the range as chart markers: a version that appeared inside it, flagged when it made the service worse. */
export function deploymentMarkers(deployments: ObsServiceDeployment[] | undefined): ChartMarker[] {
  return (deployments ?? []).filter((d) => d.deployed).map((d) => ({ t: Math.floor(new Date(d.first_seen).getTime() / 1000),
    label: `${d.faulty ? "Faulty deployment" : "Deployed"} ${d.version} · ${clock(d.first_seen)}`, faulty: d.faulty }));
}

function RedCharts({ data }: { data: ObsServiceDetail }) {
  const markers = deploymentMarkers(data.deployments);
  const [view, setView] = useState<"percentiles" | "heatmap">("percentiles");
  const heatmap = data.heatmap && data.heatmap.points.length ? data.heatmap : null;
  const showHeatmap = view === "heatmap" && heatmap !== null;
  const reading = data.pending?.includes("charts");
  return <div className="obs-chart-grid is-three">
    <TimeChart title="Requests/s" series={data.requests} rangeKey={data.range} format={perSecond} markers={markers} compare={chartCompare(data.compare, "requests")} />
    {reading ? <Skeleton lines={5} label="Loading the error rate" /> : <TimeChart title="Error rate" series={data.error_pct} rangeKey={data.range} format={(v) => `${v.toFixed(1)}%`} markers={markers} compare={chartCompare(data.compare, "error_pct")} />}
    <div className={`obs-latency-switch${showHeatmap ? " is-wide" : ""}`}>
      {heatmap && <div className="obs-subtabs" role="group" aria-label="Latency view">
        <button type="button" aria-pressed={!showHeatmap} className={!showHeatmap ? "active" : ""} onClick={() => setView("percentiles")}>Percentiles</button>
        <button type="button" aria-pressed={showHeatmap} className={showHeatmap ? "active" : ""} onClick={() => setView("heatmap")}>Heatmap</button>
      </div>}
      {showHeatmap
        ? <article className="card obs-chart">
          <div className="obs-chart-heading"><h3>Latency heatmap</h3><small className="muted">requests per duration bucket over time</small></div>
          <LatencyHeatmap heatmap={heatmap} rangeKey={data.range} />
        </article>
        : reading ? <Skeleton lines={5} label="Loading latency" />
        : <TimeChart title="Latency" hint="p50 · p95 · p99" series={data.latency} rangeKey={data.range} format={(v) => ms(v)} markers={markers} compare={chartCompare(data.compare, "latency")} />}
    </div>
  </div>;
}

/** Datadog's trace scatter: each trace a dot, time across, duration up; errors in red. */
function TraceScatter({ traces, errorIds, rangeKey, onTrace }: { traces: ObsTraces["traces"]; errorIds: Set<string>; rangeKey: string; onTrace: (id: string) => void }) {
  const points = traces.map((t) => ({ x: new Date(t.start).getTime() / 1000, y: Math.max(t.duration_ms, 0.01), id: t.trace_id, error: errorIds.has(t.trace_id) }));
  const long = spansDays(rangeKey);
  const label = (v: number) => { const d = new Date(v * 1000); const time = d.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }); return long ? `${d.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time; };
  if (!points.length) return null;
  return <article className="card obs-chart">
    <div className="obs-chart-heading"><h3>Trace duration</h3><small className="muted">click a point to open it · red = error</small></div>
    <ResponsiveContainer width="100%" height={220}>
      <ScatterChart margin={{ top: 6, right: 12, left: 0, bottom: 0 }}>
        <CartesianGrid strokeDasharray="3 3" stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
        <XAxis dataKey="x" type="number" domain={["dataMin", "dataMax"]} scale="time" tickFormatter={label} tick={{ fill: "var(--text-muted)", fontSize: 11 }} axisLine={false} tickLine={false} />
        <YAxis dataKey="y" type="number" scale="log" domain={["auto", "auto"]} width={56} tickFormatter={(v: number) => ms(v)} tick={{ fill: "var(--text-muted)", fontSize: 11 }} axisLine={false} tickLine={false} />
        <ZAxis range={[36, 36]} />
        <Tooltip formatter={(value, name) => (name === "y" ? ms(Number(value)) : label(Number(value)))} labelFormatter={() => ""} />
        <Scatter data={points.filter((p) => !p.error)} fill="var(--blue-500)" onClick={(p) => onTrace((p as unknown as { id: string }).id)} cursor="pointer" isAnimationActive={false} />
        <Scatter data={points.filter((p) => p.error)} fill="var(--red-500)" onClick={(p) => onTrace((p as unknown as { id: string }).id)} cursor="pointer" isAnimationActive={false} />
      </ScatterChart>
    </ResponsiveContainer>
  </article>;
}

// --- Tabs ---

/** A ratio (0.995) as the SLO page writes it ("99.50%"). */
const frac = (v: number | null, digits = 2) => (v === null ? "-" : `${(v * 100).toFixed(digits)}%`);

const APDEX_HINT = "Apdex scores how many requests felt fast: 1 for a request under 500 ms (T), half for one under 2 s (4T), 0 for slower or failed (an error is never satisfying, however fast). 1.00 means every request was satisfying. Long polls, health checks and scanner probes are left out.";

function SummaryTab({ data, insights, onEndpoint, api, workspace, service, range, tick, onTrace, onOpen, onTab }: Props & {
  data: ObsServiceDetail; insights: { data: ObsServiceInsights | null; error: string }; onEndpoint: (n: string) => void; onTrace: (id: string) => void; onOpen: (name: string) => void; onTab: (tab: ServiceTab) => void;
}) {
  const s = data.service;
  const failing = usePageData(() => api.traces(workspace.cluster, workspace.project, range, { service, errors: true }), [api, workspace.cluster, workspace.project, service, range, tick]);
  const apdex = insights.data?.apdex ?? null;
  const trend = apdex ? apdexTrend(apdex.score, apdex.previous) : null;
  const compare = data.compare ?? null;
  // The tiles read the last few minutes. A service that is quiet right now but served
  // requests in the range would show 0.00 and "-" above charts full of traffic, so it
  // shows the range's average instead and says so.
  const avgOf = (points: ObsPoint[] | undefined) => (points?.length ? points.reduce((sum, p) => sum + p.v, 0) / points.length : null);
  const quietNow = !((s.rps ?? 0) > 0) && (avgOf(data.requests[0]?.points) ?? 0) > 0;
  const tile = quietNow
    ? { rps: avgOf(data.requests[0]?.points), error_pct: avgOf(data.error_pct[0]?.points), p95_ms: avgOf(seriesOf(data.latency, "p95")), note: "range average · quiet now" }
    : { rps: s.rps, error_pct: s.error_pct, p95_ms: s.p95_ms, note: "last 5 min" as string | undefined };
  // The tiles are the last 5 minutes while the charts and the latency
  // distribution cover the range: the requests tile says the range's average
  // too, so 0.88/s here and 5,935 requests below do not look contradictory.
  const rangeRps = avgOf(data.requests[0]?.points);
  // Errors and latency land after the requests: "…" until then, not "-".
  const reading = data.pending?.includes("charts");
  const rpsNote = quietNow || rangeRps === null ? tile.note : `last 5 min · ${rps(rangeRps)} avg over range`;
  // The same row the SLO page shows, so the tile and that page never disagree.
  // A multi-day window barely moves in seconds and the read is heavy (every
  // service's window), so it is read once per visit, not on each live beat.
  const slos = usePageData<ObsSlos>(() => api.slos(workspace.cluster, workspace.project, "1h"), [api, workspace.cluster, workspace.project]);
  const slo = slos.data?.services.find((row) => row.service === service) ?? null;
  return <div className="obs-page">
    <AttentionCard insights={insights.data} error={insights.error} actions={{ onEndpoint, onTrace, onOpen, onTab }} />
    <div className="card-grid obs-stats obs-stats-five">
      <Stat label="Requests/s" value={rps(tile.rps)} note={rpsNote} trend={data.requests[0]?.points} delta={compare && <DeltaChip mode={compare.mode} delta={delta(compare.current.rps, compare.previous.rps, "neither")} />} />
      <Stat label="Error rate" value={reading && tile.error_pct === null ? "…" : pct(tile.error_pct)} note={tile.note} state={errorState(tile.error_pct)} trend={data.error_pct[0]?.points} delta={compare && <DeltaChip mode={compare.mode} delta={delta(compare.current.error_pct, compare.previous.error_pct, "higher")} />} />
      <Stat label="Latency p95" value={reading && tile.p95_ms === null ? "…" : ms(tile.p95_ms)} note={tile.note} trend={seriesOf(data.latency, "p95")} color="var(--purple-500)" delta={compare && <DeltaChip mode={compare.mode} delta={delta(compare.current.p95_ms, compare.previous.p95_ms, "higher")} />} />
      <Stat label="Apdex (T = 500 ms)" title={APDEX_HINT} delta={compare && <DeltaChip mode={compare.mode} delta={delta(compare.current.apdex, compare.previous.apdex, "lower")} />} value={apdex?.score == null ? "-" : apdex.score.toFixed(2)}
        note={apdex?.score == null ? (insights.error ? "not available" : undefined) : [apdexLabel(apdex.score), trend?.text].filter(Boolean).join(" · ")}
        state={apdex?.score == null ? undefined : apdex.score < 0.5 ? "bad" : apdex.score < 0.7 ? "warn" : undefined}
        trend={apdex && apdex.series.length > 1 ? apdex.series : undefined} color="var(--green-500)" />
      {!slos.data && !slos.error
        ? <Stat label="SLO" value="…" note="reading the objective window" />
        : slo && slo.availability_budget_left !== null
        ? <Stat label={`SLO ${frac(slo.target.availability_target, slo.target.availability_target >= 0.999 ? 2 : 1)}`} title={`Availability objective over ${slo.target.window_days} days, as on the SLO page. Budget left is the share of allowed failures not used yet; burn is the last hour's error rate as a multiple of the allowed one (above 1× it runs out before the window ends).`}
            value={slo.availability_budget_left <= 0 ? "spent" : `${Math.round(slo.availability_budget_left * 100)}%`}
            note={[slo.availability_budget_left <= 0 ? `budget used · ${frac(slo.availability_7d)} ok in ${slo.target.window_days}d` : `budget left · ${frac(slo.availability_7d)} ok in ${slo.target.window_days}d`, slo.burn_1h !== null ? `1h burn ${slo.burn_1h.toFixed(1)}×` : null].filter(Boolean).join(" · ")}
            state={slo.status === "breached" || slo.status === "burning" ? "bad" : slo.status === "warning" ? "warn" : undefined} />
        : <Stat label="1h SLO" value={s.slo_error_ratio_1h === null ? "-" : pct((1 - s.slo_error_ratio_1h) * 100)} note="success (target 99.5%)" state={s.slo_error_ratio_1h !== null && s.slo_error_ratio_1h > 0.005 ? "bad" : undefined} />}
    </div>
    <RedCharts data={data} />
    {data.pending?.includes("latency") ? <Skeleton lines={3} label="Loading latency distribution" /> : <LatencyDistribution buckets={data.latency_buckets ?? []} />}
    <StatusCodesSection insights={insights.data} rangeKey={range} onEndpoint={onEndpoint} />
    <div className="obs-columns is-wide-first">
      <div className="obs-section"><div className="obs-section-head"><h3>Top resources {!data.pending?.includes("endpoints") && <span className="obs-tab-count">{data.endpoints.length}</span>}</h3></div><Endpoints data={data} onEndpoint={onEndpoint} limit={5} /></div>
      <div className="obs-section"><div className="obs-section-head"><h3>Latest error traces</h3></div>
        {failing.error ? <LoadError message={failing.error} /> : !failing.data ? <Skeleton lines={3} /> : !failing.data.traces.length ? <EmptyState kind="no-data" what="No failing requests." />
          : <ul className="obs-event-list">{failing.data.traces.slice(0, 6).map((t) => <li key={t.trace_id}><button type="button" onClick={() => onTrace(t.trace_id)}><code title={traceLabel(t)}>{traceLabel(t)}</code><small>{t.status && <span className={`obs-chip obs-event-status is-${t.status.startsWith("5") ? "bad" : "warn"}`}>{t.status}</span>}{clock(t.start)}</small><span className="obs-event-dur">{ms(t.duration_ms)}</span></button></li>)}</ul>}
        {!!failing.data?.tracer_noise && <p className="muted obs-note-line" title="A second tracer in the app (dd-trace beside OpenTelemetry) posts to its own agent, which is not there. Those calls are not the app's requests.">{failing.data.tracer_noise} failed posts to another tracer's agent hidden.</p>}
      </div>
    </div>
  </div>;
}

function DeploymentsTab({ api, workspace, service, range, tick, deployments, reading }: Props & { deployments: ObsServiceDeployment[]; reading?: boolean }) {
  const { data, error } = usePageData<ObsDeployments>(() => api.deployments(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data || reading) return <Skeleton lines={4} />;
  // Versions a trace names come from the page; the image's versions come with the service.
  const versions = data.versions.filter((v) => v.service === service && v.source !== "image");
  const traffic = data.traffic.filter((line) => line.name.startsWith(`${service} `) || line.name === service);
  const faulty = deployments.filter((d) => d.faulty);
  return <div className="obs-page">
    {faulty.map((d) => <div key={d.version} className="obs-attention-item is-critical" role="alert"><span />
      <div className="obs-attention-body"><strong>Version <code>{d.version}</code> made the service worse</strong>
        <p className="muted">{d.evidence?.reasons.join("; ")} in the {d.evidence?.window_minutes} minutes after it started, against the 30 before.</p></div>
    </div>)}
    {deployments.length > 0 && <div className="obs-section"><div className="obs-section-head"><h3>Versions <span className="obs-tab-count">{deployments.length}</span></h3><small className="muted">from the image the pods run</small></div>
      <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-phone-cards">
        <thead><tr><th>Version</th><th>First seen</th><th>Last seen</th><th className="num">Pods</th><th className="num">Requests</th><th className="num">Error</th><th className="num">p95</th><th>Check</th></tr></thead>
        <tbody>{deployments.map((d) => <tr key={d.version}>
          <td><code>{d.version}</code>{d.deployed && <span className="obs-chip">new</span>}</td>
          <td data-label="First seen">{d.deployed ? clock(d.first_seen) : "before this range"}</td><td data-label="Last seen">{clock(d.last_seen)}</td>
          <td className="num" data-label="Pods">{d.pods === null ? "-" : d.pods}</td>
          <td className="num" data-label="Requests">{d.requests === null ? "-" : Math.round(d.requests).toLocaleString("en-GB")}</td>
          <td className={`num${errorState(d.error_pct) ? ` is-${errorState(d.error_pct)}` : ""}`} data-label="Error">{pct(d.error_pct)}</td><td className="num" data-label="p95">{ms(d.p95_ms)}</td>
          <td className="obs-phone-cards-wide" data-label="Check">{d.faulty ? <span className="obs-chip is-bad" title={d.evidence?.reasons.join("; ")}>worse than before</span> : d.checked ? <span className="muted">no change</span> : <span className="muted">{d.deployed ? "too recent" : "-"}</span>}</td>
        </tr>)}</tbody>
      </table></div>
      <p className="muted obs-table-note">Figures are for the time each version ran. A deployment is compared with the 30 minutes before it when it has run for at least 10 minutes: worse means errors up by 2 points and double, or p95 up 1.5 times and 100 ms, with at least 0.05 requests/s.</p>
    </div>}
    {traffic.length > 0 && <TimeChart title="Traffic per version" hint="requests/s" series={traffic} rangeKey={data.range} format={(v) => v.toFixed(2)} />}
    {versions.length > 0 && <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-phone-cards">
      <thead><tr><th>Version</th><th>First seen</th><th>Last seen</th><th className="num">Requests</th><th className="num">Error</th><th className="num">p95</th></tr></thead>
      <tbody>{versions.map((v) => <tr key={v.version}><td><code>{v.version || "-"}</code>{v.deployed && <span className="obs-chip">new</span>}</td><td data-label="First seen">{v.deployed ? clock(v.first_seen) : "before this range"}</td><td data-label="Last seen">{clock(v.last_seen)}</td>
        <td className="num" data-label="Requests">{v.requests === null ? "-" : Math.round(v.requests).toLocaleString("en-GB")}</td><td className={`num${errorState(v.error_pct) ? ` is-${errorState(v.error_pct)}` : ""}`} data-label="Error">{pct(v.error_pct)}</td><td className="num" data-label="p95">{ms(v.p95_ms)}</td></tr>)}</tbody>
    </table></div>}
    {!deployments.length && !versions.length && <EmptyState kind="not-collected" what="No version found yet: the pods' image has not been seen in this range, and no span carries service.version." />}
  </div>;
}

/** A root status that is not itself a failure: a trace marked failing with it failed in a span below. */
// Stable for useMorePages.
const serviceTraces = (p: ObsTraces) => p.traces;
const serviceTraceKey = (t: ObsTraces["traces"][number]) => t.trace_id;
const serviceLines = (p: ObsLogs) => p.lines;
const serviceLineKey = (l: ObsLogs["lines"][number]) => `${l.time}|${l.pod}|${l.message}`;

const OK_STATUS = /^(2\d\d|ok|unset)$/i;

function TracesTab({ api, workspace, service, range, tick, onTrace }: Props & { onTrace: (id: string) => void }) {
  const [filter, setFilter] = useUrlFilter<{ errors?: boolean; min_ms?: number; sort?: TraceSort }>("service-traces", {});
  const sort: TraceSort = TRACE_SORTS.some(([id]) => id === filter.sort) ? filter.sort! : "relevant";
  const all = usePageData<ObsTraces>(() => api.traces(workspace.cluster, workspace.project, range, { service, errors: filter.errors, min_ms: filter.min_ms }), [api, workspace.cluster, workspace.project, service, range, tick, filter.errors, filter.min_ms]);
  const failing = usePageData<ObsTraces>(() => api.traces(workspace.cluster, workspace.project, range, { service, errors: true, min_ms: filter.min_ms }), [api, workspace.cluster, workspace.project, service, range, tick, filter.min_ms]);
  const pages = useMorePages(all.data, samplePages(serviceTraces, serviceTraceKey, (round) => api.traces(workspace.cluster, workspace.project, range, { service, errors: filter.errors, min_ms: filter.min_ms, round })), `${workspace.cluster}|${workspace.project}|${service}|${range}|${filter.errors}|${filter.min_ms}`);
  const errorIds = useMemo(() => new Set(failing.data?.traces.map((t) => t.trace_id) ?? []), [failing.data]);
  const ordered = useMemo(() => sortTraces(pages.rows, errorIds, sort), [pages.rows, errorIds, sort]);
  const { page: shown, pager } = usePaged(ordered, `${sort}|${filter.errors}|${filter.min_ms}|${range}`);
  return <div className="obs-page">
    <div className="obs-filter-bar">
      <label><span>Sort by</span><select value={sort} onChange={(e) => setFilter({ ...filter, sort: e.target.value as TraceSort })}>
        {TRACE_SORTS.map(([id, text]) => <option key={id} value={id}>{text}</option>)}
      </select></label>
      <label className="obs-check"><input type="checkbox" checked={Boolean(filter.errors)} onChange={(e) => setFilter({ ...filter, errors: e.target.checked })} /> Errors only</label>
      <label><span>Minimum duration (ms)</span><input type="number" min={0} max={600000} value={filter.min_ms ?? ""} onChange={(e) => setFilter({ ...filter, min_ms: e.target.value ? Number(e.target.value) : undefined })} /></label>
    </div>
    {all.error ? <LoadError message={all.error} /> : !all.data ? <Skeleton lines={6} /> : <>
      <TraceScatter traces={pages.rows} errorIds={errorIds} rangeKey={all.data.range} onTrace={onTrace} />
      {allCapturedAlone(all.data.traces.map((t) => t.spans)) && <div className="obs-callout" role="note">{ALONE_NOTE}</div>}
      {!all.data.traces.length ? <EmptyState kind="no-data" what="No traces in this range." /> : <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-phone-cards">
        <thead><tr><th>Time</th><th>Resource</th><th className="num">Duration</th><th>Status</th><th>Trace</th></tr></thead>
        <tbody>{shown.map((t) => <tr key={t.trace_id}>
          <td className="obs-nowrap">{clock(t.start)}</td><td className="obs-phone-cards-wide" data-label="Resource"><code>{traceLabel(t)}</code></td><td className="num" data-label="Duration">{ms(t.duration_ms)}</td>
          <td data-label="Status">{errorIds.has(t.trace_id) ? <span className="obs-chip is-bad" title={t.status && OK_STATUS.test(t.status) ? `Responded ${t.status}; a span inside failed` : undefined}>{t.status && !OK_STATUS.test(t.status) ? t.status : "error"}</span> : <span className="obs-chip">{t.status || "ok"}</span>}</td>
          <td className="obs-phone-cards-wide" data-label="Trace"><button type="button" className="obs-link obs-mono" onClick={() => onTrace(t.trace_id)}>{t.trace_id.slice(0, 12)}…</button></td>
        </tr>)}</tbody>
      </table></div>}
      <div className="obs-trace-foot"><p className="muted">{pages.rows.length.toLocaleString("en-GB")} traces{sort === "relevant" ? ", failing requests first, then the slowest" : sort === "slowest" ? ", slowest first" : ", newest first"}.</p>{pager}{pages.footer}</div>
    </>}
  </div>;
}

function ErrorsTab({ api, workspace, service, range, tick }: Props) {
  const { data, error } = usePageData<ObsErrors>(() => api.errors(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const issues = data.issues.filter((i) => i.service === service);
  return <div className="obs-page">
    {(data.capped || data.covered_from) && <div className="notice">{cappedNote(data.capped, "Errors")} <CoverageChip coveredFrom={data.covered_from} /></div>}
    {!issues.length ? <EmptyState kind="no-data" what="No errors in this range." /> : <div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-issues obs-phone-cards">
      <thead><tr><th>Issue</th><th>Trend</th><th className="num">Count</th><th>Last</th></tr></thead>
      <tbody>{issues.map((i) => <tr key={i.id}><td><strong>{issueTitle(i)}</strong><small className="muted obs-block"><code>{i.operation}</code></small></td>
        <td className="obs-phone-cards-wide" data-label="Trend"><Spark points={i.points} /></td><td className="num" data-label="Count">{i.count.toLocaleString("en-GB")}</td><td className="obs-nowrap" data-label="Last seen">{clock(i.last_seen)}</td></tr>)}</tbody>
    </table></div>}
  </div>;
}

function InfrastructureTab({ api, workspace, service, range, tick, namespace, onPod }: Props & { namespace: string; onPod: (ns: string, pod: string) => void }) {
  const { data, error } = usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  // A service's pods are its Deployment's: the service name followed by the
  // ReplicaSet hash, in the namespace the service reports.
  const mine = data.pods.filter((p) => (!namespace || p.namespace === namespace) && (p.pod === service || p.pod.startsWith(`${service}-`)));
  return <div className="obs-page">
    {data.pending?.includes("charts") ? <div className="obs-chart-grid"><Skeleton lines={5} label="Loading CPU" /><Skeleton lines={5} label="Loading memory" /></div> : <div className="obs-chart-grid">
      <TimeChart title="CPU" series={podLines(mine, data.pod_cpu, data.cpu)} rangeKey={data.range} format={millicores} />
      <TimeChart title="Memory" series={podLines(mine, data.pod_memory, data.memory)} rangeKey={data.range} format={(v) => bytes(v)} />
    </div>}
    {!mine.length ? <EmptyState kind="not-collected" what={`No pod named ${service} in namespace ${namespace || "this service"}.`} /> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Pod</th><th>Phase</th><th className="num">CPU</th><th className="num">Memory</th><th className="num">Restart</th></tr></thead>
      <tbody>{mine.map((p) => <tr key={p.pod}><td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td><td><span className="obs-chip">{p.phase}</span></td>
        <td className="num">{millicores(p.cpu_cores)}</td><td className="num">{bytes(p.memory_bytes)}</td><td className={`num${p.restarts ? " is-warn" : ""}`}>{p.restarts}</td></tr>)}</tbody>
    </table></div>}
  </div>;
}

function LogsTab({ api, workspace, service, range, tick, onTrace }: Props & { onTrace: (id: string) => void }) {
  const [level, setLevel] = useState("");
  const { data, error } = usePageData<ObsLogs>(() => api.logs(workspace.cluster, workspace.project, range, { service, level: level || undefined }), [api, workspace.cluster, workspace.project, service, range, tick, level]);
  const pages = useMorePages(data, logPages(serviceLines, serviceLineKey, (before) => api.logs(workspace.cluster, workspace.project, range, { service, level: level || undefined, before })), `${workspace.cluster}|${workspace.project}|${service}|${range}|${level}`);
  return <div className="obs-page">
    <div className="obs-filter-bar"><label><span>Level</span><select value={level} onChange={(e) => setLevel(e.target.value)}><option value="">All</option>{["error", "warn", "info", "debug"].map((l) => <option key={l}>{l}</option>)}</select></label></div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : !data.lines.length ? <EmptyState kind="no-data" what={`No logs from ${service}.`} /> : <LogTable lines={pages.rows} onTrace={onTrace} showService={false} footer={pages.footer} />}
  </div>;
}

const RULE_LABELS: Record<string, string> = { owner: "Has an owner", runbook: "Has a runbook", repository: "Has a repository", tier: "Tier set", slo: "1h SLO met", logs: "Sends logs", log_traces: "Logs linked to traces", version: "Version reported", profiling: "Profiling on", no_critical_cve: "No critical CVEs" };

function ScorecardTab({ api, workspace, service, tick }: Props) {
  // The scorecard read takes ~10 s and moves slowly: refresh every 60 beats (~5 min), not each beat.
  const { data, error } = usePageData<ObsScorecards>(() => api.scorecards(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, Math.floor(tick / 60)]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const mine = data.services.find((s) => s.service === service);
  if (!mine) return <EmptyState kind="not-collected" what="No scorecard for this service yet." />;
  return <div className="obs-page">
    <Stat label="Score" value={mine.known ? `${Math.round((100 * mine.passed) / mine.known)}%` : "-"} note={`${mine.passed} of ${mine.known} checks passed`} />
    <ul className="obs-checklist">{mine.checks.map((c) => <li key={c.id} className={c.pass === null ? "" : c.pass ? "is-pass" : "is-fail"}>
      <span aria-hidden="true">{c.pass === null ? "?" : c.pass ? "✓" : "✕"}</span><span>{RULE_LABELS[c.id] ?? c.id}</span><small className="muted">{c.pass === null ? "no source yet" : c.detail}</small>
    </li>)}</ul>
  </div>;
}

function SecurityTab({ api, workspace, service, range, tick }: Props) {
  const { data, error } = usePageData<ObsSecurity>(() => api.security(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const mine = data.workloads.filter((w) => w.workload === service);
  if (!mine.length) return <EmptyState kind="not-collected" what={`No scan results for workload ${service} yet.`} />;
  return <div className="obs-page">{mine.map((w) => <div key={`${w.namespace}/${w.workload}`} className="obs-section">
    <h3>{w.kind} <EntityLink entity={{ kind: "namespace", name: w.namespace }} />/<EntityLink entity={{ kind: "workload", namespace: w.namespace, name: w.workload }} /></h3>
    <div className="card-grid obs-stats">
      <Stat label="CVE critical" value={String(w.vulnerabilities.critical)} state={w.vulnerabilities.critical ? "bad" : undefined} />
      <Stat label="CVE high" value={String(w.vulnerabilities.high)} state={w.vulnerabilities.high ? "warn" : undefined} />
      <Stat label="Misconfig critical/high" value={`${w.misconfigurations.critical}/${w.misconfigurations.high}`} />
      <Stat label="Container" value={String(w.containers.length)} note={w.containers.join(", ")} />
    </div>
  </div>)}</div>;
}

// --- Workspace ---

export function ServiceWorkspace({ api, workspace, service, range, tick, tab, onTab, onOpen, onEndpoint, onTrace, onCatalog, teams }: Props & {
  teams?: ReadonlyMap<string, string>; tab: ServiceTab; onTab: (tab: ServiceTab) => void; onOpen: (name: string) => void; onEndpoint: (name: string) => void; onTrace: (id: string) => void; onCatalog: () => void;
}) {
  const [filter, setFilter] = useUrlFilter<{ env?: string; version?: string }>("service", {});
  const canManage = useContext(ObsCanManage);
  const [compare, setCompare] = useCompareChoice("none");
  const mode = compareMode(compare);
  const [favourites, setFavourites] = useState(readFavourites);
  const [pod, setPod] = useState<{ ns: string; pod: string } | null>(null);
  const { data, error } = usePageData<ObsServiceDetail>(() => api.service(workspace.cluster, workspace.project, service, range, { ...filter, compare: mode }),
    [api, workspace.cluster, workspace.project, service, range, tick, filter.env, filter.version, mode]);
  // The findings and the links feed the header and their tabs: read once here.
  const insights = usePageData<ObsServiceInsights>(() => api.serviceInsights(workspace.cluster, workspace.project, range, service, filter),
    [api, workspace.cluster, workspace.project, service, range, tick, filter.env, filter.version]);
  const links = usePageData<ObsServiceLinks>(() => api.serviceLinks(workspace.cluster, workspace.project, range, service), [api, workspace.cluster, workspace.project, service, range, tick]);
  const linked = { data: links.data && links.data.service.name === service ? links.data : null, error: links.error };
  const current = data && data.service.name === service ? data : null;
  const health = serviceHealth(insights.data?.findings, current?.service.rps, current?.service.error_pct, !current || (!insights.data && !insights.error), Boolean(insights.data?.pending?.length));
  const versions = usePageData<ObsDeployments>(() => api.deployments(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const versionList = [...new Set(versions.data?.versions.filter((v) => v.service === service && v.version && v.source !== "image").map((v) => v.version) ?? [])];
  // The language comes with the Service Directory's rows; read once per workspace.
  const directory = usePageData<ObsOverview>(() => api.overview(workspace.cluster, workspace.project, "1h"), [api, workspace.cluster, workspace.project]);
  const language = languageMark(directory.data?.services.find((row) => row.name === service || row.group === service)?.language);
  const favourite = favourites.includes(service);
  const toggleFavourite = () => {
    const next = favourite ? favourites.filter((f) => f !== service) : [...favourites, service];
    setFavourites(next);
    try { localStorage.setItem(FAVOURITES, JSON.stringify(next)); } catch { /* the star is a convenience */ }
  };
  const props = { api, workspace, service, range, tick };
  return <div className="obs-service">
    <header className="obs-service-head">
      <div className="obs-service-identity">
        <button type="button" className={`obs-star${favourite ? " is-on" : ""}`} aria-pressed={favourite} onClick={toggleFavourite} title={favourite ? "Remove from favourites" : "Mark as favourite"} aria-label={favourite ? "Remove from favourites" : "Mark as favourite"}>{favourite ? "★" : "☆"}</button>
        <span className={`obs-service-badge is-${health.tone}`} title="From what needs attention on the Service Summary"><span className="obs-health-dot" aria-hidden="true" />{health.label}</span>
        <span className="obs-service-meta">{language && <span className="obs-service-lang"><TechMark tech={language.tech} size={16} />{language.label}</span>}{current && <span>{serviceKindLabel(current.service.kind)}</span>}
          {data?.service.namespace && <span>namespace <EntityLink entity={{ kind: "namespace", name: data.service.namespace }} /></span>}
          {data?.service.environment && <span>env {data.service.environment}</span>}</span>
      </div>
      <div className="obs-service-tools">
        <label className="obs-pill-select"><span>env</span><select aria-label="Environment" value={filter.env ?? ""} onChange={(e) => setFilter({ ...filter, env: e.target.value || undefined })}>
          <option value="">All</option>{data?.service.environment && <option value={data.service.environment}>{data.service.environment}</option>}
        </select></label>
        <label className="obs-pill-select"><span>version</span><select aria-label="Version" value={filter.version ?? ""} onChange={(e) => setFilter({ ...filter, version: e.target.value || undefined })}>
          <option value="">All</option>{versionList.map((v) => <option key={v} value={v}>{v}</option>)}
        </select></label>
        <CompareSelect value={compare} onChange={setCompare} />
        {canManage && <a className="btn btn-secondary" href={setupLink("apm-sdk", undefined, { "f.instrument": JSON.stringify({ service }) })} title="Add OpenTelemetry to this service for middleware spans and exceptions (Manage Observability › Setup)">Add tracing</a>}
      </div>
      <OwnerLine links={linked} teams={teams ?? new Map()} onCatalog={onCatalog} />
    </header>
    {current && tab !== "summary" && <ServiceFacts data={current} insights={insights.data} links={linked} teams={teams ?? new Map()} onCatalog={onCatalog} owner={false} />}
    <div className="obs-service-layout">
      <Tabs label={`Service ${service}`} value={tab} onChange={onTab} tabs={SERVICE_TABS} max={8} />
      <div className="obs-service-body">
        {error ? <LoadError message={error} /> : !data || data.service.name !== service ? <Skeleton lines={6} /> : <>
          {tab === "summary" && <SummaryTab {...props} data={data} insights={insights} onEndpoint={onEndpoint} onTrace={onTrace} onOpen={onOpen} onTab={onTab} />}
          {tab === "linked" && <ServiceLinksTab service={service} links={linked} onOpen={onOpen} onJump={onTab} onCatalog={onCatalog} />}
          {tab === "resources" && <div className="obs-page"><p className="muted">Every operation {service} serves over the range, the ones taking most of its time first. Click one for its resource page.</p><Endpoints data={data} onEndpoint={onEndpoint} /></div>}
          {tab === "deployments" && <DeploymentsTab {...props} deployments={data.deployments ?? []} reading={data.pending?.includes("deployments")} />}
          {tab === "dependencies" && <DependencyMap service={service} upstream={data.upstream} downstream={data.downstream} rps={data.service.rps} errorPct={data.service.error_pct} onOpen={onOpen} />}
          {tab === "dependencies" && <div className="obs-page">
            <DependencyTable title="Called by" hint="Upstream: who calls this service." rows={data.upstream} reading={data.pending?.includes("dependencies")} onOpen={onOpen} />
            <DependencyTable title="Calls" hint="Downstream: the services, databases and queues it calls." rows={data.downstream} reading={data.pending?.includes("dependencies")} onOpen={onOpen} />
            <ServiceCallsSection api={api} workspace={workspace} service={service} range={range} tick={tick} onOpen={onOpen} onEndpoint={onEndpoint} onTrace={onTrace} />
          </div>}
          {tab === "traces" && <TracesTab {...props} onTrace={onTrace} />}
          {tab === "errors" && <ErrorsTab {...props} />}
          {tab === "infrastructure" && <InfrastructureTab {...props} namespace={data.service.namespace} onPod={(ns, p) => setPod({ ns, pod: p })} />}
          {tab === "databases" && <DependencyTable title="Databases and queues" hint={`What ${service} calls, from the service graph. Open a resource to see queries per request.`} rows={data.downstream.filter((d) => d.kind === "database" || d.kind === "cache" || d.kind === "queue")} reading={data.pending?.includes("dependencies")} onOpen={onOpen} />}
          {tab === "logs" && <LogsTab {...props} onTrace={onTrace} />}
          {tab === "scorecard" && <ScorecardTab {...props} />}
          {tab === "security" && <SecurityTab {...props} />}
        </>}
      </div>
    </div>
    {pod && <PodPanel api={api} workspace={workspace} range={range} namespace={pod.ns} pod={pod.pod} onClose={() => setPod(null)} />}
  </div>;
}
