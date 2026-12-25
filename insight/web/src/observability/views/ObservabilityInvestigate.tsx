import { useEffect, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { rate as perSecond } from "../domain/rate.ts";
import type {
  ObservabilityApi,
  ObsEndpointDetail,
  ObsNotebook,
  ObsNotebookCell,
  ObsNotebookSummary,
  ObsSavedView,
  ObsSavedViewPage,
  ObsScorecards,
  ObsTraceSummary,
  ObsUniversalServices,
  ObsWorkspace,
} from "../api/observability.ts";
import { CoverageChip, EmptyCard, Stat, TimeChart, errorState, ms, pct, rps, usePageData, LoadError } from "./observabilityShared.tsx";
import { EMPTY_QUERY, MetricChart, QueryBuilder } from "./ObservabilityExplore.tsx";
import { LogTable } from "./ObservabilityTelemetry.tsx";
import { EntityLink } from "./observabilityEntity.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { failing, shapeUsm, usmCounts, type UsmShow, type UsmSort } from "../domain/universalServices.ts";
import { LatencyDistribution } from "./ObservabilityService.tsx";
import { EndpointTimeBreakdown } from "./ObservabilityBreakdown.tsx";
import { CompareSelect, DeltaChip, useCompareChoice } from "./ObservabilityCompare.tsx";
import { chartCompare, compareMode, delta } from "../domain/observabilityCompare.ts";
import { noteExcerpt, noteTitle } from "../domain/noteText.ts";
import { NoteText } from "./observabilityNote.tsx";
import { UNNAMED_OPERATION_HINT, isUnnamedOperation, operationLabel } from "../domain/observabilityOperations.ts";

// Observability phase 9: saved views, endpoint pages, Universal Service
// Monitoring, scorecards and notebooks.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

function TraceList({ traces, onTrace, empty }: { traces: ObsTraceSummary[]; onTrace: (id: string) => void; empty: string }) {
  if (!traces.length) return <p className="muted obs-empty">{empty}</p>;
  return <div className="table-wrap ui-analytics-table-shell">
    <table className="ui-analytics-table obs-table">
      <thead><tr><th>Time</th><th>Service</th><th>Operation</th><th className="num">Duration</th><th>Trace</th></tr></thead>
      <tbody>{traces.map((t) => <tr key={t.trace_id}>
        <td className="obs-nowrap">{clock(t.start)}</td>
        <td>{t.root_service || "-"}</td>
        <td><code>{t.root_name || "-"}</code></td>
        <td className="num">{ms(t.duration_ms)}</td>
        <td><button type="button" className="obs-link obs-mono" onClick={() => onTrace(t.trace_id)}>{t.trace_id.slice(0, 12)}…</button></td>
      </tr>)}</tbody>
    </table>
  </div>;
}

// --- Saved views ---

/** Named filters of one page: the person's own and those shared with everyone in the workspace. */
export function SavedViewsBar<T extends object>({ api, workspace, page, state, onApply }: { api: ObservabilityApi; workspace: ObsWorkspace; page: ObsSavedViewPage; state: T; onApply: (state: T) => void }) {
  const [reload, setReload] = useState(0);
  const { data } = usePageData(() => api.savedViews(workspace.cluster, workspace.project, page), [api, workspace.cluster, workspace.project, page, reload]);
  const [selected, setSelected] = useState("");
  const [saving, setSaving] = useState(false);
  const [name, setName] = useState("");
  const [shared, setShared] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const current = data?.views.find((v) => String(v.id) === selected);
  if (!data) return null;
  const save = async () => {
    setBusy(true);
    try {
      const { view } = await api.saveView(workspace.cluster, workspace.project, { page, name: name.trim(), state: state as Record<string, unknown>, shared });
      setSaving(false); setName(""); setShared(false); setSelected(String(view.id)); setReload((v) => v + 1);
      setMessage(`View "${view.name}" saved.`);
    } catch (err) { setMessage((err as Error).message); } finally { setBusy(false); }
  };
  const remove = async (view: ObsSavedView) => {
    if (!window.confirm(`Delete view "${view.name}"?`)) return;
    setBusy(true);
    try { await api.deleteView(workspace.cluster, workspace.project, view.id); setSelected(""); setReload((v) => v + 1); setMessage("View deleted."); }
    catch (err) { setMessage((err as Error).message); } finally { setBusy(false); }
  };
  return <div className="obs-saved-views">
    <label><span>Saved views</span>
      <select aria-label="Saved views" value={selected} disabled={!data.views.length} onChange={(e) => {
        setSelected(e.target.value);
        const view = data.views.find((v) => String(v.id) === e.target.value);
        if (view) { onApply(view.state as T); setMessage(""); }
      }}>
        <option value="">{data.views.length ? "Choose a view…" : "None yet"}</option>
        {data.views.map((v) => <option key={v.id} value={v.id}>{v.name}{v.shared ? " · team" : ""}</option>)}
      </select>
    </label>
    {current?.can_edit && <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void remove(current)}>Delete view</button>}
    {data.can_create && !saving && <button type="button" className="btn btn-secondary" onClick={() => { setSaving(true); setMessage(""); }}>Save this filter</button>}
    {saving && <form className="obs-saved-view-form" onSubmit={(e) => { e.preventDefault(); void save(); }}>
      <label><span>View name</span><input value={name} maxLength={120} required autoFocus onChange={(e) => setName(e.target.value)} /></label>
      <label className="obs-check"><input type="checkbox" checked={shared} onChange={(e) => setShared(e.target.checked)} /> Share with the workspace's teams</label>
      <button type="submit" className="btn btn-primary" disabled={busy || !name.trim()}>Save</button>
      <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => setSaving(false)}>Cancel</button>
    </form>}
    {message && <small className="muted" role="status">{message}</small>}
  </div>;
}

