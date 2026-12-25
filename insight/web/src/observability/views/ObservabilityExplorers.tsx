import { useEffect, useMemo, useState } from "react";
import { httpStatusLabel, issueTitle } from "../domain/observabilityIssue.ts";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type {
  ObservabilityApi, ObsDeployments, ObsIssueTraffic, ObsErrors, ObsFacets, ObsIssue, ObsIssueDetail, ObsIssueStatus, ObsLogAnalytics, ObsLogLine, ObsLogPattern, ObsLogPatterns, ObsLogs, ObsSpanHits, ObsTraceAnalytics, ObsTraceFlow, ObsTraces, ObsTraceDetail, ObsWorkspace,
} from "../api/observability.ts";
import { formatQuery, parseQuery, spansDays, type ParsedQuery } from "../domain/observabilityQuery.ts";
import { CoverageChip, EmptyState, Stat, TimeChart, ms, serviceColor, SERIES_COLORS, sumSeries, usePageData, LoadError } from "./observabilityShared.tsx";
import { isPending } from "../domain/staleAge.ts";
import { cappedNote, isNewIssue } from "../domain/observabilityCoverage.ts";
import { FacetPanel, QueryBar, Segmented, SidePanel, Tabs, type Facet, type PanelSteps } from "./observabilityKit.tsx";
import { changedPatterns, patternChanges, type PatternChange } from "../domain/patternChange.ts";
import { ago, issueServices, shortSpan, sortIssues, type IssueSort } from "../domain/errorInbox.ts";
import { useUrlFilter } from "./observabilityUrl.ts";
import { SavedViewsBar } from "./ObservabilityInvestigate.tsx";
import { LogLevel, LogTable, LogVolume, TraceLink, levelKey } from "./ObservabilityTelemetry.tsx";
import { readLogLine } from "../domain/observabilityLogLine.ts";
import { Spark } from "./ObservabilityApm.tsx";
import type { ObservedIncident } from "../domain/observedIncident.ts";
import { FlowMap } from "./ObservabilityFlowMap.tsx";
import { TraceScatter } from "./ObservabilityTraceScatter.tsx";
import { inBox, type ScatterBox } from "../domain/traceScatter.ts";
import { EntityLink } from "./observabilityEntity.tsx";
import { TraceView, useConnectedTrace } from "./ObservabilityTrace.tsx";
import { joinedSummary, plainTraceId } from "../domain/observabilityStitch.ts";
import { ALONE_NOTE, allCapturedAlone } from "../domain/observabilityServicePage.ts";
import { DiagnosisCard, StackView, type StackSource } from "./observabilityErrorParts.tsx";
import { SpreadBreakdowns, SpreadCard } from "./ObservabilityIssueSpread.tsx";
import { releaseBefore } from "../domain/issueSpread.ts";
import { SetupPointer } from "./ObservabilitySetupGuide.tsx";
import { LanguageMark } from "./techBrand.tsx";
import { sharedPrefix } from "../domain/sharedPrefix.ts";
import { useServiceLanguages } from "./useServiceLanguages.ts";
import { Paged, usePaged } from "../components/Pager.tsx";
import { logPages, samplePages, useMorePages } from "../components/OlderPages.tsx";
import { useFillRows } from "../components/useFillRows.ts";

// Observability phase 10.3: Datadog's explorers. A search bar with
// key:value syntax and facets with counts on the left; the result as a list,
// a time series, a top list or a table; rows open side panels.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

// Stable for useMorePages: what each list page holds and what names an item.
const tracesOf = (p: ObsTraces) => p.traces;
const traceKey = (t: ObsTraces["traces"][number]) => t.trace_id;
const spansOf = (p: ObsSpanHits) => p.spans;
const spanKey = (h: ObsSpanHits["spans"][number]) => `${h.trace_id}/${h.span_id}`;
const linesOf = (p: ObsLogs) => p.lines;
const lineKey = (l: ObsLogLine) => `${l.time}|${l.pod}|${l.message}`;

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

const FACET_LABELS: Record<string, string> = {
  service: "Service", resource: "Resource", status: "Status", "http.status_code": "Status HTTP", "http.method": "Method", env: "Env", version: "Version",
  kind: "Span kind", level: "Level", namespace: "Namespace", pod: "Pod", container: "Container",
};

/** Span status as OpenTelemetry sets it: "unset" is a span nobody marked, which counts as no error. */
const STATUS_VALUE_LABELS: Record<string, string> = { unset: "unset · no error", ok: "ok", error: "error" };
const STATUS_COLORS: Record<string, string> = { error: "var(--danger)", ok: "var(--success)", unset: "color-mix(in srgb, var(--success) 45%, transparent)",
  fatal: "var(--danger)", critical: "var(--danger)", warn: "var(--amber-500)", warning: "var(--amber-500)", info: "var(--blue-500)", debug: "var(--neutral-400)" };
const statusMark = (value: string) => <span className="obs-dot" aria-hidden="true" style={{ background: STATUS_COLORS[value.toLowerCase()] ?? "var(--neutral-300)" }} />;

function facetList(data: ObsFacets | null, languages?: ReadonlyMap<string, string>): Facet[] {
  const mark = languages?.size ? (value: string) => <LanguageMark language={languages.get(value)} size={14} /> : undefined;
  return (data?.facets ?? []).filter((f) => f && f.values).map((f) => ({ key: f.key, label: FACET_LABELS[f.key] ?? f.key, values: f.values,
    ...(f.key === "service" && mark ? { mark } : {}),
    ...(f.key === "status" ? { mark: statusMark, labels: STATUS_VALUE_LABELS } : f.key === "level" ? { mark: statusMark, labels: { unknown: "no level" } } : {}) }));
}

function suggestionsFrom(facets: Facet[], extra: string[]): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const f of facets) out[f.key] = f.values.map((v) => v.value).filter(Boolean);
  for (const key of extra) out[key] ??= [];
  return out;
}

// --- Trace Explorer ---

type TraceViz = "list" | "map" | "timeseries" | "toplist" | "table";
const TRACE_GROUPS: Array<[string, string]> = [["resource.service.name", "Service"], ["name", "Resource"], ["span.http.route", "Route"], ["span.http.method", "Method"], ["span.http.response.status_code", "Status HTTP"],
  ["status", "Span status"], ["kind", "Span kind"], ["resource.service.version", "Version"], ["resource.k8s.namespace.name", "Namespace"], ["resource.k8s.pod.name", "Pod"]];
const TRACE_MEASURES: Array<[string, string]> = [["count", "Spans/s"], ["errors", "Errors/s"], ["p50", "p50 duration"], ["p95", "p95 duration"], ["p99", "p99 duration"], ["avg", "Average duration"]];

/** The Duration facet: min and max become duration terms of the search. */
function DurationFacet({ query, onChange }: { query: ParsedQuery; onChange: (next: ParsedQuery) => void }) {
  const current = (sign: string) => query.terms.find((t) => t.key === "duration" && !t.negate && t.value.startsWith(sign))?.value.replace(/^[<>]=?/, "") ?? "";
  const [min, setMin] = useState(current(">"));
  const [max, setMax] = useState(current("<"));
  useEffect(() => { setMin(current(">")); setMax(current("<")); }, [query]);
  const clean = (value: string) => { const v = value.trim(); return !v ? "" : /^\d+(\.\d+)?$/.test(v) ? `${v}ms` : v; };
  const apply = () => {
    const terms = query.terms.filter((t) => t.key !== "duration");
    if (clean(min)) terms.push({ negate: false, key: "duration", value: `>=${clean(min)}` });
    if (clean(max)) terms.push({ negate: false, key: "duration", value: `<=${clean(max)}` });
    onChange({ ...query, terms });
  };
  return <form className="obs-duration-facet" onSubmit={(event) => { event.preventDefault(); apply(); }}>
    <label><span>Min</span><input aria-label="Minimum duration" placeholder="0ms" value={min} onChange={(e) => setMin(e.target.value)} onBlur={apply} /></label>
    <label><span>Max</span><input aria-label="Maximum duration" placeholder="any" value={max} onChange={(e) => setMax(e.target.value)} onBlur={apply} /></label>
    <button type="submit" hidden>Apply</button>
  </form>;
}

