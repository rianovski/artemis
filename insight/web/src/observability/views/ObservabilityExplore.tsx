import { Fragment, useEffect, useId, useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type {
  ObservabilityApi,
  ObsMetricCatalog,
  ObsMetricInfo,
  ObsMetricLabels,
  ObsMetricQuery,
  ObsMetricResult,
  ObsWidget,
  ObsWorkspace,
} from "../api/observability.ts";
import { EmptyState, EmptyCard, TimeChart, usePageData, LoadError, Sparkline, sumSeries } from "./observabilityShared.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { SavedViewsBar } from "./ObservabilityInvestigate.tsx";
import { MetricMap, TagShare } from "./ObservabilityMetricMap.tsx";
import { FacetPanel, QueryBar, SidePanel, type Facet } from "./observabilityKit.tsx";
import { formatQuery, matchesQuery, parseQuery } from "../domain/observabilityQuery.ts";
import { EntityLink } from "./observabilityEntity.tsx";

// Observability phase 7: Metrics Explorer and the metric query builder shared
// with dashboard widgets. Log patterns/analytics and trace analytics moved
// into the explorers in phase 11.0; the Metrics Summary came in 11.6.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

/** Compact numbers for metric values of any unit. */
function compact(value: number | null | undefined): string {
  if (value === null || value === undefined) return "N/A";
  const abs = Math.abs(value);
  if (abs >= 1e9) return `${Number((value / 1e9).toFixed(2))}G`;
  if (abs >= 1e6) return `${Number((value / 1e6).toFixed(2))}M`;
  if (abs >= 1e3) return `${Number((value / 1e3).toFixed(1))}K`;
  if (abs >= 1 || abs === 0) return String(Number(value.toFixed(abs >= 100 ? 0 : abs >= 10 ? 1 : 2)));
  return value.toPrecision(3);
}

const AGGREGATIONS: ObsMetricQuery["aggregation"][] = ["avg", "sum", "min", "max", "count"];
const FUNCTIONS: Array<[ObsMetricQuery["function"], string]> = [["auto", "automatic"], ["none", "raw value"], ["rate", "rate/s"], ["p50", "p50"], ["p90", "p90"], ["p95", "p95"], ["p99", "p99"]];

export const EMPTY_QUERY: ObsMetricQuery = { metric: "", aggregation: "avg", function: "auto", group_by: [], filters: [] };

// --- Query builder (Explorer and dashboard widgets) ---

export function QueryBuilder({ api, workspace, value, onChange }: { api: ObservabilityApi; workspace: ObsWorkspace; value: ObsMetricQuery; onChange: (q: ObsMetricQuery) => void }) {
  const { data: catalog, error: catalogError } = usePageData<ObsMetricCatalog>(() => api.metricsCatalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project]);
  const id = useId();
  const [labels, setLabels] = useState<ObsMetricLabels | null>(null);
  const [labelError, setLabelError] = useState("");
  const [search, setSearch] = useState("");
  useEffect(() => {
    setLabels(null);
    setLabelError("");
    if (!value.metric) return;
    let alive = true;
    api.metricLabels(workspace.cluster, workspace.project, value.metric).then((l) => { if (alive) setLabels(l); }).catch(() => { if (alive) setLabelError("Label choices could not be loaded. Pick the metric again to retry."); });
    return () => { alive = false; };
  }, [api, workspace.cluster, workspace.project, value.metric]);
  const metrics = useMemo(() => {
    const needle = search.trim().toLowerCase();
    const list = catalog?.metrics ?? [];
    const result = (needle ? list.filter((m) => m.name.toLowerCase().includes(needle)) : list).slice(0, 300);
    const selected = list.find((m) => m.name === value.metric);
    return selected && !result.some((m) => m.name === selected.name) ? [selected, ...result] : result;
  }, [catalog, search, value.metric]);
  const kind = catalog?.metrics.find((m) => m.name === value.metric)?.kind;
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const pick = (name: string) => { onChange({ ...EMPTY_QUERY, metric: name }); setSearch(""); setOpen(false); };
  return <div className="obs-builder">
    {catalogError && <p className="notice error obs-builder-filters" role="alert">{catalogError}</p>}
    {labelError && <p className="notice error obs-builder-filters" role="alert">{labelError}</p>}
    <div className="obs-grow obs-metric-picker">
      <label htmlFor={`${id}-metric`}>Metric</label>
      <input id={`${id}-metric`} role="combobox" aria-expanded={open} aria-controls={`${id}-metrics`} aria-autocomplete="list" autoComplete="off" type="search"
        placeholder={!catalog ? "Loading metrics…" : value.metric ? "Change metric…" : `Search ${catalog.metrics.length.toLocaleString("en-GB")} metrics…`}
        value={search} onFocus={() => setOpen(true)} onBlur={() => window.setTimeout(() => setOpen(false), 150)}
        onChange={(e) => { setSearch(e.target.value); setActive(0); setOpen(true); }}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown") { e.preventDefault(); setOpen(true); setActive((i) => Math.min(i + 1, metrics.length - 1)); }
          else if (e.key === "ArrowUp") { e.preventDefault(); setActive((i) => Math.max(i - 1, 0)); }
          else if (e.key === "Enter" && open && metrics[active]) { e.preventDefault(); pick(metrics[active].name); }
          else if (e.key === "Escape") setOpen(false);
        }} />
      {value.metric && <p className="obs-metric-current"><code>{value.metric}</code>{kind && <span className="obs-chip">{kind}</span>}</p>}
      {open && catalog && <ul id={`${id}-metrics`} role="listbox" className="obs-metric-options">
        {metrics.slice(0, 100).map((m, index) => <li key={m.name} role="option" aria-selected={m.name === value.metric} className={index === active ? "is-active" : ""}
          onMouseDown={(e) => { e.preventDefault(); pick(m.name); }} onMouseEnter={() => setActive(index)}>
          <code>{m.name}</code><span className="muted">{m.kind}</span>
        </li>)}
        {!metrics.length && <li className="muted obs-metric-none">No matching metrics.</li>}
      </ul>}
    </div>
    <div className="obs-builder-side">
      <label><span>Aggregation</span>
        <select aria-label="Aggregation" value={value.aggregation} onChange={(e) => onChange({ ...value, aggregation: e.target.value as ObsMetricQuery["aggregation"] })} disabled={value.function.startsWith("p")}>
          {AGGREGATIONS.map((a) => <option key={a} value={a}>{a}</option>)}
        </select>
      </label>
      <label><span>Function</span>
        <select aria-label="Function" value={value.function} onChange={(e) => onChange({ ...value, function: e.target.value as ObsMetricQuery["function"] })}>
          {FUNCTIONS.filter(([f]) => !f.startsWith("p") || kind === "histogram").map(([f, label]) => <option key={f} value={f}>{label}</option>)}
        </select>
      </label>
      <label><span>Overlay</span>
        <select aria-label="Overlay" value={value.overlay ?? ""} onChange={(e) => onChange({ ...value, overlay: (e.target.value || undefined) as ObsMetricQuery["overlay"] })}>
          <option value="">None</option>
          <option value="anomaly">Anomaly band</option>
          <option value="forecast">Forecast</option>
        </select>
      </label>
      <fieldset className="obs-group-by">
        <legend>Group by <small className="muted">(max. 4)</small></legend>
        {!value.metric ? <small className="muted">Pick a metric first.</small> : !labels ? <small className="muted">Loading labels…</small> : !labels.labels.length ? <small className="muted">This metric has no labels.</small>
          : <div className="obs-chip-toggles">{labels.labels.map((l) => {
            const on = value.group_by.includes(l);
            return <button key={l} type="button" aria-pressed={on} className={on ? "active" : ""} disabled={!on && value.group_by.length >= 4}
              onClick={() => onChange({ ...value, group_by: on ? value.group_by.filter((x) => x !== l) : [...value.group_by, l] })}>{l}</button>;
          })}</div>}
      </fieldset>
    </div>
    <div className="obs-builder-filters">
      <span className="obs-builder-label">Filter{!value.filters.length && <small className="muted"> · none yet, every series in this workspace counts</small>}</span>
      {value.filters.map((f, index) => <div key={index} className="obs-filter-row">
        <select aria-label={`Label filter ${index + 1}`} value={f.label} onChange={(e) => onChange({ ...value, filters: value.filters.map((x, i) => (i === index ? { ...x, label: e.target.value, value: "" } : x)) })}>
          {(labels?.labels ?? []).map((l) => <option key={l} value={l}>{l}</option>)}
        </select>
        <select aria-label={`Operator filter ${index + 1}`} value={f.op} onChange={(e) => onChange({ ...value, filters: value.filters.map((x, i) => (i === index ? { ...x, op: e.target.value as typeof f.op } : x)) })}>
          {["=", "!=", "=~", "!~"].map((op) => <option key={op} value={op}>{op}</option>)}
        </select>
        <input aria-label={`Filter value ${index + 1}`} list={`${id}-values-${index}`} value={f.value} maxLength={200} onChange={(e) => onChange({ ...value, filters: value.filters.map((x, i) => (i === index ? { ...x, value: e.target.value } : x)) })} />
        <datalist id={`${id}-values-${index}`}>{(labels?.values[f.label] ?? []).map((v) => <option key={v} value={v} />)}</datalist>
        <button type="button" className="btn btn-secondary" onClick={() => onChange({ ...value, filters: value.filters.filter((_, i) => i !== index) })} aria-label="Remove filter">×</button>
      </div>)}
      {labels && labels.labels.length > 0 && value.filters.length < 10 &&
        <button type="button" className="btn btn-secondary" onClick={() => onChange({ ...value, filters: [...value.filters, { label: labels.labels[0], op: "=", value: "" }] })}>+ Filter</button>}
    </div>
  </div>;
}

