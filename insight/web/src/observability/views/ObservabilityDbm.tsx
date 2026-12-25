import { useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsPlanNode, ObsQueryDetail, ObsQueryMatch, ObsQueryMetric, ObsQueryMetrics, ObsStatement, ObsWorkspace } from "../api/observability.ts";
import { rate } from "../domain/rate.ts";
import { EmptyState, Sparkline, Stat, TimeChart, fixed, ms, pct, usePageData, LoadError } from "./observabilityShared.tsx";
import { FacetPanel, QueryBar, SidePanel, type Facet } from "./observabilityKit.tsx";
import { formatQuery, matchesQuery, parseQuery } from "../domain/observabilityQuery.ts";
import { useUrlFilter } from "./observabilityUrl.ts";
import { formatSql } from "../domain/observabilitySql.ts";
import { DetectedCard } from "./ObservabilityDetected.tsx";
import { EntityLink, ObsNavContext } from "./observabilityEntity.tsx";
import { splitSqlComment, trendRatio, whySlow } from "../domain/dbmWhySlow.ts";
import { QueryLoad } from "./ObservabilityQueryLoad.tsx";
import { Paged } from "../components/Pager.tsx";

// Observability phase 10.6: Database Monitoring's query page — the
// normalized statement, its samples (duration, state, what it waited on),
// time spent per wait event and the latest explain plan.

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

function PlanNode({ node, depth = 0 }: { node: ObsPlanNode; depth?: number }) {
  const children = node.children ?? node.plans ?? [];
  const details = Object.entries(node.details ?? {});
  return <li className="obs-plan-node" style={{ marginLeft: depth ? 18 : 0 }}>
    <strong>{node.operation ?? "Operation"}</strong>
    {details.length > 0 && <span className="obs-plan-details">{details.map(([k, v]) => <span key={k}><span className="muted">{k}</span> <code>{typeof v === "string" ? v : JSON.stringify(v)}</code></span>)}</span>}
    {children.length > 0 && <ul>{children.map((c, i) => <PlanNode key={i} node={c} depth={depth + 1} />)}</ul>}
  </li>;
}

/** Reasons read from the charts, waits and plans already on this page. */
function WhySlowSection({ data }: { data: ObsQueryDetail }) {
  const reasons = whySlow(data);
  const [copied, setCopied] = useState("");
  const copy = async (text: string) => {
    try { await navigator.clipboard.writeText(text); setCopied(text); window.setTimeout(() => setCopied(""), 2000); } catch { setCopied(""); }
  };
  return <section className="obs-section"><h3>Why is it slow{reasons.length > 0 && <span className="obs-why-count">{reasons.length}</span>}</h3>
    {!reasons.length ? <p className="muted obs-empty">Nothing stands out in this range: latency is steady, the plan has not changed and no wait dominates.</p>
      : <ol className="obs-why-slow">{reasons.map((r) => <li key={r.kind} className={`obs-callout${r.severity === "warn" ? " is-warn" : ""}`}>
        <strong className="obs-why-title">{r.title}</strong>
        <p className="obs-why-detail">{r.detail}</p>
        {r.suggestion && <div className="obs-why-suggest"><code>{r.suggestion}</code>
          <button type="button" className="btn btn-secondary obs-btn-sm" onClick={() => void copy(r.suggestion!)}>{copied === r.suggestion ? "Copied" : "Copy"}</button></div>}
      </li>)}</ol>}
  </section>;
}

const cost = (v: number | null) => (v === null ? "-" : v.toLocaleString("en-GB", { maximumFractionDigits: 1 }));

/** The query's plans over 7 days: the current one, the shapes it had
 * before, and the current plan beside an older one with the cost change. */