export function TraceExplorer({ api, workspace, range, tick, onTrace }: TabProps & { onTrace: (id: string) => void }) {
  const [state, setState] = useUrlFilter<{ search?: string; viz?: TraceViz; group_by?: string; measure?: string; mode?: "spans" | "traces" }>("traces", {});
  const search = state.search ?? "";
  const viz = state.viz ?? "list";
  const mode = state.mode ?? "traces";
  // Facets the trace store is still counting come on a later read: asked
  // again every 5 seconds until they do, whether or not the page is live.
  const [facetRetry, setFacetRetry] = useState(0);
  const facets = usePageData<ObsFacets>(() => api.traceFacets(workspace.cluster, workspace.project, range, search), [api, workspace.cluster, workspace.project, range, tick, search, facetRetry]);
  const facetsPending = facets.data?.pending?.length ? facets.data.pending : null;
  useEffect(() => {
    if (!facetsPending) return;
    const timer = window.setTimeout(() => setFacetRetry((n) => n + 1), 5_000);
    return () => window.clearTimeout(timer);
  }, [facetsPending]);
  const languages = useServiceLanguages(api, workspace);
  const list = facetList(facets.data, languages);
  const setSearch = (next: string) => setState({ ...state, search: next || undefined });
  const parsed = useMemo(() => parseQuery(search), [search]);
  const addService = (name: string) => setSearch(formatQuery({ ...parsed, terms: [...parsed.terms.filter((t) => t.key !== "service"), { negate: false, key: "service", value: name }] }));
  return <div className="obs-explorer">
    <div className="obs-explorer-side">
      <FacetPanel facets={list} query={parsed} onChange={(next) => setSearch(formatQuery(next))}>
        <section className="obs-facet"><span className="obs-facet-head is-static">Duration</span><DurationFacet query={parsed} onChange={(next) => setSearch(formatQuery(next))} /></section>
      </FacetPanel>
    </div>
    <div className="obs-explorer-main">
      <div className="obs-query-row">
        <Segmented label="Search for" value={mode} onChange={(m) => setState({ ...state, mode: m })} options={[["spans", "Spans"], ["traces", "Traces"]]} />
        <QueryBar value={search} onSubmit={setSearch} facets={suggestionsFrom(list, ["duration", "operation", "pod", "namespace", "trace_id"])} placeholder="service:orders status:error duration:>200ms" />
      </div>
      {facets.error && <p className="notice error">{facets.error === "invalid search" ? "The search could not be read. Example: service:orders -status:error duration:>100ms" : facets.error}</p>}
      {(facets.data?.capped || facets.data?.covered_from) && <p className="muted">{cappedNote(facets.data.capped, "Facet counts") ?? "Facet counts"} <CoverageChip coveredFrom={facets.data.covered_from} /></p>}
      {facetsPending && <p className="muted">Still counting {facetsPending.join(", ")}…</p>}
      <div className="obs-tabs-row">
        <Tabs value={viz} onChange={(v) => setState({ ...state, viz: v })} label="Visualization" tabs={[["list", "List"], ...(mode === "traces" ? [["map", "Flow Map"] as [TraceViz, string]] : []), ["timeseries", "Timeseries"], ["toplist", "Top List"], ["table", "Table"]]} />
        <SavedViewsBar api={api} workspace={workspace} page="traces" state={state} onApply={setState} />
      </div>
      {viz === "map" && mode === "traces" ? <TraceFlowTab api={api} workspace={workspace} range={range} tick={tick} search={search} onService={addService} />
        : viz !== "list" && viz !== "map" ? <TraceSeries api={api} workspace={workspace} range={range} tick={tick} search={search} viz={viz} groupBy={state.group_by ?? "resource.service.name"} measure={state.measure ?? "count"}
          onGroup={(g) => setState({ ...state, group_by: g })} onMeasure={(m) => setState({ ...state, measure: m })} />
        : mode === "traces" ? <TraceList api={api} workspace={workspace} range={range} tick={tick} search={search} onTrace={onTrace} onService={addService} />
        : <SpanList api={api} workspace={workspace} range={range} tick={tick} search={search} onTrace={onTrace} />}
    </div>
  </div>;
}

const stamp = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });
const plural = (n: number, word: string) => `${n.toLocaleString("en-GB")} ${word}${n === 1 ? "" : "s"}`;

/** A service in a list: its colour, its language and its name without the prefix the whole list shares. */
function ServiceName({ name, prefix = "", language, colorOf = serviceColor }: { name: string; prefix?: string; language?: string; colorOf?: (name: string) => string }) {
  const short = prefix && name.startsWith(prefix) ? name.slice(prefix.length) : name;
  return <span className="obs-service-name" title={name}><i style={{ background: colorOf(name) }} aria-hidden="true" />
    {language !== undefined && <LanguageMark language={language} size={14} />}<span>{short || "-"}</span></span>;
}

/** The column header, naming the prefix its names leave out. */
function ServiceHeader({ label, prefix }: { label: string; prefix: string }) {
  return <th title={prefix ? `${label}s, shown without ${prefix}` : undefined}>{label}{prefix && <span className="obs-th-prefix"> · {prefix}…</span>}</th>;
}

function StatusChip({ errors }: { errors: number }) {
  const label = errors ? `Error: ${errors} ${errors === 1 ? "span" : "spans"}` : "OK";
  return <span className={`obs-trace-status${errors ? " is-error" : ""}`} role="img" aria-label={label} title={label}><Icon name={errors ? "alert" : "check"} /></span>;
}

function LatencyBreakdown({ services, colorOf = serviceColor }: { services: Array<{ service: string; self_ms: number }> | undefined; colorOf?: (service: string) => string }) {
  if (!services) return <div className="obs-latency-split is-empty" aria-hidden="true" />;
  const total = services.reduce((sum, s) => sum + s.self_ms, 0) || 1;
  const label = services.map((s) => `${s.service}: ${ms(s.self_ms)} (${((100 * s.self_ms) / total).toFixed(0)}%)`).join("\n");
  return <div className="obs-latency-split" role="img" aria-label={label} title={label}>{services.map((s) => <div key={s.service} style={{ flexGrow: Math.max(1, (100 * s.self_ms) / total), background: colorOf(s.service) }} />)}</div>;
}

type TraceSort = "start" | "duration_ms" | "spans";