/** A group named by one label that names an entity opens it (phase 13.7). */
const ENTITY_LABELS: Record<string, "service" | "node" | "namespace"> = { service_name: "service", service: "service", node: "node", k8s_node_name: "node", namespace: "namespace", k8s_namespace_name: "namespace" };
function GroupName({ query, name }: { query: ObsMetricQuery; name: string }) {
  const kind = query.group_by.length === 1 ? ENTITY_LABELS[query.group_by[0]] : undefined;
  if (!kind || !name) return <code>{name}</code>;
  return <EntityLink entity={{ kind, name }} code />;
}

export function MetricChart({ api, workspace, range, tick, widget }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; widget: ObsWidget }) {
  const spec = JSON.stringify(widget.query);
  const { data, error } = usePageData<ObsMetricResult | null>(
    () => (widget.query.metric ? api.metricQuery(workspace.cluster, workspace.project, range, widget.query) : Promise.resolve(null)),
    [api, workspace.cluster, workspace.project, range, tick, spec]);
  const title = widget.title || widget.query.metric || "Widget";
  if (!widget.query.metric) return <div className="obs-empty-state"><h4>No metric selected</h4><p>Search for a metric above, for example <code>container_memory_working_set_bytes</code> or <code>http_server_request_duration_seconds</code>.</p></div>;
  if (error) return <article className="card obs-chart"><h3>{title}</h3><p className="muted">The query could not run.</p></article>;
  if (!data) return <article className="card obs-chart"><h3>{title}</h3><Skeleton lines={3} /></article>;
  if (widget.type === "stat") {
    const values = data.current.flatMap((c) => c.value === null ? [] : [c.value]);
    const total = values.reduce((sum, value) => sum + value, 0);
    const trend = sumSeries(data.series).filter((p) => Number.isFinite(p.v));
    const levels = trend.map((p) => p.v);
    return <article className="card obs-chart obs-stat-widget">
      <div className="obs-chart-heading"><h3>{title}</h3></div>
      <div className="obs-stat-widget-now"><strong>{compact(values.length ? total : null)}</strong>
        {levels.length > 1 && <small className="muted">low {compact(Math.min(...levels))} · high {compact(Math.max(...levels))}</small>}</div>
      {levels.length > 1 && <Sparkline points={trend} label={title} />}
      <small className="muted obs-stat-widget-note" title={widget.query.metric}>{values.length > 1 ? `${values.length} groups added up · ` : ""}{widget.query.metric}</small>
    </article>;
  }
  if (widget.type === "table") {
    return <article className="card obs-chart"><div className="obs-chart-heading"><h3>{title}</h3></div>{!data.current.length ? <EmptyState kind="no-data" />
      : <div className="table-wrap"><table className="ui-analytics-table obs-table"><thead><tr><th>{widget.query.group_by.join(", ") || "Series"}</th><th className="num">Value</th></tr></thead>
        <tbody>{data.current.map((c) => <tr key={c.name}><td><GroupName query={widget.query} name={c.name} /></td><td className="num">{compact(c.value)}</td></tr>)}</tbody></table></div>}</article>;
  }
  if (widget.type === "toplist") {
    const max = Math.max(1e-9, ...data.current.map((c) => Math.abs(c.value ?? 0)));
    return <article className="card obs-chart"><div className="obs-chart-heading"><h3>{title}</h3></div>{!data.current.length && <EmptyState kind="no-data" />}<ol className="obs-toplist">{data.current.slice(0, 10).map((c) => <li key={c.name}>
      <span><GroupName query={widget.query} name={c.name} /></span><span className="obs-toplist-bar"><span style={{ width: `${(Math.abs(c.value ?? 0) / max) * 100}%` }} /></span><strong>{compact(c.value)}</strong>
    </li>)}</ol></article>;
  }
  const outside = (data.bands ?? []).reduce((sum, band) => sum + band.outside, 0);
  const hint = data.bands ? `${widget.query.metric} · ${outside ? `${outside} point${outside === 1 ? "" : "s"} outside the expected range` : "within the expected range"}`
    : data.forecast ? `${widget.query.metric} · dashed: linear trend` : title === widget.query.metric ? "" : widget.query.metric;
  return <TimeChart title={title} hint={hint} series={data.series} rangeKey={data.range} format={compact} bands={data.bands} forecast={data.forecast} />;
}