function PlanSection({ data }: { data: ObsQueryDetail }) {
  const plans = data.plans ?? [];
  const [older, setOlder] = useState<string | null>(null);
  if (!data.plan) return <section className="obs-section"><h3>Explain plan</h3><p className="muted obs-empty">No explain plan for this query in the past 7 days. The agent takes plans through the <code>artemis.explain_statement</code> function, which must be installed in this query's database: the instance page's Setup check shows whether it is, with the script to run.</p></section>;
  const current = plans[0];
  const compared = plans.find((p) => p.signature === older && p !== current);
  const change = current?.cost && compared?.cost ? current.cost / compared.cost : null;
  return <section className="obs-section"><h3>Explain plan{plans.length > 1 ? ` · changed (${plans.length} plans in 7 days)` : ""}</h3>
    {plans.length > 1 && <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Plan</th><th>First seen</th><th>Last seen</th><th className="num">Times taken</th><th className="num">Estimated cost</th><th></th></tr></thead>
      <tbody>{plans.map((p, i) => <tr key={p.signature}>
        <td><code>{p.signature}</code>{i === 0 && <span className="obs-chip is-ok">current</span>}</td>
        <td className="obs-nowrap">{clock(p.first_seen)}</td><td className="obs-nowrap">{clock(p.last_seen)}</td>
        <td className="num">{p.count}</td><td className="num">{cost(p.cost)}</td>
        <td>{i > 0 && <button type="button" className="obs-link" aria-pressed={older === p.signature} onClick={() => setOlder(older === p.signature ? null : p.signature)}>{older === p.signature ? "Hide comparison" : "Compare with current"}</button>}</td>
      </tr>)}</tbody>
    </table></div>}
    {compared && current ? <>
      <p className={change !== null && change > 1.5 ? "obs-callout is-warn" : "muted"}>{change === null ? "Estimated costs are not available for both plans." : change > 1 ? `The current plan is estimated ${change.toFixed(1)}× as costly as plan ${compared.signature}.` : `The current plan is estimated ${(1 / change).toFixed(1)}× cheaper than plan ${compared.signature}.`}</p>
      <div className="obs-plan-compare">
        <div><h4>Current · {current.signature}</h4><ul className="obs-plan"><PlanNode node={current.plan} /></ul></div>
        <div><h4>Before · {compared.signature}</h4><ul className="obs-plan"><PlanNode node={compared.plan} /></ul></div>
      </div>
    </> : <><ul className="obs-plan"><PlanNode node={data.plan} /></ul>{data.plan_time && <small className="muted">Taken {clock(data.plan_time)}</small>}</>}
  </section>;
}

/** Datadog's per-query charts, from pg_stat_statements (MySQL: statement digests, SQL Server: query statistics). */
const QUERY_CHARTS: Array<[string, string, (v: number) => string]> = [
  ["calls_per_sec", "Calls/s", rate],
  ["mean_ms", "Average latency", (v) => ms(v)],
  ["time_ms_per_sec", "Time busy (ms/s)", rate],
  ["rows_per_call", "Rows per call", (v) => (v < 10 ? v.toFixed(2) : v.toFixed(1))],
  ["block_read_ms_per_sec", "Disk read time (ms/s)", rate],
];