function SortHeader({ id, label, sort, dir, onSort, className }: { id: TraceSort; label: string; sort: TraceSort; dir: 1 | -1; onSort: (id: TraceSort) => void; className?: string }) {
  return <th className={className} aria-sort={sort === id ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className="obs-th-sort" onClick={() => onSort(id)}>{label}{sort === id ? (dir > 0 ? " ↑" : " ↓") : ""}</button>
  </th>;
}

/** Flow Map as its own tab, as in Datadog: the explorer opens on the list. */
function TraceFlowTab({ api, workspace, range, tick, search, onService }: TabProps & { search: string; onService: (name: string) => void }) {
  const flow = usePageData<ObsTraceFlow>(() => api.traceFlow(workspace.cluster, workspace.project, range, search), [api, workspace.cluster, workspace.project, range, tick, search]);
  return <FlowMap flow={flow.data} error={flow.error} onService={onService} />;
}

/** One span, under 5 ms, no error, whose request is not in the trace store (loneSpan in the API, which reads past these). */
const isStray = (t: { spans: number; errors: number; duration_ms: number; root_missing?: boolean }) =>
  t.spans <= 1 && t.errors === 0 && t.duration_ms < 5 && t.root_missing !== false;

function TraceList({ api, workspace, range, tick, search, onTrace }: TabProps & { search: string; onTrace: (id: string) => void; onService?: (name: string) => void }) {
  const [polls, setPolls] = useState(false);
  const { data, error, stale } = usePageData<ObsTraces>(() => api.traces(workspace.cluster, workspace.project, range, { search, polls }), [api, workspace.cluster, workspace.project, range, tick, search, polls]);
  const pages = useMorePages(data, samplePages(tracesOf, traceKey, (round) => api.traces(workspace.cluster, workspace.project, range, { search, polls, round })), `${workspace.cluster}|${workspace.project}|${range}|${search}|${polls}`);
  const languages = useServiceLanguages(api, workspace);
  const flow = usePageData<ObsTraceFlow>(() => api.traceFlow(workspace.cluster, workspace.project, range, search), [api, workspace.cluster, workspace.project, range, tick, search]);
  const costs = useMemo(() => new Map((flow.data?.traces ?? []).map((t) => [t.trace_id, t])), [flow.data]);
  const [sort, setSort] = useState<TraceSort>("start");
  const [dir, setDir] = useState<1 | -1>(-1);
  const [showStray, setShowStray] = useState(false);
  const all = useMemo(() => pages.rows.map((t) => {
    const cost = costs.get(t.trace_id);
    return { ...t, errors: cost?.errors ?? t.errors ?? 0, spans: cost?.spans ?? t.spans ?? t.matched_spans, services: cost?.services };
  }), [pages.rows, costs]);
  // A lone, quick, healthy span with no request around it (a pool's SELECT 1, a
  // secret-store call) filled the newest list; unless searched for, it is folded away.
  const strays = useMemo(() => search.trim() ? 0 : all.filter(isStray).length, [all, search]);
  const hideStray = strays > 0 && strays < all.length && !showStray;
  const drawn = useMemo(() => (hideStray ? all.filter((t) => !isStray(t)) : all), [all, hideStray]);
  // The box drawn in the chart belongs to one search over one range.
  const boxFor = `${workspace.cluster}|${workspace.project}|${range}|${search}`;
  const [picked, setPicked] = useState<{ key: string; box: ScatterBox } | null>(null);
  const box = picked?.key === boxFor ? picked.box : null;
  const rows = useMemo(() => (box ? drawn.filter((t) => inBox(t, box)) : [...drawn]).sort((a, b) => dir * (sort === "start" ? a.start.localeCompare(b.start) : a[sort] - b[sort])), [drawn, box, sort, dir]);
  // As many rows as reach the end of the facets; the rest are on the next pages.
  const fill = useFillRows(rows.length);
  const { page: shownRows, pager } = usePaged(rows, `${search}|${polls}|${showStray}|${sort}|${dir}|${range}|${box ? JSON.stringify(box) : ""}`, fill.size);
  const legend = useMemo(() => {
    const sums = new Map<string, number>();
    for (const t of flow.data?.traces ?? []) for (const s of t.services) sums.set(s.service, (sums.get(s.service) ?? 0) + s.self_ms);
    return [...sums.entries()].sort((a, b) => b[1] - a[1]).map(([name]) => name);
  }, [flow.data]);
  // Colours by rank in the legend, so the services shown never share one (a
  // name hash gave two busy services near-identical purples); the rest keep their hash colour.
  const colorOf = (name: string) => { if (!legend.length) return serviceColor(name); const i = legend.indexOf(name); return i >= 0 && i < SERIES_COLORS.length ? SERIES_COLORS[i] : serviceColor(name); };
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  if (!data.traces.length) return <p className="muted obs-empty">No traces match this search in the selected range. Widen the range or remove a filter.</p>;
  const failing = rows.filter((t) => t.errors > 0).length;
  const prefix = sharedPrefix(rows.map((t) => t.root_service));
  const onSort = (id: TraceSort) => { if (id === sort) setDir(dir > 0 ? -1 : 1); else { setSort(id); setDir(-1); } };
  return <>
    {flow.data && allCapturedAlone(rows.map((t) => costs.get(t.trace_id)?.spans ?? data.traces.find((x) => x.trace_id === t.trace_id)?.spans)) && <div className="obs-callout" role="note">{ALONE_NOTE}</div>}
    <TraceScatter traces={drawn} range={range} box={box} onBox={(next) => setPicked(next ? { key: boxFor, box: next } : null)} onTrace={onTrace} />
    <section ref={fill.ref} className={`card obs-trace-card${stale ? " is-stale" : ""}`} aria-label="Traces" aria-busy={stale}>
      <header>
        <h3>Traces</h3>
        {(stale || isPending(data)) && <span className="obs-chip" role="status">{stale ? "Searching…" : "Reading more…"}</span>}
        <span className="muted">{stale ? "Previous results: " : ""}<span title="Matches from across the whole range, newest first; when a part of the range holds more than 10, a sample of it">{plural(rows.length, "match").replace("matchs", "matches")}, newest first</span>{failing ? `, ${failing} with errors` : ", none with errors"}</span>
        {(hideStray || showStray) && strays > 0 && <button type="button" className="obs-link" onClick={() => setShowStray(!showStray)} title="Single quick spans with no request around them: connection checks, secret-store and pool calls">{showStray ? "Hide" : "Show"} {plural(strays, "lone span")}</button>}
        {(data.polls_hidden || polls) && <button type="button" className="obs-link" onClick={() => setPolls(!polls)} title="Long polls (Temporal task-queue polls, watches) wait about a minute on purpose; traces that only poll are left out unless shown.">{polls ? "Hide long polls" : "Show long polls"}</button>}
        {legend.length > 0 && <ul className="obs-breakdown-key" aria-label="Services in the breakdown">{legend.slice(0, 6).map((name) => <li key={name}><i style={{ background: colorOf(name) }} />{name}</li>)}{legend.length > 6 && <li>+{legend.length - 6} more</li>}</ul>}
      </header>
      <div className="table-wrap obs-phone-cards-wrap"><table className="obs-trace-table obs-phone-cards">
        <colgroup><col className="is-status" /><col className="is-date" /><col className="is-service" /><col /><col className="is-num" /><col className="is-spans" /><col className="is-break" /></colgroup>
        <thead><tr><th aria-label="Status"></th><SortHeader id="start" label="Date" sort={sort} dir={dir} onSort={onSort} /><ServiceHeader label="Root service" prefix={prefix} /><th>Resource</th><SortHeader id="duration_ms" label="Duration" className="num" sort={sort} dir={dir} onSort={onSort} /><SortHeader id="spans" label="Spans" className="num" sort={sort} dir={dir} onSort={onSort} /><th title="Which services the time went to">Breakdown</th></tr></thead>
        <tbody>{shownRows.map((t) => <tr key={t.trace_id} data-row-id={t.trace_id} tabIndex={0} onClick={() => onTrace(t.trace_id)} onKeyDown={(e) => { if (e.key === "Enter") onTrace(t.trace_id); }}>
          <td><StatusChip errors={t.errors} /></td><td data-label="Date" className="is-time" title={new Date(t.start).toISOString()}>{stamp(t.start)}</td><td data-label="Root service" title={t.root_service}>{t.root_service ? <ServiceName name={t.root_service} prefix={prefix} language={languages.get(t.root_service) ?? ""} colorOf={colorOf} /> : <span className="muted">-</span>}</td>
          <td data-label="Resource" className="obs-phone-cards-wide" title={t.root_name}><code>{t.root_name || "-"}</code>{t.root_missing && <span className="obs-chip obs-upstream-chip" title="The span that started this trace was not received: the request carried a trace id from a caller outside this workspace (a mobile app, a browser, a service traced elsewhere). The first span received is shown.">from upstream</span>}</td><td data-label="Duration" className="num">{ms(t.duration_ms)}</td><td data-label="Spans" className="num">{t.spans}</td><td data-label="Latency breakdown" className="obs-phone-cards-wide"><LatencyBreakdown services={t.services} colorOf={colorOf} /></td>
        </tr>)}</tbody>
      </table></div>
      <footer className="obs-trace-foot"><p className="muted">The breakdown is each service's own time, not counting time waiting for what it calls{pages.rows.length > (flow.data?.traces.length ?? 0) ? `, shown for the newest ${flow.data?.traces.length ?? 0}` : ""}. Click a row to open the trace.</p>{pager}{pages.footer}</footer>
    </section>
  </>;
}

function SpanList({ api, workspace, range, tick, search, onTrace }: TabProps & { search: string; onTrace: (id: string) => void }) {
  const { data, error } = usePageData<ObsSpanHits>(() => api.spans(workspace.cluster, workspace.project, range, search), [api, workspace.cluster, workspace.project, range, tick, search]);
  const pages = useMorePages(data, samplePages(spansOf, spanKey, (round) => api.spans(workspace.cluster, workspace.project, range, search, round)), `${workspace.cluster}|${workspace.project}|${range}|${search}`);
  const languages = useServiceLanguages(api, workspace);
  const prefix = useMemo(() => sharedPrefix(pages.rows.map((s) => s.service)), [pages.rows]);
  const fill = useFillRows(pages.rows.length);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  if (!data.spans.length) return <p className="muted obs-empty">No spans match this search in the selected range. Widen the range or remove a filter.</p>;
  return <>
    <section ref={fill.ref} className="card obs-trace-card" aria-label="Spans">
      <header><h3>Spans</h3>{isPending(data) && <span className="obs-chip" role="status">Reading more…</span>}<span className="muted">{plural(pages.rows.length, "match").replace("matchs", "matches")}, newest first</span></header>
      <Paged rows={pages.rows} reset={`${search}|${range}`} size={fill.size}>{(page, pager) => <><div className="table-wrap"><table className="obs-trace-table">
        <colgroup><col className="is-status" /><col className="is-date" /><col className="is-service" /><col /><col className="is-kind" /><col className="is-num" /></colgroup>
        <thead><tr><th aria-label="Status"></th><th>Date</th><ServiceHeader label="Service" prefix={prefix} /><th>Resource</th><th>Kind</th><th className="num">Duration</th></tr></thead>
        <tbody>{page.map((s) => <tr key={`${s.trace_id}/${s.span_id}`} tabIndex={0} onClick={() => onTrace(s.trace_id)} onKeyDown={(e) => { if (e.key === "Enter") onTrace(s.trace_id); }}>
          <td><StatusChip errors={s.status === "error" ? 1 : 0} /></td><td className="is-time">{stamp(s.start)}</td><td><ServiceName name={s.service} prefix={prefix} language={languages.get(s.service) ?? ""} /></td>
          <td title={s.name}><code>{s.name || "-"}</code></td><td>{s.kind || "-"}</td><td className="num">{ms(s.duration_ms)}</td>
        </tr>)}</tbody>
      </table></div>{pager}</>}</Paged>
    </section>
    <p className="muted">Up to 3 matching spans from each of the 50 newest matching traces. Click a row to open its trace.</p>
  </>;
}

function TraceSeries({ api, workspace, range, tick, search, viz, groupBy, measure, onGroup, onMeasure }: TabProps & {
  search: string; viz: TraceViz; groupBy: string; measure: string; onGroup: (g: string) => void; onMeasure: (m: string) => void;
}) {
  const { data, error } = usePageData<ObsTraceAnalytics>(() => api.traceAnalytics(workspace.cluster, workspace.project, range, groupBy, measure, undefined, search),
    [api, workspace.cluster, workspace.project, range, tick, groupBy, measure, search]);
  // Decimals by size: "120/s", "3.4/s", "0.025/s", not "120.000/s".
  const format = (v: number) => (data?.unit === "ms" ? ms(v) : `${v.toFixed(v >= 100 ? 0 : v >= 10 ? 1 : v >= 1 ? 2 : 3)}/s`);
  const max = Math.max(1e-9, ...(data?.totals ?? []).map((t) => t.value ?? 0));
  return <>
    <div className="obs-filter-bar">
      <label><span>Measure</span><select aria-label="Measure" value={measure} onChange={(e) => onMeasure(e.target.value)}>{TRACE_MEASURES.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
      <label><span>Group by</span><select aria-label="Group by" value={groupBy} onChange={(e) => onGroup(e.target.value)}>{TRACE_GROUPS.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
    </div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <>
      {(data.capped || data.covered_from) && <p className="muted">{cappedNote(data.capped, "This view")} <CoverageChip coveredFrom={data.covered_from} /></p>}
      {viz === "timeseries" && <TimeChart title={TRACE_MEASURES.find(([id]) => id === data.measure)?.[1] ?? data.measure} hint={TRACE_GROUPS.find(([id]) => id === data.group_by)?.[1]} series={data.series} rangeKey={data.range} format={format} />}
      {viz === "toplist" && <ol className="obs-toplist obs-toplist-wide">{data.totals.slice(0, 25).map((t) => <li key={t.name}><span><code>{t.name}</code></span>
        <span className="obs-toplist-bar"><span style={{ width: `${((t.value ?? 0) / max) * 100}%` }} /></span><strong>{t.value === null ? "-" : format(t.value)}</strong></li>)}</ol>}
      {viz === "table" && <TraceTotalsTable totals={data.totals} group={TRACE_GROUPS.find(([id]) => id === data.group_by)?.[1] ?? "Group"}
        measure={TRACE_MEASURES.find(([id]) => id === data.measure)?.[1] ?? data.measure} format={format} additive={data.unit !== "ms"} />}
    </>}
  </>;
}

/** The Table tab: one row per group, largest first. A rate also shows its share of the
 * whole and a bar; a latency is not additive, so its bar is against the slowest group. */
function TraceTotalsTable({ totals, group, measure, format, additive }: {
  totals: Array<{ name: string; value: number | null }>; group: string; measure: string; format: (v: number) => string; additive: boolean;
}) {
  if (!totals.length) return <EmptyState kind="no-data" />;
  const rows = [...totals].sort((a, b) => (b.value ?? -1) - (a.value ?? -1) || a.name.localeCompare(b.name));
  const sum = rows.reduce((total, t) => total + (t.value ?? 0), 0);
  const max = Math.max(1e-9, ...rows.map((t) => t.value ?? 0));
  return <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table obs-totals-table">
    <thead><tr><th>{group}</th><th className="num">{measure}</th><th>{additive ? "Share" : "Against the highest"}</th></tr></thead>
    <tbody>{rows.map((t) => <tr key={t.name}>
      <td title={t.name}><code>{t.name}</code></td>
      <td className="num">{t.value === null ? "-" : format(t.value)}</td>
      <td><span className="obs-share"><span className="obs-toplist-bar"><span style={{ width: `${((t.value ?? 0) / (additive ? Math.max(sum, 1e-9) : max)) * 100}%` }} /></span>
        <small className="muted">{t.value === null ? "" : `${(((t.value) / (additive ? Math.max(sum, 1e-9) : max)) * 100).toFixed(1)}%`}</small></span></td>
    </tr>)}</tbody>
  </table></div>;
}

// --- Log Explorer ---

type LogViz = "list" | "patterns" | "transactions" | "timeseries" | "toplist";
const LOG_GROUPS: Array<[string, string]> = [["service_name", "Service"], ["detected_level", "Level"], ["namespace", "Namespace"], ["pod", "Pod"], ["container", "Container"]];

/** Reads key=value pairs or a JSON object out of a log line. */
export function logAttributes(message: string): Array<[string, string]> {
  const text = message.trim();
  if (text.startsWith("{")) {
    try {
      const parsed = JSON.parse(text) as Record<string, unknown>;
      return Object.entries(parsed).map(([k, v]) => [k, typeof v === "string" ? v : JSON.stringify(v)] as [string, string]);
    } catch { /* not JSON */ }
  }
  const out: Array<[string, string]> = [];
  for (const m of text.matchAll(/([A-Za-z_][\w.-]*)=("(?:[^"\\]|\\.)*"|\S+)/g)) out.push([m[1], m[2].replace(/^"(.*)"$/, "$1")]);
  return out;
}

export function LogExplorer({ api, workspace, range, tick, onTrace }: TabProps & { onTrace: (id: string) => void }) {
  const [state, setState] = useUrlFilter<{ search?: string; viz?: LogViz; group_by?: string }>("logs", {});
  const search = state.search ?? "";
  const viz = state.viz ?? "list";
  // Facets the log store is still counting come on a later read (as the
  // trace facets): asked again every 5 seconds until they do.
  const [facetRetry, setFacetRetry] = useState(0);
  const facets = usePageData<ObsFacets>(() => api.logFacets(workspace.cluster, workspace.project, range, search), [api, workspace.cluster, workspace.project, range, tick, search, facetRetry]);
  const facetsPending = facets.data?.pending?.length ? facets.data.pending : null;
  useEffect(() => {
    if (!facetsPending) return;
    const timer = window.setTimeout(() => setFacetRetry((n) => n + 1), 5_000);
    return () => window.clearTimeout(timer);
  }, [facetsPending]);
  const languages = useServiceLanguages(api, workspace);
  const list = facetList(facets.data, languages);
  const setSearch = (next: string) => setState({ ...state, search: next || undefined });
  const parsed = useMemo(() => parseQuery(search), [search]);
  const [open, setOpen] = useState<ObsLogLine | null>(null);
  return <div className="obs-explorer">
    <FacetPanel facets={list} query={parsed} onChange={(next) => setSearch(formatQuery(next))} />
    <div className="obs-explorer-main">
      <QueryBar value={search} onSubmit={setSearch} facets={suggestionsFrom(list, ["trace_id", "host"])} placeholder="e.g. service:demo-orders level:error -namespace:kube-system timeout @order_id:42" />
      {facets.error && <p className="notice error">{facets.error === "invalid search" ? "The search could not be read. Example: service:orders level:error timeout" : facets.error}</p>}
      {facetsPending && <p className="muted">Still counting {facetsPending.join(", ")}…</p>}
      <div className="obs-tabs-row">
        <Tabs value={viz} onChange={(v) => setState({ ...state, viz: v })} label="Visualization" tabs={[["list", "List"], ["patterns", "Patterns"], ["transactions", "Transactions"], ["timeseries", "Timeseries"], ["toplist", "Top List"]]} />
        <SavedViewsBar api={api} workspace={workspace} page="logs" state={state} onApply={setState} />
      </div>
      {viz === "list" && <LogList api={api} workspace={workspace} range={range} tick={tick} search={search} onOpen={setOpen} onTrace={onTrace} />}
      {viz === "patterns" && <LogPatternsView api={api} workspace={workspace} range={range} tick={tick} search={search} onTrace={onTrace} onPattern={(p) => setSearch(formatQuery({ ...parsed, text: [parsed.text, p].filter(Boolean).join(" ") }))} />}
      {viz === "transactions" && <LogTransactions api={api} workspace={workspace} range={range} tick={tick} search={search} onTrace={onTrace} />}
      {(viz === "timeseries" || viz === "toplist") && <LogSeries api={api} workspace={workspace} range={range} tick={tick} search={search} viz={viz} groupBy={state.group_by ?? "service_name"} onGroup={(g) => setState({ ...state, group_by: g })} />}
    </div>
    {open && <LogPanel api={api} workspace={workspace} line={open} onClose={() => setOpen(null)} onTrace={(id) => { setOpen(null); onTrace(id); }}
      onFilter={(key, value) => { setOpen(null); setSearch(formatQuery({ ...parsed, terms: [...parsed.terms, { key, value, negate: false }] })); }} />}
  </div>;
}

function LogList({ api, workspace, range, tick, search, onOpen, onTrace }: TabProps & { search: string; onOpen: (line: ObsLogLine) => void; onTrace: (id: string) => void }) {
  const [live, setLive] = useState(false);
  const [beat, setBeat] = useState(0);
  useEffect(() => {
    if (!live) return;
    const timer = window.setInterval(() => { if (document.visibilityState === "visible") setBeat((v) => v + 1); }, 5000);
    return () => window.clearInterval(timer);
  }, [live]);
  const { data, error } = usePageData<ObsLogs>(() => api.logs(workspace.cluster, workspace.project, range, { search, live }), [api, workspace.cluster, workspace.project, range, tick, search, live, beat]);
  const pages = useMorePages(data, logPages(linesOf, lineKey, (before) => api.logs(workspace.cluster, workspace.project, range, { search, live, before })), `${workspace.cluster}|${workspace.project}|${range}|${search}|${live}`);
  return <>
    <label className="obs-check"><input type="checkbox" checked={live} onChange={(e) => setLive(e.target.checked)} /> Live (last 5 minutes, every 5 seconds)</label>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={8} /> : <>
      {!live && (data.pending?.includes("volume") ? <Skeleton lines={4} label="Loading log volume" /> : <LogVolume volume={data.volume} rangeKey={data.range} byLevel={data.volume_by_level ?? true} note={data.volume_note} />)}
      {!data.lines.length ? <p className="muted obs-empty">No matching logs in this range.</p> : <>
        <Paged rows={pages.rows} reset={`${search}|${range}|${live}`}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table obs-log-table">
          <thead><tr><th>Time</th><th>Service</th><th>Level</th><th>Message</th><th>Trace</th></tr></thead>
          <tbody>{page.map((line, i) => { const v = readLogLine(line.level, line.message); return <tr key={`${line.time}/${i}`} className={`obs-row-open obs-log-row is-${levelKey(v.level)}`} onClick={() => onOpen(line)}>
            <td className="obs-nowrap">{clock(line.time)}</td><td>{line.service ? <EntityLink entity={{ kind: "service", name: line.service }} className="obs-service-tag" /> : "-"}</td>
            <td><LogLevel view={v} /></td>
            <td className="obs-log-cell"><code>{v.message}</code>{v.fields > 0 && <span className="obs-log-fields">+{v.fields} fields</span>}</td>
            <td className="obs-log-trace" onClick={(e) => e.stopPropagation()}><TraceLink id={line.trace_id} onTrace={onTrace} /></td>
          </tr>; })}</tbody>
        </table></div>{pager}</>}</Paged>
        <div className="obs-trace-foot"><p className="muted">{pages.rows.length.toLocaleString("en-GB")} lines, newest first. Click a line for details.</p>{pages.footer}</div>
      </>}
    </>}
  </>;
}

function PanelLevel({ line }: { line: ObsLogLine }) {
  const v = readLogLine(line.level, line.message);
  const key = levelKey(v.level);
  return <span className={`obs-chip${key === "error" ? " is-bad" : key === "warn" ? " is-warn" : ""}`}>{v.level || "log"}</span>;
}

function LogPanel({ api, workspace, line, onClose, onTrace, onFilter }: { api: ObservabilityApi; workspace: ObsWorkspace; line: ObsLogLine; onClose: () => void; onTrace: (id: string) => void; onFilter: (key: string, value: string) => void }) {
  const attributes = logAttributes(line.message);
  const at = new Date(line.time).getTime() / 1000;
  const around = `abs:${Math.floor(at - 60)}-${Math.floor(Math.min(at + 60, Date.now() / 1000))}`;
  const context = usePageData<ObsLogs>(() => line.pod ? api.logs(workspace.cluster, workspace.project, around, { search: `pod:${line.pod}` }) : Promise.resolve({ lines: [] } as unknown as ObsLogs),
    [api, workspace.cluster, workspace.project, around, line.pod]);
  const near = usePageData<ObsTraces>(() => !line.trace_id && line.pod ? api.traces(workspace.cluster, workspace.project, around, { search: `pod:${line.pod}` }) : Promise.resolve({ traces: [] } as unknown as ObsTraces),
    [api, workspace.cluster, workspace.project, around, line.pod, line.trace_id]);
  const nearest = [...(near.data?.traces ?? [])].sort((a, b) => Math.abs(new Date(a.start).getTime() / 1000 - at) - Math.abs(new Date(b.start).getTime() / 1000 - at)).slice(0, 5);
  return <SidePanel label="Log" onClose={onClose} wide={false} header={<div><small className="muted">{clock(line.time)} · {line.service || "no service"}</small>
    <h3 className="obs-panel-title"><PanelLevel line={line} /></h3></div>}>
    <div className="obs-page">
      <pre className="obs-stack">{line.message}</pre>
      <dl className="obs-kv">
        <dt>Service</dt><dd>{line.service ? <button type="button" className="obs-link" onClick={() => onFilter("service", line.service)}>{line.service}</button> : "-"}</dd>
        <dt>Namespace</dt><dd>{line.namespace ? <button type="button" className="obs-link" onClick={() => onFilter("namespace", line.namespace)}>{line.namespace}</button> : "-"}</dd>
        <dt>Pod</dt><dd>{line.pod ? <button type="button" className="obs-link" onClick={() => onFilter("pod", line.pod)}>{line.pod}</button> : "-"}</dd>
        <dt>Trace</dt><dd>{line.trace_id ? <button type="button" className="obs-link obs-mono" onClick={() => onTrace(line.trace_id)}>{line.trace_id}</button> : "-"}</dd>
      </dl>
      {attributes.length > 0 && <section><h4>Attributes</h4><div className="obs-attrs">{attributes.map(([k, v]) => <div key={k} className="obs-attr"><span>{k}</span>
        <button type="button" className="obs-attr-filter" title="Filter by this value" onClick={() => onFilter(k, v)}><code>{v}</code></button></div>)}</div></section>}
      {!line.trace_id && line.pod && <section><h4>Traces from the same pod (±1 minute)</h4>
        <p className="muted">This line has no trace ID, so these are the closest in time, not a certain match.</p>
        {!near.data ? <Skeleton lines={2} /> : !nearest.length ? <p className="muted obs-empty">None.</p> : <ul className="obs-event-list">{nearest.map((t) => <li key={t.trace_id}><button type="button" onClick={() => onTrace(t.trace_id)}><code>{t.root_name}</code><small>{clock(t.start)}</small><span className="obs-event-dur">{ms(t.duration_ms)}</span></button></li>)}</ul>}
      </section>}
      <section><h4>Surrounding logs from the same pod (±1 minute)</h4>
        {!context.data ? <Skeleton lines={3} /> : !context.data.lines.length ? <p className="muted obs-empty">None.</p> : <LogTable lines={context.data.lines.slice(0, 40)} onTrace={onTrace} showService={false} />}
      </section>
    </div>
  </SidePanel>;
}

const CHANGE_WORDS: Record<PatternChange["kind"], string> = { new: "New", more: "More", stopped: "Stopped" };
const changeWord = (change: PatternChange) => (change.kind === "more" ? `${change.times.toFixed(change.times < 10 ? 1 : 0)}×` : CHANGE_WORDS[change.kind]);

/** Patterns that began, grew or stopped within the range: usually the line that explains the rest. */
function PatternChanges({ data, changes, onOpen }: { data: ObsLogPatterns; changes: Map<string, PatternChange>; onOpen: (pattern: ObsLogPattern) => void }) {
  const [all, setAll] = useState(false);
  const list = changedPatterns(data.patterns, changes);
  if (!list.length) return null;
  const when = (t: number) => new Date(t * 1000).toLocaleString("en-GB", spansDays(data.range) ? { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" } : { hour: "2-digit", minute: "2-digit" });
  return <section className="card obs-pattern-changes">
    <div className="obs-chart-heading"><h3>What the logs started or stopped saying</h3></div>
    <ol>{(all ? list : list.slice(0, 4)).map(({ pattern: p, change }) => <li key={p.pattern} className={`obs-log-row is-${levelKey(p.level)}`}>
      <span className={`obs-chip obs-pattern-change is-${change.kind}`}>{changeWord(change)}</span>
      <div><button type="button" className="obs-link" onClick={() => onOpen(p)}><code className="obs-clamp-2">{p.pattern}</code></button>
        <small className="muted">{[p.services.slice(0, 2).join(", "), p.level, change.kind === "stopped" ? `none since about ${when(change.at)}` : change.kind === "new" ? `since about ${when(change.at)}, not before` : `since about ${when(change.at)}`].filter(Boolean).join(" · ")}</small></div>
      <PatternBars counts={p.timeline!} />
    </li>)}</ol>
    {list.length > 4 && <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all ${list.length}`}</button>}
  </section>;
}

function LogPatternsView({ api, workspace, range, tick, search, onPattern, onTrace }: TabProps & { search: string; onPattern: (text: string) => void; onTrace: (id: string) => void }) {
  const { data, error } = usePageData<ObsLogPatterns>(() => api.logPatterns(workspace.cluster, workspace.project, range, { search }), [api, workspace.cluster, workspace.project, range, tick, search]);
  const [open, setOpen] = useState<ObsLogPattern | null>(null);
  const changes = useMemo(() => (data ? patternChanges(data) : new Map<string, PatternChange>()), [data]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.patterns.length) return <p className="muted obs-empty">No patterns in this range.</p>;
  const narrow = (p: ObsLogPattern) => onPattern(p.pattern.split("<")[0].trim().split(" ").slice(0, 3).join(" "));
  return <>
    <PatternChanges data={data} changes={changes} onOpen={setOpen} />
    <p className="muted">{data.sampled ? `About ${data.lines.toLocaleString("en-GB")} lines, estimated from ${data.sampled.toLocaleString("en-GB")} spread over the range (rare lines can be missing: search to narrow it down),` : `${data.lines.toLocaleString("en-GB")} lines${data.truncated ? ` (the newest, since ${data.covered_from ? clock(data.covered_from) : "the read limit"})` : ""}`} grouped into {data.patterns.length} patterns: numbers, ids and addresses are replaced by placeholders. Open a pattern for its lines, requests and likely cause.</p>
    <Paged rows={data.patterns} reset={`${search}|${range}`}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th className="num">Count</th><th>Level</th><th>Pattern</th><th>Over the range</th><th>Service</th></tr></thead>
      <tbody>{page.map((p) => <tr key={p.pattern} className={`obs-row-open obs-log-row is-${levelKey(p.level)}`} tabIndex={0} onClick={() => setOpen(p)} onKeyDown={(e) => { if (e.key === "Enter") setOpen(p); }}>
        <td className="num">{p.count.toLocaleString("en-GB")}</td><td><span className="obs-log-level">{p.level || "-"}</span></td>
        <td>{changes.has(p.pattern) && <span className={`obs-chip obs-pattern-change is-${changes.get(p.pattern)!.kind}`}>{changeWord(changes.get(p.pattern)!)}</span>}<code className="obs-pattern" title={p.sample}>{p.pattern}</code></td>
        <td>{p.timeline ? <PatternBars counts={p.timeline} /> : null}</td>
        <td>{p.services.map((name) => <EntityLink key={name} entity={{ kind: "service", name }} className="obs-service-tag" />)}</td></tr>)}</tbody>
    </table></div>{pager}</>}</Paged>
    {open && <PatternPanel pattern={open} onClose={() => setOpen(null)} onTrace={(id) => { setOpen(null); onTrace(id); }} onNarrow={() => { setOpen(null); narrow(open); }} />}
  </>;
}

/** A pattern's lines over the range, as equal-width bars. */
function PatternBars({ counts }: { counts: number[] }) {
  const max = Math.max(1, ...counts);
  return <span className="obs-spark obs-pattern-bars" role="img" aria-label={`${counts.reduce((a, b) => a + b, 0)} lines over the range`}>{counts.map((v, i) => <span key={i} style={{ height: `${v ? Math.max(12, (v / max) * 100) : 0}%` }} />)}</span>;
}

function PatternPanel({ pattern, onClose, onTrace, onNarrow }: { pattern: ObsLogPattern; onClose: () => void; onTrace: (id: string) => void; onNarrow: () => void }) {
  const samples = pattern.samples ?? [];
  const diagnosis = samples.find((s) => /error|exception|fail|refused|timeout|denied|panic/i.test(s.message))?.message ?? pattern.sample;
  const quiet = pattern.timeline ? pattern.timeline.findIndex((v) => v > 0) : -1;
  return <SidePanel label="Log pattern" onClose={onClose} header={<div><small className="muted">Log pattern · {pattern.level || "no level"}</small><h3 className="obs-panel-title obs-break"><code>{pattern.pattern.length > 160 ? `${pattern.pattern.slice(0, 159)}…` : pattern.pattern}</code></h3></div>}
    actions={<button type="button" className="btn btn-secondary" onClick={onNarrow}>Show matching lines</button>}>
    <div className="obs-page">
      <div className="card-grid obs-stats">
        <Stat label="Lines" value={pattern.count.toLocaleString("en-GB")} note={`${pattern.with_trace ?? 0} carry a trace id`} />
        <Stat label="Services" value={String(pattern.services.length)} note={pattern.services.slice(0, 2).join(", ") || "not named"} />
        <Stat label="Pods" value={pattern.pods === undefined ? "-" : String(pattern.pods)} note={pattern.pods && pattern.pods > 1 ? "spread over pods: not one bad pod" : pattern.pods === 1 ? "one pod only" : undefined} />
        <Stat label="First / last seen" value={pattern.first_seen ? new Date(pattern.first_seen).toLocaleTimeString("en-GB") : "-"} note={`last ${new Date(pattern.last_seen).toLocaleTimeString("en-GB")}`} />
      </div>
      {pattern.timeline && <section className="obs-section"><h4>When it happened</h4><PatternBars counts={pattern.timeline} /><div className="obs-pattern-axis muted"><span>start of range</span><span>now</span></div>
        <p className="muted">{quiet > 0 ? "It started partway through the range: check what changed just before (a release, a restart, a dependency)." : "Present from the start of the range: a steady pattern, or one older than the range."}</p></section>}
      <DiagnosisCard type="" message={diagnosis} />
      <section className="obs-section"><h4>Newest lines ({samples.length})</h4>
        {!samples.length ? <pre className="obs-stack">{pattern.sample}</pre> : <ul className="obs-finding-list">{samples.map((l, i) => <li key={i}>
          <div className="obs-finding-head"><small className="muted">{new Date(l.time).toLocaleString("en-GB")}</small>
            {l.service && <EntityLink entity={{ kind: "service", name: l.service }} />}
            {l.pod && <EntityLink entity={{ kind: "pod", namespace: l.namespace, name: l.pod }} code />}
            {l.trace_id && <button type="button" className="obs-link" onClick={() => onTrace(l.trace_id)}>Open its request →</button>}</div>
          <pre className="obs-stack">{l.message}</pre>
        </li>)}</ul>}
      </section>
    </div>
  </SidePanel>;
}

/** Datadog's Transactions: the lines of one request, grouped by trace id. */
function LogTransactions({ api, workspace, range, tick, search, onTrace }: TabProps & { search: string; onTrace: (id: string) => void }) {
  const { data, error } = usePageData<ObsLogs>(() => api.logs(workspace.cluster, workspace.project, range, { search }), [api, workspace.cluster, workspace.project, range, tick, search]);
  const groups = useMemo(() => {
    const map = new Map<string, ObsLogLine[]>();
    for (const line of data?.lines ?? []) if (line.trace_id) map.set(line.trace_id, [...(map.get(line.trace_id) ?? []), line]);
    return [...map.entries()].map(([id, lines]) => {
      const times = lines.map((l) => new Date(l.time).getTime());
      return { id, lines, services: [...new Set(lines.map((l) => l.service).filter(Boolean))], errors: lines.filter((l) => l.level.startsWith("err")).length, start: Math.min(...times), span: Math.max(...times) - Math.min(...times) };
    }).sort((a, b) => b.start - a.start);
  }, [data]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!groups.length) return <p className="muted obs-empty">No logs carry a trace id in this range.</p>;
  return <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
    <thead><tr><th>Start</th><th>Service</th><th className="num">Log</th><th className="num">Error</th><th className="num">Span</th><th>Trace</th></tr></thead>
    <tbody>{groups.map((g) => <tr key={g.id}><td className="obs-nowrap">{clock(new Date(g.start).toISOString())}</td><td>{g.services.join(", ")}</td><td className="num">{g.lines.length}</td>
      <td className={`num${g.errors ? " is-bad" : ""}`}>{g.errors}</td><td className="num">{ms(g.span)}</td><td><TraceLink id={g.id} onTrace={onTrace} /></td></tr>)}</tbody>
  </table></div>;
}

function LogSeries({ api, workspace, range, tick, search, viz, groupBy, onGroup }: TabProps & { search: string; viz: LogViz; groupBy: string; onGroup: (g: string) => void }) {
  const { data, error } = usePageData<ObsLogAnalytics>(() => api.logAnalytics(workspace.cluster, workspace.project, range, { search }, groupBy), [api, workspace.cluster, workspace.project, range, tick, search, groupBy]);
  const max = Math.max(1, ...(data?.totals ?? []).map((t) => t.count));
  return <>
    <div className="obs-filter-bar"><label><span>Group by</span><select aria-label="Group by" value={groupBy} onChange={(e) => onGroup(e.target.value)}>{LOG_GROUPS.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label></div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : viz === "timeseries"
      ? <TimeChart title="Log count" hint={LOG_GROUPS.find(([id]) => id === data.group_by)?.[1]} series={data.series} rangeKey={data.range} format={(v) => String(Math.round(v))} integer />
      : <ol className="obs-toplist obs-toplist-wide">{data.totals.slice(0, 25).map((t) => <li key={t.name}><span>{t.name}</span><span className="obs-toplist-bar"><span style={{ width: `${(t.count / max) * 100}%` }} /></span><strong>{Math.round(t.count).toLocaleString("en-GB")}</strong></li>)}</ol>}
  </>;
}

// --- Error Tracking ---

const STATUS_LABELS: Record<ObsIssueStatus, string> = { open: "Open", ignored: "Ignored", resolved: "Resolved" };

export function ErrorTracking({ api, workspace, range, tick, onTrace, onInvestigate }: TabProps & { onTrace: (id: string) => void; onInvestigate?: (seed: ObservedIncident) => void }) {
  const [reload, setReload] = useState(0);
  const { data, error } = usePageData<ObsErrors>(() => api.errors(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, reload]);
  const [state, setState] = useUrlFilter<{ status?: ObsIssueStatus | "all"; issue?: string; q?: string; service?: string; sort?: IssueSort }>("errors", {});
  const languages = useServiceLanguages(api, workspace);
  const status = state.status ?? "open";
  const search = state.q ?? "";
  const setSearch = (q: string) => setState({ ...state, q: q || undefined });
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const count = (s: ObsIssueStatus) => data.issues.filter((i) => (i.status ?? "open") === s).length;
  const needle = search.trim().toLowerCase();
  const shown = sortIssues(data.issues.filter((i) => (status === "all" || (i.status ?? "open") === status) && (!state.service || i.service === state.service)
    && (!needle || [issueTitle(i), i.service, i.operation, i.message].some((v) => v?.toLowerCase().includes(needle)))), state.sort);
  const services = issueServices(data.issues);
  const prefix = sharedPrefix(data.issues.map((i) => i.service));
  const now = Date.parse(data.generated_at) || Date.now();
  const sortHead = (key: IssueSort, label: string, num = false) => { const on = (state.sort ?? "count") === key;
    return <th className={num ? "num" : undefined} aria-sort={on ? "descending" : "none"}><button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={() => setState({ ...state, sort: key === "count" ? undefined : key })}>{label}<span className="obs-svc-arrow" aria-hidden="true">▼</span></button></th>; };
  // The services with the most errors among the rows below, each a line.
  const byService = issueServices(shown).slice(0, 8).map(([name]) => ({ name, points: sumSeries(shown.filter((i) => i.service === name).map((i) => ({ name: i.id, points: i.points }))) }));
  const opened = data.issues.find((i) => i.id === state.issue);
  const at = opened ? shown.findIndex((i) => i.id === opened.id) : -1;
  const openAt = (n: number) => { const next = shown[n]; if (next) setState({ ...state, issue: next.id }); };
  return <div className="obs-page">
    {(data.capped || data.covered_from) && <div className="notice">{cappedNote(data.capped, "Error tracking")} <CoverageChip coveredFrom={data.covered_from} /></div>}
    {Boolean(data.tracer_noise) && <p className="muted">{data.tracer_noise!.toLocaleString("en-GB")} errors from another tracer (such as dd-trace) failing to reach its own agent are not counted: they are the tracer's calls, not the application's.</p>}
    <div className="card-grid obs-stats">
      <Stat label="Issues" value={String(data.issues.length)} />
      <Stat label="Errors" value={data.total.toLocaleString("en-GB")} note="spans that ended in error"
        trend={sumSeries(data.issues.map((i) => ({ name: i.id, points: i.points })))} />
      <Stat label="Affected services" value={String(data.services)} />
      <Stat label="New issues" value={String(data.issues.filter((i) => isNewIssue(i, data.range, data.generated_at, data.covered_from)).length)} note="first seen in this range" />
    </div>
    {byService.some((line) => line.points.length > 1) && <TimeChart title="Errors over time" hint="per service, issues shown below" series={byService} rangeKey={data.range} format={(v) => Math.round(v).toLocaleString("en-GB")} integer totals />}
    <div className="card obs-loc-setup">
      <SetupPointer item="line-of-code" workspace={workspace} label="Set up line of code"><strong>Line of code</strong> <span className="muted">Open each error's frames at their file and line in git, at the commit that ran.</span></SetupPointer>
    </div>
    <div className="obs-section">
      <div className="obs-table-toolbar">
        <Segmented value={status} onChange={(s) => setState({ ...state, status: s })} label="Issue status"
          options={[["open", "Open", count("open")], ["ignored", "Ignored", count("ignored")], ["resolved", "Resolved", count("resolved")], ["all", "All", data.issues.length]]} />
        <label className="obs-toolbar-search"><span className="obs-sr">Filter issues</span><input type="search" value={search} placeholder="Filter issues" onChange={(e) => setSearch(e.target.value)} /></label>
        {services.length > 1 && <label className="obs-svc-env"><span className="obs-sr">Service</span><select value={state.service ?? ""} onChange={(e) => setState({ ...state, service: e.target.value || undefined })}>
          <option value="">All services</option>{services.map(([name, n]) => <option key={name} value={name}>service:{name} ({n})</option>)}</select></label>}
        <span className="obs-toolbar-meta">{shown.length} {shown.length === 1 ? "issue" : "issues"}</span>
      </div>
      {!shown.length ? <p className="muted obs-empty">{needle ? "No issue matches the filter." : "No issues with this status."}</p> : <Paged rows={shown} reset={`${status}|${state.service ?? ""}|${needle}|${state.sort ?? ""}|${range}`}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell obs-phone-cards-wrap"><table className="ui-analytics-table obs-table obs-issues obs-phone-cards" data-own-filter="">
        <thead><tr><th>Issue</th>{sortHead("count", "Count", true)}<ServiceHeader label="Service" prefix={prefix} />{sortHead("last", "Last seen")}{sortHead("first", "Age")}</tr></thead>
        <tbody>{page.map((issue) => <tr key={issue.id} aria-selected={issue.id === opened?.id} className={`obs-row-open obs-issue is-${issue.status ?? "open"}`} onClick={() => setState({ ...state, issue: issue.id })}>
          <td><span className={`obs-health-dot is-${issue.status === "resolved" ? "ok" : issue.status === "ignored" ? "idle" : "bad"}`} role="img" aria-label={STATUS_LABELS[issue.status ?? "open"]} />
            <strong className="obs-issue-title">{issueTitle(issue)}</strong>{isNewIssue(issue, data.range, data.generated_at, data.covered_from) && <span className="obs-issue-new">New</span>}
            <small className="muted obs-block"><code>{issue.operation}</code>{issue.http_status && issue.message ? ` · HTTP ${issue.http_status}` : ""}</small></td>
          <td data-label="Count" className="num"><span className="obs-count-trend"><Spark points={issue.points} /><strong>{issue.count.toLocaleString("en-GB")}</strong></span></td>
          <td data-label="Service"><span className="obs-issue-svc" title={issue.service}><LanguageMark language={languages.get(issue.service) ?? ""} size={14} />
            <EntityLink entity={{ kind: "service", name: issue.service }} className="obs-service-tag">{prefix && issue.service.startsWith(prefix) ? issue.service.slice(prefix.length) : issue.service}</EntityLink></span></td>
          <td data-label="Last seen" className="obs-nowrap" title={clock(issue.last_seen)}>{ago(issue.last_seen, now)}</td>
          <td data-label="Age" className="obs-nowrap muted" title={`First seen ${clock(issue.first_seen)}${issue.since_coverage ? " (the start of the range or of the stored data; it may be older)" : ""}`}>{issue.since_coverage ? "≥ " : ""}{shortSpan(now - (Date.parse(issue.first_seen) || now))}</td>
        </tr>)}</tbody>
      </table></div>{pager}</>}</Paged>}
    </div>
    {opened && <IssuePanel api={api} workspace={workspace} range={range} issue={opened} onClose={() => setState({ ...state, issue: undefined })} onTrace={onTrace}
      onChanged={() => setReload((v) => v + 1)} onInvestigate={onInvestigate}
      steps={at < 0 ? undefined : { onPrev: at > 0 ? () => openAt(at - 1) : undefined, onNext: at < shown.length - 1 ? () => openAt(at + 1) : undefined, position: `${at + 1} of ${shown.length}` }} />}
  </div>;
}

/** The issue's sample request, inline: where it failed, as flame graph, waterfall and span list. */
function SampleTrace({ api, workspace, traceId, onTrace }: { api: ObservabilityApi; workspace: ObsWorkspace; traceId: string; onTrace: (id: string) => void }) {
  // The same connected request the trace panel shows: the calls this request made in other services join in.
  const { data, error, wanted, joinedData, showJoined, joining, setAloneFor } = useConnectedTrace(api, workspace, traceId);
  if (error) return <p className="muted obs-empty">{error === "trace not found" ? "The sample request is past trace retention (15 days)." : error}</p>;
  // The previous issue's trace stays in data until this one answers; it is not this sample.
  if (!data || !data.spans.length || plainTraceId(data.trace_id) !== wanted || joining) return <Skeleton lines={6} />;
  return <>
    <p className="muted obs-sample-head">{clock(data.start)} · {ms(data.duration_ms)} · {data.spans.length} spans · <TraceLink id={plainTraceId(data.trace_id)} onTrace={onTrace} />
      {joinedData && <> · {showJoined ? joinedSummary(joinedData) : "this span only"} <button type="button" className="obs-link" onClick={() => setAloneFor(showJoined ? wanted : "")}>{showJoined ? "This span only" : "Connected request"}</button></>}</p>
    <TraceView key={data.trace_id} api={api} workspace={workspace} data={data} onTrace={onTrace} initialView="waterfall" />
  </>;
}

const BREAKDOWN_LABELS: Record<string, string> = { version: "Version", env: "Env", pod: "Pod", route: "Route" };

function IssuePanel({ api, workspace, range, issue, onClose, onTrace, onChanged, onInvestigate, steps }: {
  api: ObservabilityApi; workspace: ObsWorkspace; range: string; issue: ObsIssue & { status?: ObsIssueStatus }; onClose: () => void; onTrace: (id: string) => void; onChanged: () => void;
  onInvestigate?: (seed: ObservedIncident) => void; steps?: PanelSteps;
}) {
  const [reload, setReload] = useState(0);
  type IssueAnswer = { detail: ObsIssueDetail; state: { status: ObsIssueStatus; updated_by: string; updated_at: string }; can_edit: boolean };
  const deps = [api, workspace.cluster, workspace.project, range, issue.id, reload];
  // Two reads at once: the samples and stack answer in a second or two, while counting the
  // issue's spans over the range (timeline, breakdowns) can take Tempo ten seconds or more.
  const answer = usePageData<IssueAnswer>(() => api.issue(workspace.cluster, workspace.project, range, issue), deps);
  const summary = usePageData<IssueAnswer>(() => api.issue(workspace.cluster, workspace.project, range, issue, "summary"), deps);
  // Stepping to the next issue keeps the previous answer until the new one lands: show it loading, not the other issue's samples.
  const full = answer.data && answer.data.detail.issue.id === issue.id ? answer.data : null;
  const early = summary.data && summary.data.detail.issue.id === issue.id ? summary.data : null;
  // Until the count lands, the list's own count and timeline for this issue stand in.
  const data = full ?? (early ? { ...early, detail: { ...early.detail, issue: { ...early.detail.issue, count: issue.count, first_seen: issue.first_seen, last_seen: issue.last_seen,
    since_coverage: issue.since_coverage, points: issue.points } } } : null);
  const counting = !full;
  const error = full || early ? "" : answer.error && summary.error ? answer.error : "";
  // Read after the issue itself: these say what its errors have in common, and count more spans than it has.
  const settled = full ? issue.id : "";
  const beside = usePageData<{ id: string; traffic: ObsIssueTraffic | null }>(() => settled
    ? api.issueTraffic(workspace.cluster, workspace.project, range, issue).then((a) => ({ id: settled, traffic: a.traffic ?? null })) : Promise.resolve({ id: "", traffic: null }),
    [api, workspace.cluster, workspace.project, range, settled]);
  const traffic = beside.data?.id === issue.id ? beside.data.traffic : null;
  const releases = usePageData<ObsDeployments>(() => api.deployments(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const versions = releases.data?.versions ?? [];
  const release = full ? releaseBefore(issue.service, full.detail.issue.first_seen, full.detail.issue.since_coverage, versions) : null;
  const markers = versions.filter((v) => v.deployed && v.service === issue.service)
    .map((v) => ({ t: Math.floor(Date.parse(v.first_seen) / 1000), label: `Deployed ${v.version} · ${clock(v.first_seen)}`, faulty: v.version === release?.version.version }));
  const sourceRef = data?.detail.source;
  const stackSource = useMemo<StackSource | null>(() => sourceRef ? { ref: sourceRef, read: (f) => api.source(workspace.cluster, workspace.project, sourceRef, f) } : null,
    [api, workspace.cluster, workspace.project, sourceRef]);
  const [busy, setBusy] = useState(false);
  const seed: ObservedIncident = { service: issue.service, title: `${issue.service}: ${issue.message || (issue.http_status ? `${httpStatusLabel(issue.http_status)} on ${issue.operation}` : issue.operation || "Error")}`.slice(0, 255),
    detail: `${issue.count} span error\nOperasi: ${issue.operation}\nHTTP: ${issue.http_status || "N/A"}\nPesan: ${issue.message}`, issueType: "Errors" };
  const change = async (status: ObsIssueStatus) => {
    setBusy(true);
    try { await api.setIssueStatus(workspace.cluster, workspace.project, issue.id, status); setReload((v) => v + 1); onChanged(); } finally { setBusy(false); }
  };
  return <SidePanel label="Issue" onClose={onClose} steps={steps} header={<div className="obs-trace-head">
    <div className="obs-trace-crumbs"><span className="obs-chip is-bad">Error</span><strong>{issueTitle(issue)}</strong></div>
    <div className="obs-trace-meta"><span>{issue.service}</span><code>{issue.operation}</code>{issue.http_status && <span className="obs-status is-bad">{issue.http_status}</span>}</div>
  </div>} actions={<>
    {data?.can_edit && <label className="obs-pill-select"><span>Status</span><select aria-label="Issue status" value={data.state.status} disabled={busy} onChange={(e) => void change(e.target.value as ObsIssueStatus)}>
      {(["open", "ignored", "resolved"] as const).map((s) => <option key={s} value={s}>{STATUS_LABELS[s]}</option>)}</select></label>}
    {onInvestigate && <button type="button" className="btn btn-secondary" onClick={() => { onClose(); onInvestigate(seed); }}>Investigate</button>}
  </>}>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={8} /> : <div className="obs-page">
      <DiagnosisCard type={data.detail.exception_type || data.detail.log_exception || ""} message={data.detail.exception_message || issue.message} status={issue.http_status} />
      {full && <SpreadCard breakdowns={full.detail.breakdowns} counted={full.detail.counted} traffic={traffic} release={release} />}
      <section className="obs-section"><h3>Stack trace</h3>
        {data.detail.stacktrace || data.detail.exception_type ? <article className="card obs-span-event">
          <strong>{data.detail.exception_type}</strong>{data.detail.exception_message && <p>{data.detail.exception_message}</p>}
          {data.detail.stacktrace && <StackView text={data.detail.stacktrace} source={stackSource} />}
          {data.detail.sample_trace_id && <button type="button" className="obs-link" onClick={() => onTrace(data.detail.sample_trace_id)}>Open a sample trace</button>}
        </article> : data.detail.log_stack ? <article className="card obs-span-event">
          <strong>{data.detail.log_exception || "Error in the logs"}</strong>
          <p className="muted">Read from the pod's logs while a sample request failed. The service sends no exception on its spans, so this may come from another request at that moment.</p>
          <StackView text={data.detail.log_stack} source={stackSource} />
          {data.detail.log_trace_id && <button type="button" className="obs-link" onClick={() => onTrace(data.detail.log_trace_id!)}>Open the sample trace</button>}
        </article> : <p className="muted obs-empty">The sample traces recorded no exception, and their pods logged no error at that moment. The failing span below and its status message are what is known; an OpenTelemetry SDK in the app records exceptions with their stack.</p>}
      </section>
      <div className="card-grid obs-stats">
        <Stat label="Occurrences" value={data.detail.issue.count.toLocaleString("en-GB")} />
        <Stat label="First" value={data.detail.issue.first_seen ? clock(data.detail.issue.first_seen) : "-"} note={data.detail.issue.since_coverage ? "range start; may be older" : undefined} />
        <Stat label="Last" value={data.detail.issue.last_seen ? clock(data.detail.issue.last_seen) : "-"} />
        <Stat label="Status" value={STATUS_LABELS[data.state.status]} note={data.state.updated_by ? `by ${data.state.updated_by}` : undefined} state={data.state.status === "open" ? "bad" : undefined} />
      </div>
      {data.detail.covered_from && <p className="muted"><CoverageChip coveredFrom={data.detail.covered_from} /></p>}
      <TimeChart title="Occurrences" series={[{ name: "error", points: data.detail.issue.points }]} rangeKey={data.detail.range} format={(v) => String(Math.round(v))} integer markers={markers} />
      {counting ? <div className="obs-breakdowns">{Object.keys(BREAKDOWN_LABELS).map((key) => <section key={key} className="card obs-breakdown">
        <h4>{BREAKDOWN_LABELS[key]}</h4>{answer.error ? <p className="muted">-</p> : <Skeleton lines={3} />}</section>)}</div>
      : <SpreadBreakdowns breakdowns={data.detail.breakdowns} counted={data.detail.counted} traffic={traffic} />}
      {(data.detail.sample_trace_id || data.detail.samples[0]?.trace_id) && <section className="obs-section"><h3>Sample request</h3>
        <SampleTrace api={api} workspace={workspace} traceId={data.detail.sample_trace_id || data.detail.samples[0].trace_id} onTrace={onTrace} />
      </section>}
      <section className="obs-section"><h3>More samples</h3>
        {!data.detail.samples.length ? <p className="muted obs-empty">None.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Time</th><th>Resource</th><th className="num">Duration</th><th>Trace</th></tr></thead>
          <tbody>{data.detail.samples.slice(0, 10).map((t) => <tr key={t.trace_id}><td className="obs-nowrap">{clock(t.start)}</td><td><code>{t.root_name}</code></td>
            <td className="num">{ms(t.duration_ms)}</td><td><TraceLink id={t.trace_id} onTrace={onTrace} /></td></tr>)}</tbody>
        </table></div>}
      </section>
    </div>}
  </SidePanel>;
}