// --- Metrics Explorer ---

export function MetricsExplorerTab({ api, workspace, range, tick, seed, onSeedUsed }: TabProps & { seed?: string | null; onSeedUsed?: () => void }) {
  const [state, setState] = useUrlFilter<{ query: ObsMetricQuery; type: ObsWidget["type"] }>("metrics", { query: EMPTY_QUERY, type: "line" });
  // Opened from the Metrics Summary: start from that metric.
  useEffect(() => {
    if (seed) { setState({ query: { ...EMPTY_QUERY, metric: seed }, type: "line" }); onSeedUsed?.(); }
  }, [seed]);
  const query = { ...EMPTY_QUERY, ...state.query };
  const type = state.type;
  const setQuery = (next: ObsMetricQuery) => setState({ query: next, type });
  const setType = (next: ObsWidget["type"]) => setState({ query, type: next });
  return <div className="obs-page">
    <p className="muted">{workspace.cluster === "azure" ? "Pick any Azure Monitor metric of the resources checked under Setup › Azure; the resource filter is added automatically." : "Pick any metric the agent sends in this workspace; the workspace filter is added automatically."}</p>
    <SavedViewsBar api={api} workspace={workspace} page="metrics" state={{ query, type }} onApply={(v) => setState({ query: { ...EMPTY_QUERY, ...v.query }, type: v.type ?? "line" })} />
    <QueryBuilder api={api} workspace={workspace} value={query} onChange={setQuery} />
    <div className="obs-subtabs" role="tablist" aria-label="Display type">
      {(["line", "toplist", "stat"] as const).map((t) => <button key={t} type="button" role="tab" aria-selected={type === t} className={type === t ? "active" : ""} onClick={() => setType(t)}>{t === "line" ? "Graph" : t === "toplist" ? "Top list" : "Value"}</button>)}
    </div>
    {query.metric ? <MetricChart key={JSON.stringify(query)} api={api} workspace={workspace} range={range} tick={tick} widget={{ title: "", type, query }} />
      : <MetricSuggestions api={api} workspace={workspace} range={range} tick={tick} onPick={(metric) => setQuery({ ...query, metric })} onOpen={setQuery} />}
  </div>;
}