export function QueryPanel({ api, workspace, range, statement, onClose }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; statement: ObsStatement; onClose: () => void }) {
  const { data, error } = usePageData<ObsQueryDetail>(() => api.dbQuery(workspace.cluster, workspace.project, range, statement.query_id), [api, workspace.cluster, workspace.project, range, statement.query_id]);
  const durations = (data?.samples ?? []).flatMap((s) => (s.duration_ms === null ? [] : [s.duration_ms])).sort((a, b) => a - b);
  const p = (q: number) => (durations.length ? durations[Math.min(durations.length - 1, Math.floor(q * durations.length))] : null);
  const totalWait = (data?.waits ?? []).reduce((sum, w) => sum + w.count, 0);
  const traced = (data?.samples ?? []).filter((s) => s.trace_id);
  return <SidePanel label="Query database" onClose={onClose} header={<div className="obs-trace-head">
    <div className="obs-trace-crumbs"><span className="obs-chip">{statement.database}</span><span className="muted">query</span><code>#{statement.query_id}</code></div>
  </div>}>
    <div className="obs-page">
      <article className="card obs-sql"><pre>{formatSql(data?.text || statement.text || `query ${statement.query_id}`)}</pre></article>
      <div className="card-grid obs-stats">
        <Stat label="Time share" value={pct(statement.time_share_pct)} />
        <Stat label="Average" value={ms(statement.mean_ms)} />
        <Stat label="Calls/s" value={rate(statement.calls_per_sec)} />
        <Stat label="Sample p50 / p95" value={`${ms(p(0.5))} / ${ms(p(0.95))}`} note={`${durations.length} samples`} />
      </div>
      {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : <>
        {(data.metrics?.length ?? 0) > 0 && <div className="obs-chart-grid">
          {QUERY_CHARTS.filter(([name]) => name !== "block_read_ms_per_sec" || data.metrics?.some((m) => m.name === name)).map(([name, title, format]) => <TimeChart key={name} title={title} series={(data.metrics ?? []).filter((m) => m.name === name).map((m) => ({ ...m, name: title }))} rangeKey={data.range} format={format} />)}
        </div>}
        <WhySlowSection data={data} />
        <section className="obs-section"><h3>Run by</h3>
          {traced.length > 0 && <p><strong>{traced.length}</strong> of these samples name the trace that ran them (sqlcommenter); open one from the Trace column below.</p>}
          {!data.services?.length && data.commented_service ? <p><EntityLink entity={{ kind: "service", name: data.commented_service }} /> <small className="muted">named in the query's sqlcommenter comment; no span carrying this statement was found in this range, so there is no span count.</small></p>
          : !data.services?.length ? <p className="muted obs-empty">No traced service sent this query in this range (up to the newest 7 days). Services are matched by the statement their spans carry, or by its operation and main table; a service without tracing cannot be named.</p> : <>
            <ol className="obs-toplist obs-toplist-wide">{data.services.map((s) => <li key={s.name}><span><EntityLink entity={{ kind: "service", name: s.name }} /></span>
              <span className="obs-toplist-bar"><span style={{ width: `${(100 * s.count) / Math.max(data.services![0].count, 1)}%` }} /></span><strong>{Math.round(s.count).toLocaleString("en-GB")} spans</strong></li>)}</ol>
            <small className="muted">Matched from traces by statement text, or by operation and main table, so a service running a similar query on the same table is counted too.</small>
          </>}
        </section>
        <PlanSection data={data} />
        <section className="obs-section"><h3>Wait events{data.wait_unit === "samples" && <small className="muted"> · times seen in samples (no wait time recorded)</small>}</h3>
          {!data.waits.length ? <p className="muted obs-empty">No waits recorded in this range.</p> : <ol className="obs-toplist obs-toplist-wide">{data.waits.map((w) => <li key={w.name}><span><code>{w.name}</code></span>
            <span className="obs-toplist-bar"><span style={{ width: `${(100 * w.count) / Math.max(totalWait, 1)}%` }} /></span><strong>{data.wait_unit === "samples" ? `${Math.round(w.count).toLocaleString("en-GB")}×` : ms(w.count)}</strong></li>)}</ol>}
        </section>
        <section className="obs-section"><h3>Samples ({data.samples.length})</h3>
          {!data.samples.length ? <p className="muted obs-empty">No samples in this range.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
            <thead><tr><th>Time</th><th>Database</th><th>User</th><th>State</th><th className="num">Duration</th><th>Waiting on</th>{traced.length > 0 && <th>Trace</th>}</tr></thead>
            <tbody>{data.samples.map((s, i) => <tr key={`${s.time}/${i}`}><td className="obs-nowrap">{clock(s.time)}</td><td>{s.database}</td><td>{s.user}</td>
              <td><span className={`obs-chip${s.state.startsWith("idle in transaction") ? " is-warn" : s.state === "active" ? " is-ok" : ""}`}>{s.state || "-"}</span></td><td className="num">{ms(s.duration_ms)}</td><td>{s.wait_event || "-"}</td>
              {traced.length > 0 && <td>{s.trace_id ? <EntityLink entity={{ kind: "trace", id: s.trace_id }} code>{s.trace_id.slice(0, 12)}…</EntityLink> : "-"}</td>}</tr>)}</tbody>
          </table></div>}
        </section>
      </>}
    </div>
  </SidePanel>;
}

// --- APM to DBM (phase 17.2) ---

/** The range a trace's query is looked up in: a day of Query Metrics. */
const MATCH_RANGE = "24h";

/** Under a database span: the normalized query it ran, opening the query
 * page. The hub reads the span itself; only its ids are sent. */