// --- Endpoint ---

const CALL_KINDS: Record<string, string> = { database: "Database", queue: "Queue", service: "Service", http: "HTTP" };

const STATUS_COLORS: Record<string, string> = { "2xx": "var(--green-500)", "3xx": "var(--neutral-500)", "4xx": "var(--amber-500)", "5xx": "var(--red-500)" };
type SampleKind = "latest" | "slowest" | "failing";

/** What this endpoint answered in the last hour, by status code (stored requests keep these figures for recent data only). */
function EndpointStatusCodes({ status, recent }: { status: ObsEndpointDetail["status_codes"]; recent: string }) {
  if (!status || !status.codes.length) return <div className="obs-section"><div className="obs-section-head"><h3>Status codes</h3><span className="obs-chip">{recent}</span></div>
    <p className="muted obs-empty">No HTTP status codes were recorded for this endpoint in the last hour.</p></div>;
  const total = status.codes.reduce((sum, c) => sum + c.rps, 0);
  return <div className="obs-section">
    <div className="obs-section-head"><h3>Status codes</h3><span className="obs-chip">{recent}</span>
      <CoverageChip coveredFrom={status.covered_from} /></div>
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Status</th><th className="num">Requests/s</th><th className="num">Requests</th><th>Share</th></tr></thead>
      <tbody>{status.codes.map((c) => <tr key={c.code}>
        <td><span className={`obs-chip${c.class === "5xx" ? " is-bad" : c.class === "4xx" ? " is-warn" : ""}`}>{c.code}</span></td>
        <td className="num">{rps(c.rps)}</td><td className="num">{Math.round(c.requests).toLocaleString("en-GB")}</td>
        <td><span className="obs-share"><span className="obs-toplist-bar"><span style={{ width: `${total ? (c.rps / total) * 100 : 0}%`, background: STATUS_COLORS[c.class] }} /></span><strong>{total ? ((100 * c.rps) / total).toFixed(1) : "0"}%</strong></span></td>
      </tr>)}</tbody>
    </table></div>
  </div>;
}