// Starter graphs for an empty explorer: what a reader usually opens first, each one click from the builder.
// The API prewarms the same four (artemis.ExplorerStarters in services/api/.../artemis/explorer.go): keep the two alike.
const STARTERS: Array<{ title: string; query: ObsMetricQuery }> = [
  { title: "CPU by namespace", query: { ...EMPTY_QUERY, metric: "container_cpu_usage_seconds_total", aggregation: "sum", function: "rate", group_by: ["namespace"] } },
  { title: "Memory by namespace", query: { ...EMPTY_QUERY, metric: "container_memory_working_set_bytes", aggregation: "sum", function: "none", group_by: ["namespace"] } },
  { title: "Requests by service", query: { ...EMPTY_QUERY, metric: "traces_span_metrics_calls_total", aggregation: "sum", function: "rate", group_by: ["service_name"] } },
  { title: "Network received by namespace", query: { ...EMPTY_QUERY, metric: "container_network_receive_bytes_total", aggregation: "sum", function: "rate", group_by: ["namespace"] } },
];

/** Histogram parts and runtime internals have the most series but are no place to start. */
const NOT_A_START = /(_bucket|_sum|_count)$|^(controller_runtime_|workqueue_|go_|process_|promhttp_|rest_client_|apiserver_|artemis_sensor_)/;