export function QueryMatchLink({ api, workspace, traceId, spanId }: { api: ObservabilityApi; workspace: ObsWorkspace; traceId: string; spanId: string }) {
  const { data, error } = usePageData<ObsQueryMatch>(() => api.dbQueryMatch(workspace.cluster, workspace.project, MATCH_RANGE, traceId, spanId), [api, workspace.cluster, workspace.project, traceId, spanId]);
  const [open, setOpen] = useState<ObsStatement | null>(null);
  if (error) return null;
  if (!data) return <small className="muted">Looking for this query in Database Monitoring…</small>;
  if (!data.queries.length && data.server) return <small className="muted">Ran on <strong>{data.server}</strong>, a server Database Monitoring does not watch. Add it there to see this query.</small>;
  if (!data.queries.length && data.monitored) return <small className="muted"><strong>{data.monitored}</strong> is monitored, but its agent has not sent this query in the last day.</small>;
  if (!data.queries.length) return <small className="muted">Not found in Database Monitoring over the last day: the database is not monitored, or the query ran too rarely to be kept.</small>;
  return <div className="obs-query-match">
    <small className="muted">{data.traced ? "Database Monitoring · seen by the database for this span" : data.exact ? "Database Monitoring" : `Database Monitoring, by operation and table (${data.queries.length} candidate${data.queries.length === 1 ? "" : "s"})`}{data.project && <> · monitored in project <strong>{data.project}</strong></>}</small>
    <ul>{data.queries.map((q) => <li key={`${q.instance}/${q.database}/${q.query_id}`}>
      <button type="button" className="obs-link obs-clip" title={q.text} onClick={() => setOpen(q)}><code>{q.text ? q.text.replace(/\s+/g, " ").trim() : `#${q.query_id}`}</code></button>
      <small className="muted">{q.instance} · {q.database} · {ms(q.mean_ms)} average · {rate(q.calls_per_sec)} calls/s</small>
    </li>)}</ul>
    {open && (data.project
      // Another project's query: its services and traces do not open from this one, so they are not links.
      ? <ObsNavContext.Provider value={null}><QueryPanel api={api} workspace={{ ...workspace, project: data.project }} range={MATCH_RANGE} statement={open} onClose={() => setOpen(null)} /></ObsNavContext.Provider>
      : <QueryPanel api={api} workspace={workspace} range={MATCH_RANGE} statement={open} onClose={() => setOpen(null)} />)}
  </div>;
}

// --- Query Metrics (phase 11.8) ---

// Datadog DBM's Query Metrics: every normalized query the workspace's
// databases ran, sorted by how long it kept them busy; a row opens the query
// panel above (samples, waits, explain plan).

type QuerySort = "time" | "mean" | "calls" | "rows" | "change";
const SORTS: Array<[QuerySort, string, (q: ObsQueryMetric) => number]> = [
  ["time", "Total time", (q) => q.time_ms_per_sec ?? -1], ["mean", "Average", (q) => q.mean_ms ?? -1],
  ["calls", "Calls/s", (q) => q.calls_per_sec ?? -1], ["rows", "Rows/call", (q) => q.rows_per_call ?? -1],
  ["change", "Change", (q) => trendRatio(q.trend) ?? 0],
];

/** Total time at the end of the range against its start: a query that grew
 * stands out before it tops the list. */
function ChangeCell({ points }: { points: ObsQueryMetric["trend"] }) {
  const r = trendRatio(points);
  if (r === null) return <td className="num muted">-</td>;
  const up = r >= 1.5, down = r <= 0.67;
  // 9.96 rounds to 10: one form for both ("10×", never "10.0×").
  const text = Math.round(r * 10) / 10 >= 10 ? `${Math.round(r)}×` : `${r.toFixed(1)}×`;
  return <td className="num" title={`Total time at the end of the range is ${text} the start`}>
    <span className={`obs-change${up ? " is-up" : down ? " is-down" : ""}`}>{up ? "↑ " : down ? "↓ " : ""}{text}</span></td>;
}