export function EndpointPage({ api, workspace, service, endpoint, range, tick, onTrace }: TabProps & { service: string; endpoint: string; onTrace: (id: string) => void }) {
  // The same window yesterday unless the person picks another (or none).
  const [compareChoice, setCompare] = useCompareChoice("day");
  const mode = compareMode(compareChoice);
  const { data, error } = usePageData<ObsEndpointDetail>(() => api.endpoint(workspace.cluster, workspace.project, range, service, endpoint, mode),
    [api, workspace.cluster, workspace.project, range, service, endpoint, tick, mode]);
  const [sample, setSample] = useState<SampleKind>("latest");
  if (error) return <div className="notice error">{error === "endpoint not found" ? "This endpoint received no requests in this range." : error}</div>;
  if (!data || data.endpoint !== endpoint) return <Skeleton lines={6} />;
  const busiest = Math.max(0.001, ...data.calls.map((c) => c.time_per_request_ms ?? 0));
  const compare = data.compare ?? null;
  const chip = (d: ReturnType<typeof delta>) => compare && <DeltaChip mode={compare.mode} delta={d} />;
  const label = operationLabel(endpoint, data.display_name);
  const recent = "Last hour";
  const slow = data.slow_traces ?? [], failing = data.failing_traces ?? [];
  const samples = sample === "slowest" ? slow : sample === "failing" ? failing : data.traces;
  const readingTraces = Boolean(data.pending?.includes("traces")), noTraces = Boolean(data.unavailable?.includes("traces"));
  const readingCalls = Boolean(data.pending?.includes("calls")), noCalls = Boolean(data.unavailable?.includes("calls"));
  return <div className="obs-page">
    <div className="obs-dash-head"><p className="muted obs-meta">{service} · <code title={isUnnamedOperation(endpoint, data.display_name) ? UNNAMED_OPERATION_HINT : undefined}>{label}</code></p>
      <CompareSelect value={compareChoice} onChange={setCompare} /></div>
    <div className="card-grid obs-stats">
      <Stat label="Requests/s" value={rps(data.rps)} delta={chip(delta(compare?.current.rps, compare?.previous.rps, "neither"))} />
      <Stat label="Error rate" value={pct(data.error_pct)} state={errorState(data.error_pct)} delta={chip(delta(compare?.current.error_pct, compare?.previous.error_pct, "higher"))} />
      <Stat label="p50 / p95" value={`${ms(data.p50_ms)} / ${ms(data.p95_ms)}`} delta={chip(delta(compare?.current.p95_ms, compare?.previous.p95_ms, "higher"))} />
      <Stat label="p99" value={ms(data.p99_ms)} />
    </div>
    <div className="obs-chart-grid is-three">
      <TimeChart title="Requests/s" series={data.requests} rangeKey={data.range} format={perSecond} compare={chartCompare(compare, "requests")} />
      <TimeChart title="Error rate" series={data.error_pct_series} rangeKey={data.range} format={(v) => `${v.toFixed(1)}%`} compare={chartCompare(compare, "error_pct")} />
      <TimeChart title="Latency" hint="p50 · p95 · p99" series={data.latency} rangeKey={data.range} format={(v) => ms(v)} compare={chartCompare(compare, "latency")} />
    </div>
    <LatencyDistribution buckets={data.latency_buckets ?? []} />
    {readingTraces ? <div className="obs-section"><div className="obs-section-head"><h3>Status codes</h3><span className="obs-chip">{recent}</span></div><Skeleton lines={3} /></div>
      : <EndpointStatusCodes status={data.status_codes} recent={recent} />}
    <EndpointTimeBreakdown api={api} workspace={workspace} service={service} endpoint={endpoint} range={range} onTrace={onTrace}
      fallback={readingCalls && !data.calls.length ? <Skeleton lines={3} /> : noCalls && !data.calls.length ? <p className="muted obs-empty">The calls could not be read right now. It tries again at the next refresh.</p> : !data.calls.length ? null : <>
        {(readingCalls || noCalls) && <p className="muted obs-meta" aria-live="polite">{readingCalls ? "Last hour so far. The rest is still being read." : "Last hour only. The rest could not be read right now. It tries again at the next refresh."}</p>}
        {!data.calls_from && (data.calls_capped || data.covered_from) && <p className="muted">{data.calls_capped ? "These calls cover the last 24 hours of this range." : ""} <CoverageChip coveredFrom={data.covered_from} /></p>}
        <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>Calls</th><th>Type</th><th className="num">Per request</th><th className="num">Median</th><th>Time per request</th></tr></thead>
          <tbody>{data.calls.map((c, i) => <tr key={`${c.kind}/${c.system}/${c.name}/${i}`}>
            <td><code>{c.name}</code>{c.system && <small className="muted obs-block">{c.system}</small>}</td>
            <td><span className="obs-chip">{CALL_KINDS[c.kind] ?? c.kind}</span></td>
            <td className="num">{c.calls_per_request === null ? "-" : `${c.calls_per_request.toFixed(2)}×`}</td>
            <td className="num">{ms(c.median_ms)}</td>
            <td><span className="obs-share"><span className="obs-toplist-bar"><span style={{ width: `${((c.time_per_request_ms ?? 0) / busiest) * 100}%` }} /></span><strong>{ms(c.time_per_request_ms)}</strong></span></td>
          </tr>)}</tbody>
        </table>
      </div></>} />
    <div className="obs-section">
      <div className="obs-dash-head"><h3>Sample requests</h3>
        <div className="obs-subtabs" role="tablist" aria-label="Sample requests">
          <button type="button" role="tab" aria-selected={sample === "latest"} className={sample === "latest" ? "active" : ""} onClick={() => setSample("latest")}>Latest ({data.traces.length})</button>
          <button type="button" role="tab" aria-selected={sample === "slowest"} className={sample === "slowest" ? "active" : ""} onClick={() => setSample("slowest")}>Slowest, last hour ({slow.length})</button>
          <button type="button" role="tab" aria-selected={sample === "failing"} className={sample === "failing" ? "active" : ""} onClick={() => setSample("failing")}>Failing, last hour ({failing.length})</button>
        </div>
      </div>
      {sample !== "latest" && <p className="muted obs-meta">Searched among the last hour's stored requests, so a slow or failing one outside it is not listed.</p>}
      {readingTraces ? <Skeleton lines={4} /> : <TraceList traces={samples} onTrace={onTrace} empty={noTraces ? "The traces could not be read right now. It tries again at the next refresh." : sample === "latest" ? "No traces in this range." : sample === "slowest" ? "No requests found in the last hour." : "No failing requests found in the last hour."} />}
    </div>
  </div>;
}

// --- Universal Service Monitoring ---

export function UniversalServicesTab({ api, workspace, range, tick, onOpen }: TabProps & { onOpen: (service: string) => void }) {
  const { data, error } = usePageData<ObsUniversalServices>(() => api.universalServices(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [f, setF] = useUrlFilter<UsmFilter>("usm", {});
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const rows = shapeUsm(data.services, f);
  const counts = usmCounts(data.services);
  // An Azure application: its App Services, from Azure Monitor (no pods, no namespaces, no traces).
  const azure = workspace.kind === "azure";
  return <div className="obs-page">
    <p className="muted">{azure ? "The App Services this workspace checks under Setup › Azure, from Azure Monitor. Table: average of the last 10 minutes; chart: the range." : "HTTP traffic seen on the network for every workload, without installing tracing. Table: average of the last 5 minutes; chart: the range."}</p>
    <div className="card-grid obs-stats">
      <Stat label={azure ? "App Services" : "Workloads with HTTP"} value={String(data.services.length)} />
      {!azure && <Stat label="Without traces" value={String(data.untraced)} note="seen only on the network" state={data.untraced ? "warn" : undefined} />}
    </div>
    {data.pending?.includes("requests") ? <Skeleton lines={5} label="Loading requests per workload" /> : data.unavailable?.includes("requests") ? <p className="muted">Requests per workload could not be read right now. It tries again at the next refresh.</p> : <TimeChart title="Requests/s per workload" series={data.requests} rangeKey={data.range} format={perSecond} />}
    <div className="obs-filter-bar obs-host-filter">
      <input type="search" className="obs-filter" aria-label="Filter workloads" placeholder="Filter by workload or namespace" value={f.q ?? ""} onChange={(e) => setF({ ...f, q: e.target.value || undefined })} />
      <div className="obs-state-pills" role="group" aria-label="Show">
        {([["", "All", data.services.length, ""], ["errors", "Failing", counts.errors, "bad"], ["untraced", "Without traces", counts.untraced, "warn"]] as const).map(([id, label, n, dot]) => { const on = (f.show ?? "") === id;
          return <button key={id || "all"} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setF({ ...f, show: (id || undefined) as UsmShow | undefined })}>{dot && <span className={`obs-health-dot is-${dot}`} aria-hidden="true" />}{label}<span className="obs-state-count">{n}</span></button>; })}
      </div>
      <span className="obs-k8s-count muted">{rows.length === data.services.length ? `${rows.length} workloads` : `${rows.length} of ${data.services.length} workloads`}</span>
    </div>
    {!data.services.length ? <p className="muted obs-empty">No HTTP traffic seen.</p> : <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-k8s-pods" data-own-filter="">
        <thead><tr><UsmSortHead id="name" label={azure ? "App Service" : "Workload"} f={f} onFilter={setF} num={false} /><th>{azure ? "Resource group" : "Namespace"}</th>{!azure && <th className="num">Pod</th>}<UsmSortHead id="rps" label="Requests/s" f={f} onFilter={setF} /><UsmSortHead id="errors" label="Error 5xx" f={f} onFilter={setF} /><UsmSortHead id="mean" label="Average" f={f} onFilter={setF} /><th>Trace</th></tr></thead>
        <tbody>{!rows.length && <tr><td colSpan={7} className="muted obs-empty">No workload matches this filter.</td></tr>}{rows.map((s) => <tr key={`${s.namespace}/${s.workload}`} className={`obs-k8s-row is-${failing(s) ? "failed" : !s.traced ? "pending" : "running"}`}>
          {azure ? <><td><button type="button" className="obs-link" onClick={() => onOpen(s.workload)}>{s.workload}</button><small className="muted obs-block">{s.kind}</small></td><td>{s.namespace}</td></>
            : <><td><EntityLink entity={{ kind: "workload", namespace: s.namespace, name: s.workload }} /><small className="muted obs-block">{s.kind}</small></td>
          <td><EntityLink entity={{ kind: "namespace", name: s.namespace }} /></td>
          <td className="num">{s.pods}</td></>}
          <td className="num">{rps(s.rps)}</td>
          <td className={`num${errorState(s.error_pct) ? ` is-${errorState(s.error_pct)}` : ""}`}>{pct(s.error_pct)}</td>
          <td className="num">{ms(s.mean_ms)}</td>
          <td>{azure ? <button type="button" className="obs-link" onClick={() => onOpen(s.workload)}>Details</button> : s.traced ? <button type="button" className="obs-link" onClick={() => onOpen(s.workload)}>Open APM</button> : <span className="obs-chip is-warn">Without traces</span>}</td>
        </tr>)}</tbody>
      </table>
    </div>}
  </div>;
}

type UsmFilter = { q?: string; show?: UsmShow; sort?: UsmSort; dir?: 1 | -1 };

/** Sortable head; the third click returns to the default order (failing, then busiest). */
function UsmSortHead({ id, label, f, onFilter, num = true }: { id: UsmSort; label: string; f: UsmFilter; onFilter: (f: UsmFilter) => void; num?: boolean }) {
  const natural = id === "name" ? 1 : -1;
  const on = f.sort === id, dir = f.dir ?? natural;
  const next = (): UsmFilter => !on ? { ...f, sort: id, dir: undefined } : dir === natural ? { ...f, dir: natural === 1 ? -1 : 1 } : { ...f, sort: undefined, dir: undefined };
  return <th className={num ? "num" : undefined} aria-sort={on ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={() => onFilter(next())}>{label}<span className="obs-svc-arrow" aria-hidden="true">{on && dir > 0 ? "▲" : "▼"}</span></button></th>;
}

// --- Scorecards ---

const RULE_LABELS: Record<string, string> = {
  owner: "Owner", runbook: "Runbook", repository: "Repository", tier: "Tier", slo: "SLO, past hour",
  logs: "Logs", log_traces: "Logs with trace", version: "Version", profiling: "Profiling", no_critical_cve: "No critical CVE",
};
const GROUP_LABELS: Record<string, string> = { production: "Production ready", observability: "Observability", security: "Security" };

function Check({ pass, detail }: { pass: boolean | null; detail: string }) {
  const label = pass === null ? "Unknown" : pass ? "Passed" : "Not yet";
  return <span className={`obs-check-mark${pass === null ? "" : pass ? " is-pass" : " is-fail"}`} title={detail ? `${label}: ${detail}` : label}>
    <span aria-hidden="true">{pass === null ? "?" : pass ? "✓" : "✕"}</span><span className="obs-sr-only">{label}{detail ? `: ${detail}` : ""}</span>
  </span>;
}

export function ScorecardsTab({ api, workspace, tick, onOpen, onCatalog }: Omit<TabProps, "range"> & { onOpen: (service: string) => void; onCatalog: () => void }) {
  const { data, error } = usePageData<ObsScorecards>(() => api.scorecards(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const groups = [...new Set(data.rules.map((r) => r.group))];
  return <div className="obs-page">
    <div className="obs-dash-head">
      <p className="muted">Every service is checked against production readiness, observability and security rules (activity in the past 24 hours). Owner, runbook, repository and tier are set on the Ownership tab.</p>
      <button type="button" className="btn btn-secondary" onClick={onCatalog}>Open Ownership</button>
    </div>
    {!data.services.length ? <p className="muted obs-empty">No services yet.</p> : <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-scorecard">
        <thead>
          <tr><th rowSpan={2}>Service</th><th rowSpan={2} className="num">Score</th>{groups.map((g) => <th key={g} colSpan={data.rules.filter((r) => r.group === g).length} className="obs-score-group">{GROUP_LABELS[g] ?? g}</th>)}</tr>
          <tr>{data.rules.map((r) => <th key={r.id} className="obs-score-rule">{RULE_LABELS[r.id] ?? r.id}</th>)}</tr>
        </thead>
        <tbody>{data.services.map((s) => {
          const score = s.known ? Math.round((100 * s.passed) / s.known) : null;
          return <tr key={s.service}>
            <td><button type="button" className="obs-link" onClick={() => onOpen(s.service)}>{s.service}</button></td>
            <td className={`num${score !== null && score < 50 ? " is-bad" : score !== null && score < 80 ? " is-warn" : ""}`}>{score === null ? "-" : `${score}%`}<small className="muted obs-block">{s.passed}/{s.known}</small></td>
            {data.rules.map((r) => { const c = s.checks.find((x) => x.id === r.id); return <td key={r.id} className="obs-score-cell"><Check pass={c?.pass ?? null} detail={c?.detail ?? ""} /></td>; })}
          </tr>;
        })}</tbody>
      </table>
    </div>}
    <p className="muted">"?" = this workspace has no data source for it yet (e.g. no profiling or security scan), so it does not count toward the score.</p>
  </div>;
}

// --- Notebooks ---

/** What a new notebook opened from an issue or anomaly starts with. */
export interface NotebookSeed { title: string; cells: ObsNotebookCell[] }

const CELL_LABELS: Record<ObsNotebookCell["type"], string> = { text: "Note", metric: "Metric graph", logs: "Log", traces: "Trace" };

/** What each kind of block draws in a notebook's small picture, on a 40 by 20 field. */
const BLOCK_SHAPES: Record<ObsNotebookCell["type"], JSX.Element> = {
  text: <path d="M3 5 H30 M3 10 H36 M3 15 H22" />,
  metric: <><path className="is-fill" d="M2 15 L10 11 L18 13 L26 5 L38 8 V20 H2 Z" /><path d="M2 15 L10 11 L18 13 L26 5 L38 8" /></>,
  logs: <path className="is-dashed" d="M3 5 H37 M3 10 H30 M3 15 H34" />,
  traces: <path className="is-bars" d="M3 5 H20 M12 10 H30 M24 15 H37" />,
};
const BLOCK_WORDS: Record<ObsNotebookCell["type"], [string, string]> = { text: ["note", "notes"], metric: ["graph", "graphs"], logs: ["log list", "log lists"], traces: ["trace list", "trace lists"] };

/** "2 notes, 1 graph": what a notebook holds, in the order the kinds first appear. */
function blocksInWords(blocks: ObsNotebookCell["type"][]): string {
  return [...new Set(blocks)].map((kind) => { const n = blocks.filter((b) => b === kind).length; return `${n} ${BLOCK_WORDS[kind][n === 1 ? 0 : 1]}`; }).join(", ");
}

/** The name of a block in the contents of its notebook. */
function blockTitle(cell: ObsNotebookCell): string {
  if (cell.type === "text") return noteTitle(cell.text ?? "") || CELL_LABELS.text;
  return cell.text || (cell.type === "metric" ? cell.query?.metric : cell.service && `${CELL_LABELS[cell.type]}: ${cell.service}`) || CELL_LABELS[cell.type];
}

function NotebookCard({ notebook: n, onOpen }: { notebook: ObsNotebookSummary; onOpen: () => void }) {
  const blocks = n.blocks ?? [];
  return <article className="card obs-dash-card"><button type="button" className="obs-dash-open obs-book-open" onClick={onOpen}>
    {blocks.length > 0 && <span className="obs-book-strip" aria-hidden="true">{blocks.slice(0, 10).map((kind, i) => <span key={i} className={`is-${kind}`} style={{ ["--i" as string]: i }}>
      <svg viewBox="0 0 40 20" preserveAspectRatio="none">{BLOCK_SHAPES[kind]}</svg></span>)}</span>}
    <strong>{n.title}</strong>
    {n.excerpt && <span className="obs-book-excerpt">{noteExcerpt(n.excerpt)}</span>}
    <small className="muted">{blocks.length ? blocksInWords(blocks) : `${n.cells} ${n.cells === 1 ? "block" : "blocks"}`} · {n.updated_by || n.created_by || "unknown"} · {clock(n.updated_at)}</small>
  </button></article>;
}

function NotebookCellView({ api, workspace, range, tick, cell, onTrace }: TabProps & { cell: ObsNotebookCell; onTrace: (id: string) => void }) {
  const logs = usePageData(() => cell.type === "logs" ? api.logs(workspace.cluster, workspace.project, range, { service: cell.service, level: cell.level, q: cell.search, trace_id: cell.trace_id }) : Promise.resolve(null),
    [api, workspace.cluster, workspace.project, range, tick, cell.type, cell.service, cell.level, cell.search, cell.trace_id]);
  const traces = usePageData(() => cell.type === "traces" ? api.traces(workspace.cluster, workspace.project, range, { service: cell.service, errors: cell.errors, min_ms: cell.min_ms }) : Promise.resolve(null),
    [api, workspace.cluster, workspace.project, range, tick, cell.type, cell.service, cell.errors, cell.min_ms]);
  if (cell.type === "text") return <div className="card obs-notebook-text"><NoteText text={cell.text ?? ""} /></div>;
  if (cell.type === "metric" && cell.query) return <MetricChart api={api} workspace={workspace} range={range} tick={tick} widget={{ title: cell.text ?? "", type: cell.chart_type ?? "line", query: cell.query }} />;
  const describe = [cell.service && `service ${cell.service}`, cell.level && `level ${cell.level}`, cell.search && `"${cell.search}"`, cell.errors && "errors only", cell.min_ms && `≥ ${cell.min_ms} ms`].filter(Boolean).join(" · ");
  return <article className="card obs-chart">
    <div className="obs-chart-heading"><h3>{cell.text || CELL_LABELS[cell.type]}</h3><small className="muted">{describe || "all"}</small></div>
    {cell.type === "logs"
      ? logs.error ? <p className="muted">Logs could not be read.</p> : !logs.data ? <Skeleton lines={3} /> : !logs.data.lines.length ? <p className="muted obs-empty">No matching logs.</p> : <LogTable lines={logs.data.lines.slice(0, 20)} onTrace={onTrace} />
      : traces.error ? <p className="muted">Traces could not be read.</p> : !traces.data ? <Skeleton lines={3} /> : <TraceList traces={traces.data.traces.slice(0, 10)} onTrace={onTrace} empty="No matching traces." />}
  </article>;
}

function CellEditor({ api, workspace, cell, onChange }: { api: ObservabilityApi; workspace: ObsWorkspace; cell: ObsNotebookCell; onChange: (cell: ObsNotebookCell) => void }) {
  if (cell.type === "text") return <label className="obs-notebook-field"><span>Note</span><textarea rows={6} maxLength={8000} placeholder={"## Heading, - list, **bold**, `code`"} value={cell.text ?? ""} onChange={(e) => onChange({ ...cell, text: e.target.value })} /></label>;
  return <div className="obs-notebook-query">
    <div className="obs-filter-bar">
      <label className="obs-grow"><span>Title</span><input value={cell.text ?? ""} maxLength={200} onChange={(e) => onChange({ ...cell, text: e.target.value })} /></label>
      {cell.type === "metric" && <label><span>View</span><select value={cell.chart_type ?? "line"} onChange={(e) => onChange({ ...cell, chart_type: e.target.value as ObsNotebookCell["chart_type"] })}>
        <option value="line">Graph</option><option value="toplist">Top list</option><option value="stat">Value</option></select></label>}
      {cell.type !== "metric" && <label><span>Service</span><input value={cell.service ?? ""} maxLength={253} placeholder="All" onChange={(e) => onChange({ ...cell, service: e.target.value.trim() || undefined })} /></label>}
      {cell.type === "logs" && <>
        <label><span>Level</span><select value={cell.level ?? ""} onChange={(e) => onChange({ ...cell, level: e.target.value || undefined })}><option value="">All</option>{["error", "warn", "info", "debug"].map((l) => <option key={l}>{l}</option>)}</select></label>
        <label><span>Search text</span><input value={cell.search ?? ""} maxLength={200} onChange={(e) => onChange({ ...cell, search: e.target.value || undefined })} /></label>
      </>}
      {cell.type === "traces" && <>
        <label><span>Minimum duration (ms)</span><input type="number" min={0} max={600000} value={cell.min_ms ?? ""} onChange={(e) => onChange({ ...cell, min_ms: e.target.value ? Number(e.target.value) : undefined })} /></label>
        <label className="obs-check"><input type="checkbox" checked={Boolean(cell.errors)} onChange={(e) => onChange({ ...cell, errors: e.target.checked })} /> Errors only</label>
      </>}
    </div>
    {cell.type === "metric" && <QueryBuilder api={api} workspace={workspace} value={cell.query ?? EMPTY_QUERY} onChange={(query) => onChange({ ...cell, query })} />}
  </div>;
}

function NotebookEditor({ api, workspace, initial, onSaved, onCancel, showToast }: {
  api: ObservabilityApi; workspace: ObsWorkspace; initial: (Partial<ObsNotebook> & NotebookSeed) | null; onSaved: (n: ObsNotebook) => void; onCancel: () => void; showToast: (m: string) => void;
}) {
  const [title, setTitle] = useState(initial?.title ?? "");
  const [cells, setCells] = useState<ObsNotebookCell[]>(initial?.cells ?? [{ type: "text", text: "" }]);
  const [busy, setBusy] = useState(false);
  const move = (index: number, by: number) => {
    const next = [...cells];
    const [cell] = next.splice(index, 1);
    next.splice(index + by, 0, cell);
    setCells(next);
  };
  const valid = title.trim() && cells.every((c) => c.type !== "metric" || c.query?.metric);
  const save = async () => {
    setBusy(true);
    try {
      const { notebook } = await api.saveNotebook(workspace.cluster, workspace.project, { id: initial?.id, title: title.trim(), cells });
      showToast("Notebook saved");
      onSaved(notebook);
    } catch (err) { showToast((err as Error).message); } finally { setBusy(false); }
  };
  return <fieldset className="obs-page obs-editor" disabled={busy}>
    <label className="obs-dash-name"><span>Notebook title</span><input value={title} maxLength={160} onChange={(e) => setTitle(e.target.value)} /></label>
    {cells.map((cell, index) => <div key={index} className="card obs-notebook-cell-edit">
      <div className="obs-dash-head"><strong>{index + 1}. {CELL_LABELS[cell.type]}</strong>
        <div className="button-row">
          <button type="button" className="btn btn-secondary" disabled={index === 0} onClick={() => move(index, -1)} aria-label={`Move block ${index + 1} up`}>↑</button>
          <button type="button" className="btn btn-secondary" disabled={index === cells.length - 1} onClick={() => move(index, 1)} aria-label={`Move block ${index + 1} down`}>↓</button>
          <button type="button" className="btn btn-secondary" onClick={() => setCells(cells.filter((_, i) => i !== index))}>Delete block {index + 1}</button>
        </div>
      </div>
      <CellEditor api={api} workspace={workspace} cell={cell} onChange={(next) => setCells(cells.map((c, i) => (i === index ? next : c)))} />
    </div>)}
    <div className="button-row obs-notebook-add">
      <span className="muted">Add block:</span>
      {(["text", "metric", "logs", "traces"] as const).map((type) => <button key={type} type="button" className="btn btn-secondary" disabled={cells.length >= 40}
        onClick={() => setCells([...cells, type === "metric" ? { type, chart_type: "line", query: EMPTY_QUERY } : type === "traces" ? { type, errors: true } : { type }])}>+ {CELL_LABELS[type]}</button>)}
    </div>
    <div className="button-row">
      <button type="button" className="btn btn-primary" disabled={busy || !valid} onClick={() => void save()}>Save notebook</button>
      <button type="button" className="btn btn-secondary" disabled={busy} onClick={onCancel}>Cancel</button>
      {!valid && <small className="muted">Fill in the title and pick a metric in every graph.</small>}
    </div>
  </fieldset>;
}

export function NotebooksTab({ api, workspace, range, tick, showToast, onTrace, seed, onSeedUsed, openId, onOpenId }: TabProps & {
  showToast: (m: string) => void; onTrace: (id: string) => void; seed: NotebookSeed | null; onSeedUsed: () => void; openId: number | null; onOpenId: (id: number | null) => void;
}) {
  const [reload, setReload] = useState(0);
  const list = usePageData(() => api.notebooks(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, reload]);
  const opened = usePageData(() => openId ? api.notebook(workspace.cluster, workspace.project, openId) : Promise.resolve(null), [api, workspace.cluster, workspace.project, openId, reload]);
  const [editing, setEditing] = useState<(Partial<ObsNotebook> & NotebookSeed) | null>(null);
  useEffect(() => { if (seed) { setEditing(seed); onSeedUsed(); } }, [seed, onSeedUsed]);
  if (editing) {
    return <NotebookEditor api={api} workspace={workspace} initial={editing} showToast={showToast}
      onSaved={(n) => { setEditing(null); onOpenId(n.id); setReload((v) => v + 1); }} onCancel={() => setEditing(null)} />;
  }
  if (openId) {
    if (opened.error) return <div className="notice error">{opened.error === "notebook not found" ? "Notebook not found in this workspace." : opened.error}</div>;
    if (!opened.data || opened.data.notebook.id !== openId) return <Skeleton lines={6} />;
    const { notebook, can_edit } = opened.data;
    return <div className="obs-page">
      <div className="obs-dash-head">
        <button type="button" className="obs-back" onClick={() => onOpenId(null)}>← All notebooks</button>
        <h3>{notebook.title}</h3>
        <small className="muted">created by {notebook.created_by || "unknown"} · edited by {notebook.updated_by || "-"} {clock(notebook.updated_at)}</small>
        {can_edit && <div className="button-row">
          <button type="button" className="btn btn-secondary" onClick={() => setEditing(notebook)}>Edit</button>
          <button type="button" className="btn btn-secondary" onClick={async () => {
            if (!window.confirm(`Delete notebook "${notebook.title}"?`)) return;
            try { await api.deleteNotebook(workspace.cluster, workspace.project, notebook.id); onOpenId(null); setReload((v) => v + 1); showToast("Notebook deleted"); } catch (err) { showToast((err as Error).message); }
          }}>Delete</button>
        </div>}
      </div>
      {notebook.cells.length > 2 && <nav className="obs-book-contents" aria-label="Contents">{notebook.cells.map((cell, index) => <button key={index} type="button" className={`is-${cell.type}`} title={CELL_LABELS[cell.type]}
        onClick={() => document.getElementById(`notebook-block-${index}`)?.scrollIntoView({ behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth", block: "start" })}>
        <svg viewBox="0 0 40 20" preserveAspectRatio="none" aria-hidden="true">{BLOCK_SHAPES[cell.type]}</svg><span>{blockTitle(cell)}</span></button>)}</nav>}
      {!notebook.cells.length ? <p className="muted obs-empty">This notebook is still empty.</p> : notebook.cells.map((cell, index) => <section key={index} id={`notebook-block-${index}`} className="obs-notebook-cell" aria-label={`Block ${index + 1}`}>
        <NotebookCellView api={api} workspace={workspace} range={range} tick={tick} cell={cell} onTrace={onTrace} />
      </section>)}
    </div>;
  }
  if (list.error) return <LoadError message={list.error} />;
  if (!list.data) return <Skeleton lines={4} />;
  return <div className="obs-page">
    <div className="obs-dash-head">
      <p className="muted">Investigation notes: text alongside graphs, logs and traces that are read again each time the notebook opens, over the chosen time range.</p>
      {list.data.can_create && <button type="button" className="btn btn-primary" onClick={() => setEditing({ title: "", cells: [{ type: "text", text: "" }] })}>+ New notebook</button>}
    </div>
    {!list.data.notebooks.length ? <EmptyCard icon="book" title="No notebooks yet">
      <small className="muted obs-block">Start one from Error Inbox or Anomaly Radar with "Investigate"{list.data.can_create ? ", or create a new one" : ""}.</small></EmptyCard> : <div className="obs-books">
      {list.data.notebooks.map((n) => <NotebookCard key={n.id} notebook={n} onOpen={() => onOpenId(n.id)} />)}
    </div>}
  </div>;
}

/** A notebook to start from an error issue or a watchdog anomaly. */
export function investigationSeed(service: string, title: string, detail: string): NotebookSeed {
  return {
    title: title.slice(0, 160),
    cells: [
      { type: "text", text: `${detail}\n\n## Hypothesis\n\n## Findings\n` },
      { type: "traces", text: "Trace error", service, errors: true },
      { type: "logs", text: "Log error", service, level: "error" },
      { type: "metric", text: "Error rate", chart_type: "line", query: { metric: "traces_span_metrics_calls_total", aggregation: "sum", function: "rate", group_by: ["status_code"], filters: [{ label: "service_name", op: "=", value: service }] } },
    ],
  };
}