/** With no metric chosen: four ready graphs first, then the workspace's busiest useful metrics. */
function MetricSuggestions({ api, workspace, range, tick, onPick, onOpen }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; onPick: (metric: string) => void; onOpen: (query: ObsMetricQuery) => void }) {
  const { data } = usePageData<ObsMetricCatalog>(() => api.metricsCatalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project]);
  const top = (data?.metrics ?? []).filter((m) => !NOT_A_START.test(m.name)).sort((a, b) => (b.series ?? 0) - (a.series ?? 0)).slice(0, 10);
  const sent = new Set((data?.metrics ?? []).map((m) => m.name));
  const starters = data ? STARTERS.filter((g) => sent.has(g.query.metric)) : [];
  return <>
    {starters.length > 0 && <div className="obs-chart-grid obs-starters">{starters.map((g) => <div key={g.title} className="obs-starter">
      <MetricChart api={api} workspace={workspace} range={range} tick={tick} widget={{ title: g.title, type: "line", query: g.query }} />
      <button type="button" className="btn btn-secondary obs-starter-open" onClick={() => onOpen(g.query)}>Open in the builder</button>
    </div>)}</div>}
    <EmptyCard icon="chart" title={starters.length ? "Or start from another metric" : "Pick a metric to graph"}>
      <small className="muted obs-block">Search above, or pick one of the metrics with the most series in this workspace (histogram parts and runtime internals left out).</small>
      {top.length > 0 && <div className="obs-suggestions">{top.map((m) => <button key={m.name} type="button" className="obs-chip obs-suggestion" onClick={() => onPick(m.name)}>
        <code>{m.name}</code><span className="muted">{(m.series ?? 0).toLocaleString("en-GB")}</span></button>)}</div>}
    </EmptyCard>
  </>;
}

// --- Metrics Summary ---

// Phase 11.6: Datadog's Metrics Summary — every metric the workspace sends,
// with its type, where it comes from and how many series it has now; a
// metric opens its tags, and from there the explorer.

/** "12 s ago" from an ISO time; a metric with no sample in Prometheus' 5-minute lookback is older. */
function lastSeen(iso?: string | null): string {
  if (!iso) return "over 5 min ago";
  const seconds = Math.max(0, Math.round((Date.now() - new Date(iso).getTime()) / 1000));
  return seconds < 60 ? `${seconds} s ago` : `${Math.round(seconds / 60)} min ago`;
}

const SCOPE_LABELS: Record<string, string> = { apm: "APM (span metrics)", project: "Application", pod: "Pod", node: "Host" };