export function QueryMetricsTab({ api, workspace, range, tick }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }) {
  const { data, error } = usePageData<ObsQueryMetrics>(() => api.dbQueries(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  // The open query is in the address (instance/database/query id): a link opens it, Back closes it.
  const [state, setState] = useUrlFilter<{ search?: string; sort?: QuerySort; asc?: boolean; q?: string }>("db-queries", {});
  const keyOf = (q: ObsQueryMetric) => `${q.instance}/${q.database}/${q.query_id}`;
  const open = state.q ? data?.queries.find((q) => keyOf(q) === state.q) ?? null : null;
  const setOpen = (q: ObsQueryMetric | null) => setState({ ...state, q: q ? keyOf(q) : undefined }, { push: !!q });
  const search = state.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.queries.length) return <div className="obs-page"><EmptyState kind="not-collected" what="Query Metrics reads PostgreSQL, MySQL and SQL Server statement statistics from the database integration; add a database under Database first." />
    <DetectedCard api={api} workspace={workspace} range={range} tick={tick} kind="database" /></div>;
  const sort = state.sort ?? "time";
  const by = SORTS.find(([key]) => key === sort)![2];
  const rows = data.queries.filter((q) => matchesQuery({ database: q.database, instance: q.instance, text: q.text, query_id: q.query_id }, query)).sort((a, b) => (state.asc ? by(a) - by(b) : by(b) - by(a)));
  const facetOf = (key: "database" | "instance", label: string): Facet => {
    const m = new Map<string, number>();
    for (const q of data.queries) m.set(q[key], (m.get(q[key]) ?? 0) + 1);
    return { key, label, values: [...m.entries()].map(([value, count]) => ({ value, count })).sort((a, b) => b.count - a.count) };
  };
  const facets = [facetOf("database", "Database"), facetOf("instance", "Instance")];
  // A second click on the sorted column turns it to ascending (and back).
  const header = (key: QuerySort, label: string) => <th className="num" aria-sort={sort === key ? (state.asc ? "ascending" : "descending") : "none"}>
    <button type="button" className="obs-sort" aria-pressed={sort === key} title={sort === key ? (state.asc ? "Sorted lowest first; click for highest first" : "Sorted highest first; click for lowest first") : `Sort by ${label}`}
      onClick={() => setState({ ...state, sort: key === "time" ? undefined : key, asc: sort === key ? !state.asc || undefined : undefined })}>{label}{sort === key ? (state.asc ? " ↑" : " ↓") : ""}</button></th>;
  return <div className="obs-explorer">
    <FacetPanel facets={facets} query={query} onChange={(next) => setState({ ...state, search: formatQuery(next) || undefined })} />
    <div className="obs-explorer-main">
      <QueryBar value={search} onSubmit={(next) => setState({ ...state, search: next || undefined })} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. database:inventory_db UPDATE" />
      <QueryLoad queries={rows} rangeKey={data.range} onOpen={setOpen} />
      <p className="muted">{rows.length} of {data.queries.length} queries{data.truncated ? " (top 200 by time)" : ""}. Total time = milliseconds per second the database spent on the query.</p>
      <Paged rows={rows} reset={JSON.stringify(state)}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-query-metrics">
          <thead><tr><th>Query</th>{header("time", "Total time")}{header("mean", "Average")}{header("calls", "Calls/s")}{header("rows", "Rows/call")}{header("change", "Change")}</tr></thead>
          <tbody>{page.map((q) => {
            const shown = splitSqlComment(q.text || "");
            return <tr key={`${q.instance}/${q.database}/${q.query_id}`} className="obs-row-open" tabIndex={0} aria-label={`Open query ${shown.sql.slice(0, 80) || q.query_id}`}
              onClick={() => setOpen(q)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setOpen(q); } }}>
            <td className="obs-clip obs-clip-wide" title={q.text || q.query_id}><code>{shown.sql || `query #${q.query_id}`}</code><small className="muted obs-block">{shown.service ? `${shown.service} · ` : ""}{q.database} · {q.instance}</small></td>
            <td className="num"><span className="obs-trend-cell"><Sparkline points={q.trend} color="var(--purple-500)" />{q.time_ms_per_sec === null ? "-" : `${rate(q.time_ms_per_sec)} ms/s`}</span>{q.time_share_pct !== null && <small className="muted obs-block">{pct(q.time_share_pct)} of all</small>}</td>
            <td className="num">{q.mean_ms !== null && q.mean_ms < 1 ? `${q.mean_ms.toFixed(3)} ms` : ms(q.mean_ms)}</td>
            <td className="num">{rate(q.calls_per_sec)}</td>
            <td className="num">{fixed(q.rows_per_call, 1)}</td>
            <ChangeCell points={q.trend} />
          </tr>;
          })}</tbody>
        </table>
      </div>{pager}</>}</Paged>
    </div>
    {open && <QueryPanel api={api} workspace={workspace} range={range} statement={open} onClose={() => setOpen(null)} />}
  </div>;
}