export function MetricsSummaryTab({ api, workspace, tick, onExplore }: Omit<TabProps, "range"> & { onExplore: (metric: string) => void }) {
  const { data, error } = usePageData<ObsMetricCatalog>(() => api.metricsCatalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  const [state, setState] = useUrlFilter<{ search?: string; sort?: "name" | "series" }>("metrics-summary", {});
  const [open, setOpen] = useState<ObsMetricInfo | null>(null);
  const search = state.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const sort = state.sort ?? "series";
  const rows = data.metrics.filter((m) => matchesQuery({ name: m.name, kind: m.kind, scope: m.scope }, query))
    .sort((a, b) => (sort === "series" ? (b.series ?? 0) - (a.series ?? 0) : 0) || a.name.localeCompare(b.name));
  const facetOf = (key: "kind" | "scope", labels?: Record<string, string>): Facet => {
    const m = new Map<string, number>();
    for (const metric of data.metrics) m.set(metric[key], (m.get(metric[key]) ?? 0) + 1);
    return { key, label: key === "kind" ? "Type" : "Source", labels, values: [...m.entries()].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count) };
  };
  const facets = [facetOf("kind"), facetOf("scope", SCOPE_LABELS)];
  const most = Math.max(1, ...rows.map((m) => m.series ?? 0));
  return <div className="obs-explorer">
    <FacetPanel facets={facets} query={query} onChange={(next) => setState({ ...state, search: formatQuery(next) || undefined })} />
    <div className="obs-explorer-main">
      <QueryBar value={search} onSubmit={(next) => setState({ ...state, search: next || undefined })} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. http_server kind:histogram -scope:node" />
      <MetricMap metrics={rows} labels={SCOPE_LABELS} onOpen={setOpen} />
      <p className="muted">{rows.length.toLocaleString("en-GB")} of {data.metrics.length.toLocaleString("en-GB")} metrics. Series = how many tag combinations are active now.</p>
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr>
            <th><button type="button" className="obs-sort" aria-pressed={sort === "name"} onClick={() => setState({ ...state, sort: "name" })}>Metric</button></th>
            <th>Type</th><th>Source</th>
            <th className="num"><button type="button" className="obs-sort" aria-pressed={sort === "series"} onClick={() => setState({ ...state, sort: undefined })}>Series</button></th>
            <th className="num">Last seen</th>
          </tr></thead>
          <tbody>{rows.map((m) => <tr key={m.name} className="obs-row-open" onClick={() => setOpen(m)}>
            <td className="obs-clip" title={m.name}><code>{m.name}</code></td>
            <td><span className={`obs-chip obs-kind is-${m.kind}`}>{m.kind}</span></td><td>{SCOPE_LABELS[m.scope] ?? m.scope}</td>
            <td className="num"><span className="obs-bar" aria-hidden="true"><span style={{ width: `${((m.series ?? 0) / most) * 100}%` }} /></span>{(m.series ?? 0).toLocaleString("en-GB")}</td>
            <td className="num obs-nowrap" title={m.last_seen ? new Date(m.last_seen).toLocaleString("en-GB") : undefined}>{lastSeen(m.last_seen)}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>
    {open && <MetricPanel api={api} workspace={workspace} metric={open} onClose={() => setOpen(null)} onExplore={() => onExplore(open.name)} />}
  </div>;
}

function MetricPanel({ api, workspace, metric, onClose, onExplore }: { api: ObservabilityApi; workspace: ObsWorkspace; metric: ObsMetricInfo; onClose: () => void; onExplore: () => void }) {
  const { data, error } = usePageData<ObsMetricLabels>(() => api.metricLabels(workspace.cluster, workspace.project, metric.name), [api, workspace.cluster, workspace.project, metric.name]);
  return <SidePanel label={`Metric ${metric.name}`} wide={false} onClose={onClose}
    header={<div><small className="muted">{metric.kind} · {SCOPE_LABELS[metric.scope] ?? metric.scope} · {(metric.series ?? 0).toLocaleString("en-GB")} series · last seen {lastSeen(metric.last_seen)}</small><h3 className="obs-panel-title"><code>{metric.name}</code></h3></div>}
    actions={<button type="button" className="btn btn-primary" onClick={onExplore}>Open in Explorer</button>}>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={5} /> : <div className="obs-page">
      <TagShare data={data} series={metric.series ?? 0} histogram={metric.kind === "histogram"} />
      <h4 className="obs-subhead">Tag ({data.labels.length})</h4>
      {!data.labels.length ? <p className="muted">This metric has no tags besides the workspace filter.</p> : <dl className="obs-kv">
        {data.labels.map((label) => <Fragment key={label}><dt><code>{label}</code></dt><dd className="obs-break">{(data.values[label] ?? []).slice(0, 12).join(", ") || "-"}{(data.values[label]?.length ?? 0) > 12 ? ` (+${data.values[label].length - 12})` : ""}</dd></Fragment>)}
      </dl>}
    </div>}
  </SidePanel>;
}
