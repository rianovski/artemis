import { Fragment, useEffect, useMemo, useState, type FormEvent, type JSX } from "react";
import { explainAnomaly, explainEvent } from "../domain/observabilityExplain.ts";
import { ExplainCard } from "./observabilityErrorParts.tsx";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { TeamDto } from "../api/roster.ts";
import type {
  ObservabilityApi,
  ObsCatalog,
  ObsCatalogEntry,
  ObsEvent,
  ObsEvents,
  ObsSeries,
  ObsInventoryProject,
  ObsKubernetes,
  ObsRightsize,
  ObsAnomaly,
  ObsWatchdog,
  ObsWorkspace,
} from "../api/observability.ts";
import { Bar, BarChart, CartesianGrid, Legend, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { EmptyState, NodeRequested, NodeRole, Stat, bytes, millicores, ms, pct, rps, usePageData, LoadError } from "./observabilityShared.tsx";
import { formatQuery, matchesQuery, parseQuery, rangeBounds, rangeText, spansDays } from "../domain/observabilityQuery.ts";
import { FacetPanel, QueryBar, SidePanel, type Facet } from "./observabilityKit.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { EntityLink } from "./observabilityEntity.tsx";
import { containerProblems } from "../domain/containerIssues.ts";
import { failureSuperseded, jobFailures } from "../domain/k8sPods.ts";
import { Paged } from "../components/Pager.tsx";

// Observability phase 6: Kubernetes explorer, event stream, Watchdog and the
// service catalog.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const clock = (iso: string | null) => (iso ? new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" }) : "-");

// --- Kubernetes ---

const ADVICE_LABELS: Record<string, string> = { over: "oversized", under: "undersized", missing: "not set" };
const adviceClass = (advice: string) => (advice === "under" ? " is-bad" : advice === "missing" ? " is-warn" : "");

function Advice({ value }: { value: string }) {
  return value ? <span className={`obs-chip${adviceClass(value)}`}>{ADVICE_LABELS[value] ?? value}</span> : <span className="muted">ok</span>;
}

function suggested(row: ObsRightsize, kind: "cpu" | "memory"): string {
  const peak = kind === "cpu" ? row.cpu_peak : row.memory_peak_bytes;
  if (peak === null) return "-";
  const value = peak * 1.2;
  return kind === "cpu" ? millicores(Math.max(value, 0.01)) : bytes(Math.max(value, 16 << 20));
}

/** The first rows of a long list, with a button for the rest. */
function useClipped<T>(rows: T[], limit = 10): { shown: T[]; toggle: JSX.Element | null } {
  const [all, setAll] = useState(false);
  if (rows.length <= limit) return { shown: rows, toggle: null };
  return {
    shown: all ? rows : rows.slice(0, limit),
    toggle: <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all (${rows.length})`}</button>,
  };
}

export function KubernetesTab({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsKubernetes>(() => api.kubernetes(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [onlyAdvice, setOnlyAdvice] = useState(true);
  // Degraded first: the rows worth reading lead a long list.
  const controllers = useMemo(() => [...(data?.controllers ?? [])].sort((a, b) => Number(a.ready >= a.desired) - Number(b.ready >= b.desired)), [data]);
  const clippedControllers = useClipped(controllers);
  const clippedPvcs = useClipped(data?.pvcs ?? []);
  const sizingRows = onlyAdvice ? (data?.rightsizing ?? []).filter((r) => r.cpu_advice || r.memory_advice) : data?.rightsizing ?? [];
  const clippedSizing = useClipped(sizingRows, 15);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const degraded = data.controllers.filter((c) => c.ready < c.desired).length;
  const failedJobs = jobFailures(data.jobs);
  const problems = containerProblems(data.issues);
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Containers with problems" value={String(problems.length)} note={`${data.crash_looping} CrashLoop · ${data.oom_killed} OOMKilled`} state={data.crash_looping || data.oom_killed ? "bad" : problems.length ? "warn" : undefined} />
      <Stat label="StatefulSets/DaemonSets short" value={String(degraded)} note={`of ${data.controllers.length}`} state={degraded ? "warn" : undefined} />
      <Stat label="Failed jobs" value={String(failedJobs.open)} note={`of ${data.jobs.length} jobs${failedJobs.superseded ? ` · ${failedJobs.superseded} since run fine` : ""}`} state={failedJobs.open ? "warn" : undefined} />
      <Stat label="Needs rightsizing" value={String(data.rightsizing.filter((r) => r.cpu_advice || r.memory_advice).length)} note={rightsizingNote(data.rightsizing)} />
    </div>

    {problems.length > 0 && <div className="obs-section">
      <div className="aira-analytics-section-heading"><div><h3>Containers with problems</h3><p className="muted">Waiting (e.g. CrashLoopBackOff) or last terminated for a reason other than completion, in {rangeText(data.range)}. One row per container.</p></div></div>
      <div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table obs-problem-table">
          <thead><tr><th>Pod / Namespace</th><th>Container</th><th>Status</th><th>Last exit</th></tr></thead>
          <tbody>{problems.map((p) => <tr key={`${p.namespace}/${p.pod}/${p.container}`}>
            <td className="obs-pod-cell"><span className="obs-pod-name"><span className={`obs-health-dot is-${p.reason === "OOMKilled" || p.reason === "CrashLoopBackOff" ? "bad" : "warn"}`} aria-hidden="true" /><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></span>
              <small className="muted obs-block obs-pod-ns"><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></small></td>
            <td className="obs-nowrap" title={p.container}>{p.container}{p.init && <span className="obs-chip obs-gap">init</span>}</td>
            <td><span className={`obs-chip${p.reason === "OOMKilled" || p.reason === "CrashLoopBackOff" ? " is-bad" : " is-warn"}`}>{p.reason}</span>
              {p.also.length > 0 && <small className="muted obs-block">also {p.also.join(", ")}</small>}</td>
            <td className="obs-nowrap">{p.lastExit ? <>{p.lastExit.reason}{p.lastExit.code !== null && <span className="muted"> · code {p.lastExit.code}</span>}<small className="muted obs-block">{clock(p.lastExit.at)}</small></> : <span className="muted">-</span>}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>}

    <div className="obs-section">
      <div className="aira-analytics-section-heading"><div><h3>Node</h3><p className="muted">Nodes this workspace's pods run on; "requested" = the CPU/memory requests of the workspace's pods on that node.</p></div></div>
      <div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table">
          <thead><tr><th>Node</th><th>Status</th><th>Role</th><th>Version</th><th className="num">CPU requested</th><th className="num">Memory requested</th><th className="num">Pod</th></tr></thead>
          <tbody>{data.nodes.map((n) => <tr key={n.node}>
            <td><EntityLink entity={{ kind: "node", name: n.node }} /><small className="muted obs-block">{n.os}</small></td>
            <td><span className={`obs-chip${n.ready ? "" : " is-bad"}`}>{n.ready ? "Ready" : "NotReady"}</span>
              {n.pressure.map((p) => <span key={p} className="obs-chip is-warn obs-gap">{p}</span>)}
              {n.unschedulable && <span className="obs-chip is-warn obs-gap">cordoned</span>}</td>
            <td><NodeRole roles={n.roles} node={n.node} /></td>
            <td>{n.kubelet || "-"}</td>
            <td className="num"><NodeRequested used={n.cpu_requested} total={n.cpu_allocatable} format={(v) => (v === null ? "-" : v.toFixed(2))} /></td>
            <td className="num"><NodeRequested used={n.memory_requested_bytes} total={n.memory_allocatable_bytes} format={bytes} /></td>
            <td className="num">{n.pods}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>

      <div className="obs-section">
        <div className="aira-analytics-section-heading"><div><h3>StatefulSet & DaemonSet</h3><p className="muted">Those short of replicas first.</p></div></div>
        {!data.controllers.length ? <p className="muted obs-empty">None.</p> : <><div className="table-wrap aira-analytics-table-shell">
          <table className="aira-analytics-table obs-table">
            <thead><tr><th>Type</th><th>Namespace</th><th>Name</th><th className="num">Ready</th></tr></thead>
            <tbody>{clippedControllers.shown.map((c) => <tr key={`${c.kind}/${c.namespace}/${c.name}`}>
              <td>{c.kind}</td><td><EntityLink entity={{ kind: "namespace", name: c.namespace }} /></td><td><EntityLink entity={{ kind: "workload", namespace: c.namespace, name: c.name }} /></td>
              <td className={`num${c.ready < c.desired ? " is-bad" : ""}`}>{c.ready}/{c.desired}</td>
            </tr>)}</tbody>
          </table>
        </div>{clippedControllers.toggle}</>}
      </div>
      <div className="obs-section">
        <div className="aira-analytics-section-heading"><div><h3>PersistentVolumeClaim</h3><p className="muted">Requested size; the agent does not send disk usage yet.</p></div></div>
        {!data.pvcs.length ? <p className="muted obs-empty">None.</p> : <><div className="table-wrap aira-analytics-table-shell">
          <table className="aira-analytics-table obs-table">
            <thead><tr><th>Namespace</th><th>Name</th><th>Storage class</th><th>Phase</th><th className="num">Size</th></tr></thead>
            <tbody>{clippedPvcs.shown.map((p) => <tr key={`${p.namespace}/${p.name}`}>
              <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td><td className="obs-break">{p.name}</td><td>{p.storage_class || "-"}</td>
              <td><span className={`obs-chip${p.phase && p.phase !== "Bound" ? " is-warn" : ""}`}>{p.phase || "-"}</span></td>
              <td className="num">{bytes(p.requested_bytes)}</td>
            </tr>)}</tbody>
          </table>
        </div>{clippedPvcs.toggle}</>}
      </div>

    <div className="obs-columns">
      <div className="obs-section">
        <div className="aira-analytics-section-heading"><div><h3>CronJob</h3></div></div>
        {!data.cronjobs.length ? <p className="muted obs-empty">None.</p> : <div className="table-wrap aira-analytics-table-shell">
          <table className="aira-analytics-table obs-table">
            <thead><tr><th>Name</th><th>Schedule</th><th>Last success</th><th>Next</th></tr></thead>
            <tbody>{data.cronjobs.map((c) => <tr key={`${c.namespace}/${c.name}`}>
              <td><EntityLink entity={{ kind: "workload", namespace: c.namespace, name: c.name }} /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: c.namespace }} />{c.suspended ? " · suspended" : ""}</small></td>
              <td><code>{c.schedule}</code></td>
              <td className={`obs-nowrap${c.last_schedule && c.last_successful && c.last_successful < c.last_schedule ? " is-bad" : ""}`}>{clock(c.last_successful)}</td>
              <td className="obs-nowrap">{clock(c.next_schedule)}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </div>
      <div className="obs-section">
        <div className="aira-analytics-section-heading"><div><h3>Job</h3></div></div>
        {!data.jobs.length ? <p className="muted obs-empty">None.</p> : <div className="table-wrap aira-analytics-table-shell">
          <table className="aira-analytics-table obs-table">
            <thead><tr><th>Name</th><th>Started</th><th>Finished</th><th>Result</th></tr></thead>
            <tbody>{data.jobs.map((j) => <tr key={`${j.namespace}/${j.name}`}>
              <td className="obs-break">{j.name}<small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: j.namespace }} />{j.owner ? <> · <EntityLink entity={{ kind: "workload", namespace: j.namespace, name: j.owner }} /></> : ""}</small></td>
              <td className="obs-nowrap">{clock(j.started)}</td>
              <td className="obs-nowrap">{clock(j.completed)}</td>
              <td>{(() => { const settled = failureSuperseded(j, data.jobs); return <span className={`obs-chip${j.failed && !settled ? " is-bad" : ""}`} title={settled ? "A later run of this CronJob succeeded" : undefined}>{j.failed ? `${j.failed} failed${settled ? " · later run fine" : ""}` : j.active ? "running" : `${j.succeeded} succeeded`}</span>; })()}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </div>
    </div>

    <div className="obs-section">
      <div className="aira-analytics-section-heading">
        <div><h3>Rightsizing</h3><p className="muted">Request/limit against peak usage in {rangeText(data.range)}. Suggestion = peak + 20%.</p></div>
        <label className="obs-check"><input type="checkbox" checked={onlyAdvice} onChange={(e) => setOnlyAdvice(e.target.checked)} /> Only those to change</label>
      </div>
      <div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table">
          <thead><tr><th>Container</th><th className="num">CPU request / limit</th><th className="num">Peak CPU</th><th>CPU</th><th className="num">Suggestion</th><th className="num">Memory request / limit</th><th className="num">Peak memory</th><th>Memory</th><th className="num">Suggestion</th></tr></thead>
          <tbody>{clippedSizing.shown.map((r) => <tr key={`${r.namespace}/${r.pod}/${r.container}`}>
            <td><code>{r.container}</code><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: r.namespace }} /> / <EntityLink entity={{ kind: "pod", namespace: r.namespace, name: r.pod }} code /></small></td>
            <td className="num">{millicores(r.cpu_request)} / {millicores(r.cpu_limit)}</td>
            <td className="num">{millicores(r.cpu_peak)}</td>
            <td><Advice value={r.cpu_advice} /></td>
            <td className="num">{r.cpu_advice ? suggested(r, "cpu") : "-"}</td>
            <td className="num">{bytes(r.memory_request_bytes)} / {bytes(r.memory_limit_bytes)}</td>
            <td className="num">{bytes(r.memory_peak_bytes)}</td>
            <td><Advice value={r.memory_advice} /></td>
            <td className="num">{r.memory_advice ? suggested(r, "memory") : "-"}</td>
          </tr>)}</tbody>
        </table>
      </div>
      {clippedSizing.toggle}
    </div>
  </div>;
}

// --- Event stream ---

// Phase 11.5: Datadog's Event Explorer. The server sends the range's events
// whole (at most 300), so facets, search and the count chart work on the page:
// the search syntax is the explorers' (`kind:restart -namespace:kube-system oom`).

const KIND_LABELS: Record<string, string> = { deploy: "Deploy", restart: "Restart", terminated: "Container terminated", synthetic_down: "Uptime Checks failed", synthetic_up: "Uptime Checks recovered", anomaly: "Anomaly Radar", k8s: "Kubernetes" };
const SEVERITY_LABELS: Record<string, string> = { bad: "Critical", warn: "Warning", info: "Info", ok: "Recovered" };

const KIND_COLORS: Record<string, string> = { deploy: "var(--blue-500)", restart: "var(--amber-500)", terminated: "var(--red-500)", synthetic_down: "var(--red-400)", synthetic_up: "var(--green-500)", anomaly: "var(--purple-500)", k8s: "var(--neutral-500)" };

const eventFields = (e: ObsEvent): Record<string, string> => ({ kind: e.kind, severity: e.severity, namespace: e.namespace ?? "", service: e.service, pod: e.pod ?? "", title: e.title, detail: e.detail });

function eventFacets(events: ObsEvent[]): Facet[] {
  const count = (key: keyof ObsEvent) => {
    const m = new Map<string, number>();
    for (const e of events) { const v = String(e[key] ?? ""); if (v) m.set(v, (m.get(v) ?? 0) + 1); }
    return [...m.entries()].map(([value, n]) => ({ value, count: n })).sort((a, b) => b.count - a.count);
  };
  return [{ key: "kind", label: "Type", values: count("kind"), labels: KIND_LABELS }, { key: "severity", label: "Severity", values: count("severity"), labels: SEVERITY_LABELS },
    { key: "namespace", label: "Namespace", values: count("namespace") }, { key: "service", label: "Service", values: count("service") }];
}

/** Event counts as stacked bars per slice of the range, coloured by kind (Datadog's event timeline). */
function EventBars({ series, range, hint }: { series: ObsSeries[]; range: string; hint: string }) {
  const rows = useMemo(() => {
    const byTime = new Map<number, Record<string, number>>();
    for (const line of series) for (const p of line.points) {
      const row = byTime.get(p.t) ?? { t: p.t };
      row[line.name] = p.v;
      byTime.set(p.t, row);
    }
    return [...byTime.values()].sort((a, b) => a.t - b.t);
  }, [series]);
  const long = spansDays(range);
  const label = (t: number) => {
    const date = new Date(t * 1000);
    const time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
    return long ? `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time;
  };
  const colorOf = (name: string) => KIND_COLORS[Object.keys(KIND_LABELS).find((k) => KIND_LABELS[k] === name) ?? name] ?? "var(--neutral-400)";
  return <article className="card obs-chart">
    <div className="obs-chart-heading"><h3>Event</h3><small className="muted">{hint}</small></div>
    {!rows.length ? <EmptyState kind="no-data" /> : <ResponsiveContainer width="100%" height={150}>
      <BarChart data={rows} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
        <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="color-mix(in srgb, var(--blue-600) 13%, transparent)" />
        <XAxis dataKey="t" tickFormatter={label} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} minTickGap={36} />
        <YAxis width={32} allowDecimals={false} domain={[0, (max: number) => Math.max(1, max)]} axisLine={false} tickLine={false} tick={{ fill: "var(--text-muted)", fontSize: 11 }} />
        <Tooltip labelFormatter={(value) => label(Number(value))} />
        <Legend wrapperStyle={{ fontSize: 11 }} />
        {series.map((line) => <Bar key={line.name} dataKey={line.name} stackId="kind" fill={colorOf(line.name)} isAnimationActive={false} />)}
      </BarChart>
    </ResponsiveContainer>}
  </article>;
}

/** Events per kind per slice of the range, for the chart above the list. */
function eventSeries(events: ObsEvent[], range: string): ObsSeries[] {
  const bounds = rangeBounds(range);
  if (!bounds || !events.length) return [];
  const slices = 40, size = Math.max(1, (bounds.to - bounds.from) / slices);
  const byKind = new Map<string, number[]>();
  for (const e of events) {
    const at = Math.floor((new Date(e.time).getTime() / 1000 - bounds.from) / size);
    if (at < 0 || at >= slices) continue;
    const label = KIND_LABELS[e.kind] ?? e.kind;
    const counts = byKind.get(label) ?? new Array<number>(slices).fill(0);
    counts[at] += 1;
    byKind.set(label, counts);
  }
  return [...byKind.entries()].map(([name, counts]) => ({ name, points: counts.map((v, k) => ({ t: Math.round(bounds.from + k * size), v })) }));
}

export function EventsTab({ api, workspace, range, tick, onOpen }: TabProps & { onOpen?: (service: string) => void }) {
  const { data, error } = usePageData<ObsEvents>(() => api.events(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [state, setState] = useUrlFilter<{ search?: string }>("events", {});
  const [open, setOpen] = useState<ObsEvent | null>(null);
  const search = state.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  const setSearch = (next: string) => setState({ search: next || undefined });
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  const shown = data.events.filter((e) => matchesQuery(eventFields(e), query));
  const facets = eventFacets(data.events);
  return <div className="obs-explorer">
    <FacetPanel facets={facets} query={query} onChange={(next) => setSearch(formatQuery(next))} />
    <div className="obs-explorer-main">
      <QueryBar value={search} onSubmit={setSearch} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. kind:k8s -namespace:kube-system BackOff" />
      <EventBars series={eventSeries(shown, data.range)} range={data.range} hint={`${shown.length} of ${data.events.length} events`} />
      {!shown.length ? <p className="muted obs-empty">{data.events.length ? "No events match the search." : "No events in this range."}</p> : <Paged rows={shown} reset={search}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table obs-events">
          <thead><tr><th>Time</th><th>Type</th><th>Event</th><th>Namespace / service</th></tr></thead>
          <tbody>{page.map((e, index) => <tr key={index} className={`obs-row-open obs-event-row is-${e.severity}`} onClick={() => setOpen(e)}>
            <td className="obs-nowrap">{clock(e.time)}</td>
            <td><span className={`obs-chip${e.severity === "bad" ? " is-bad" : e.severity === "warn" ? " is-warn" : ""}`}>{KIND_LABELS[e.kind] ?? e.kind}</span></td>
            <td><strong>{e.title}</strong><small className="muted obs-block">{e.detail}</small></td>
            <td>{e.service ? <EntityLink entity={{ kind: "service", name: e.service }} /> : e.namespace ? <EntityLink entity={{ kind: "namespace", name: e.namespace }} /> : "-"}{e.service && e.namespace && <small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: e.namespace }} /></small>}</td>
          </tr>)}</tbody>
        </table>
      </div>{pager}</>}</Paged>}
      <p className="muted">Sources: new versions (traces), restarts and terminated containers, Kubernetes events, synthetics and Anomaly Radar. Up to the 300 latest events.</p>
    </div>
    {open && <SidePanel label={`Event ${open.title}`} wide={false} onClose={() => setOpen(null)} header={<div><small className="muted">{KIND_LABELS[open.kind] ?? open.kind} · {SEVERITY_LABELS[open.severity] ?? open.severity}</small><h3 className="obs-panel-title">{open.title}</h3></div>}>
      <div className="obs-page">
        <dl className="obs-kv">
          <dt>Time</dt><dd>{new Date(open.time).toLocaleString("en-GB")}</dd>
          <dt>Details</dt><dd>{open.detail || "-"}</dd>
          {open.namespace && <><dt>Namespace</dt><dd><EntityLink entity={{ kind: "namespace", name: open.namespace }} /></dd></>}
          {open.pod && <><dt>Pod</dt><dd><EntityLink entity={{ kind: "pod", namespace: open.namespace ?? "", name: open.pod }} code /></dd></>}
          {open.service && <><dt>Service</dt><dd><EntityLink entity={{ kind: "service", name: open.service }} /></dd></>}
        </dl>
        <ExplainCard x={explainEvent(open)} />
        <div className="button-row">
          <button type="button" className="btn btn-secondary" onClick={() => { setSearch(formatQuery({ terms: [{ key: "kind", value: open.kind, negate: false }], text: "" })); setOpen(null); }}>Similar events</button>
          {open.service && onOpen && <button type="button" className="btn btn-secondary" onClick={() => onOpen(open.service)}>Open service</button>}
        </div>
      </div>
    </SidePanel>}
  </div>;
}

// --- Watchdog ---

const SIGNAL_LABELS: Record<string, string> = { requests: "Requests/s", errors: "Error rate", latency: "Latency p95" };

function signalValue(signal: string, value: number | null): string {
  if (value === null) return "-";
  if (signal === "errors") return pct(value);
  if (signal === "latency") return ms(value);
  return rps(value);
}

/** The "close to flagging" list starts here (the server's watchZ). */
const WATCH_Z = 1.5;

type AnomalySeed = {service: string; title: string; detail: string; issueType?: string};

const anomalySeed = (a: ObsWatchdog["anomalies"][number]): AnomalySeed => ({service: a.service, title: `${a.service}: anomaly ${SIGNAL_LABELS[a.signal] ?? a.signal}`,
  detail: `Signal: ${SIGNAL_LABELS[a.signal] ?? a.signal}\nNow: ${signalValue(a.signal, a.current)}\n24h baseline: ${signalValue(a.signal, a.baseline)}\nChange: ${a.change_pct.toFixed(1)}%\nScore: ${a.z.toFixed(1)} sigma`,
  issueType: a.signal === "errors" ? "Errors" : "Performance"});

export function WatchdogTab({ api, workspace, tick, onIncident, onInvestigate }: TabProps & { onIncident?: (seed: AnomalySeed) => void; onInvestigate?: (seed: AnomalySeed) => void }) {
  const { data, error } = usePageData<ObsWatchdog>(() => api.watchdog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const watch = data.watch ?? [];
  const furthest = [...data.anomalies, ...watch].reduce<ObsAnomaly | null>((top, a) => (!top || Math.abs(a.z) > Math.abs(top.z) ? a : top), null);
  return <div className="obs-page">
    <p className="muted">Anomaly Radar compares each service's requests, error rate and p95 latency (last 5 minutes) with its own 24-hour pattern. Flagged: more than 3 standard deviations away and a change above 20%.</p>
    <div className="card-grid obs-stats">
      <Stat label="Anomalies" value={String(data.anomalies.length)} note={data.anomalies.length ? `${new Set(data.anomalies.map((a) => a.service)).size} services` : "none flagged"} state={data.anomalies.length ? "warn" : undefined} />
      <Stat label="Signals checked" value={String(data.checked)} note="requests, error rate and p95 per service" />
      <Stat label="Close to flagging" value={String(watch.length)} note={`at ${WATCH_Z}σ or more, not flagged yet`} />
      <Stat label="Furthest from usual" value={furthest ? `${Math.abs(furthest.z).toFixed(1)}σ` : "-"} note={furthest ? `${furthest.service} · ${SIGNAL_LABELS[furthest.signal] ?? furthest.signal}` : undefined}
        state={furthest && Math.abs(furthest.z) >= 3 ? "warn" : undefined} />
    </div>
    {!data.anomalies.length ? <div className="card obs-all-clear"><span className="obs-all-clear-mark" aria-hidden="true"><Icon name="check" /></span>
      <div><strong>Nothing unusual right now</strong><small className="muted obs-block">{data.checked} signals sit within their usual 24-hour pattern.</small></div></div> : <div className="table-wrap aira-analytics-table-shell">
      <table className="aira-analytics-table obs-table">
        <thead><tr><th>Service</th><th>Signal</th><th className="num">Now</th><th className="num">Usual (24h)</th><th className="num">Last week</th><th className="num">Change</th><th className="num">Score</th>{(onIncident || onInvestigate) && <th>Actions</th>}</tr></thead>
        <tbody>{data.anomalies.map((a) => <Fragment key={`${a.service}/${a.signal}`}><tr className={`obs-event-row is-${a.z >= 5 ? "bad" : "warn"}`}>
          <td><EntityLink entity={{ kind: "service", name: a.service }} className="obs-service-tag" /></td>
          <td>{SIGNAL_LABELS[a.signal] ?? a.signal}</td>
          <td className="num">{signalValue(a.signal, a.current)}</td>
          <td className="num">{signalValue(a.signal, a.baseline)}</td>
          <td className="num">{signalValue(a.signal, a.last_week)}</td>
          <td className={`num${(a.signal === "requests" ? a.change_pct < 0 : a.change_pct > 0) ? " is-bad" : ""}`}>{a.change_pct > 0 ? "+" : ""}{Math.round(a.change_pct)}%</td>
          <td className="num">{a.z.toFixed(1)}σ</td>
          {(onIncident || onInvestigate) && <td><div className="obs-row-actions">
            {onInvestigate && <button type="button" className="btn btn-secondary" onClick={() => onInvestigate(anomalySeed(a))}>Investigate</button>}
            {onIncident && <button type="button" className="btn btn-secondary" onClick={() => onIncident(anomalySeed(a))}>Create incident</button>}
          </div></td>}
        </tr>
        <tr className="obs-explain-row"><td colSpan={(onIncident || onInvestigate) ? 8 : 7}><ExplainCard x={explainAnomaly(a)} compact /></td></tr></Fragment>)}</tbody>
      </table>
    </div>}
    {watch.length > 0 && <section className="obs-section">
      <div className="aira-analytics-section-heading"><div><h3>Close to flagging</h3><p className="muted">Furthest from their usual pattern without crossing 3σ and a 20% change. The bar fills toward the 3σ line.</p></div></div>
      <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
        <thead><tr><th>Service</th><th>Signal</th><th className="num">Now</th><th className="num">Usual (24h)</th><th className="num">Change</th><th className="num">Score</th><th aria-hidden="true" /></tr></thead>
        <tbody>{watch.map((a) => <tr key={`${a.service}/${a.signal}`}>
          <td><EntityLink entity={{ kind: "service", name: a.service }} className="obs-service-tag" /></td>
          <td>{SIGNAL_LABELS[a.signal] ?? a.signal}</td>
          <td className="num">{signalValue(a.signal, a.current)}</td>
          <td className="num">{signalValue(a.signal, a.baseline)}</td>
          <td className="num">{a.change_pct > 0 ? "+" : ""}{Math.round(a.change_pct)}%</td>
          <td className="num">{a.z.toFixed(1)}σ</td>
          <td className="obs-row-bar"><span className="obs-toplist-bar"><span style={{ width: `${Math.min(100, (Math.abs(a.z) / 3) * 100)}%` }} /></span></td>
        </tr>)}</tbody>
      </table></div>
    </section>}
  </div>;
}

// --- Service catalog ---

const EMPTY_ENTRY: ObsCatalogEntry = { service: "", team_id: "", dependency_project_id: "", dependency_project_name: "", tier: "", repository_url: "", runbook_url: "", description: "" };

function CatalogForm({ api, workspace, entry, tiers, teams, onSaved, onCancel, showToast }: {
  api: ObservabilityApi; workspace: ObsWorkspace; entry: ObsCatalogEntry; tiers: string[]; teams: ReadonlyArray<TeamDto>;
  onSaved: (catalog: ObsCatalog) => void; onCancel: () => void; showToast: (message: string) => void;
}) {
  const [form, setForm] = useState<ObsCatalogEntry>(entry);
  const [projects, setProjects] = useState<ObsInventoryProject[]>([]);
  const [busy, setBusy] = useState(false);
  useEffect(() => { api.inventoryProjects().then(setProjects).catch(() => setProjects([])); }, [api]);
  async function save(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    try {
      onSaved(await api.saveCatalog(workspace.cluster, workspace.project, form));
      showToast("Catalog saved");
    } catch (err) {
      showToast((err as Error).message);
    } finally {
      setBusy(false);
    }
  }
  return <form className="obs-catalog-form" onSubmit={save}>
    <strong className="obs-catalog-title">{form.service}</strong>
    <label><span>Owning team</span>
      <select value={form.team_id} onChange={(e) => setForm({ ...form, team_id: e.target.value })}>
        <option value="">-</option>
        {teams.map((t) => <option key={t.id} value={t.id}>{t.name}</option>)}
      </select>
    </label>
    <label><span>Project (Dependency Map)</span>
      <select value={form.dependency_project_id} onChange={(e) => {
        const project = projects.find((p) => p.id === e.target.value);
        setForm({ ...form, dependency_project_id: e.target.value, dependency_project_name: project ? project.product_name || project.name : "" });
      }}>
        <option value="">-</option>
        {form.dependency_project_id && !projects.some((p) => p.id === form.dependency_project_id) && <option value={form.dependency_project_id}>{form.dependency_project_name || form.dependency_project_id}</option>}
        {projects.map((p) => <option key={p.id} value={p.id}>{p.product_name || p.name}</option>)}
      </select>
    </label>
    <label><span>Tier</span>
      <select value={form.tier} onChange={(e) => setForm({ ...form, tier: e.target.value })}>
        <option value="">-</option>
        {tiers.map((t) => <option key={t} value={t}>{t}</option>)}
      </select>
    </label>
    <label className="obs-wide"><span>Repository</span><input type="url" value={form.repository_url} placeholder="https://…" onChange={(e) => setForm({ ...form, repository_url: e.target.value })} /></label>
    <label className="obs-wide"><span>Runbook</span><input type="url" value={form.runbook_url} placeholder="https://…" onChange={(e) => setForm({ ...form, runbook_url: e.target.value })} /></label>
    <label className="obs-wide"><span>Description</span><textarea maxLength={1000} rows={2} value={form.description} onChange={(e) => setForm({ ...form, description: e.target.value })} /></label>
    <div className="button-row obs-wide">
      <button className="btn btn-primary" type="submit" disabled={busy}>Save</button>
      <button className="btn btn-secondary" type="button" disabled={busy} onClick={onCancel}>Cancel</button>
    </div>
  </form>;
}

export function CatalogTab({ api, workspace, tick, teams, showToast, onOpen }: TabProps & { teams: ReadonlyArray<TeamDto>; showToast: (message: string) => void; onOpen: (name: string) => void }) {
  const { data, error } = usePageData<ObsCatalog>(() => api.catalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick]);
  const [saved, setSaved] = useState<ObsCatalog | null>(null);
  const [editing, setEditing] = useState<ObsCatalogEntry | null>(null);
  const teamName = useMemo(() => new Map(teams.map((t) => [t.id, t.name])), [teams]);
  const catalog = saved ?? data;
  if (error) return <LoadError message={error} />;
  if (!catalog) return <Skeleton lines={6} />;
  const owned = catalog.services.filter((s) => s.team_id).length;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Services" value={String(catalog.services.length)} note="every kind seen in the last hour" title="Applications, gateways, databases and jobs that answered in the last hour: the Service Directory's All view. The Directory's default view shows applications only." />
      <Stat label="Has an owner" value={`${owned}/${catalog.services.length}`} state={owned < catalog.services.length ? "warn" : undefined} />
    </div>
    {editing && <CatalogForm api={api} workspace={workspace} entry={editing} tiers={catalog.tiers} teams={teams} showToast={showToast}
      onSaved={(next) => { setSaved(next); setEditing(null); }} onCancel={() => setEditing(null)} />}
    <div className="table-wrap aira-analytics-table-shell">
      <table className="aira-analytics-table obs-table">
        <thead><tr><th>Service</th><th>Tier</th><th>Owner</th><th>On call today</th><th>Project</th><th>Link</th><th className="num">Req/s</th><th className="num">Error</th><th className="num">p95</th>{catalog.can_edit && <th />}</tr></thead>
        <tbody>{catalog.services.map((s) => <tr key={s.service}>
          <td><button type="button" className="obs-link" onClick={() => onOpen(s.service)}>{s.service}</button>{s.description && <small className="muted obs-block">{s.description}</small>}</td>
          <td>{s.tier ? <span className={`obs-chip${s.tier === "tier-1" ? " is-warn" : ""}`}>{s.tier}</span> : "-"}</td>
          <td>{s.team_id ? teamName.get(s.team_id) ?? s.team_id : <span className="muted">not set</span>}</td>
          <td>{s.on_call && s.on_call !== "-" ? s.on_call : "-"}</td>
          <td>{s.dependency_project_name || "-"}</td>
          <td className="obs-nowrap">{s.repository_url && <a href={s.repository_url} target="_blank" rel="noreferrer">repo</a>}{s.repository_url && s.runbook_url && " · "}{s.runbook_url && <a href={s.runbook_url} target="_blank" rel="noreferrer">runbook</a>}{!s.repository_url && !s.runbook_url && "-"}</td>
          <td className="num">{rps(s.rps)}</td>
          <td className="num">{pct(s.error_pct)}</td>
          <td className="num">{ms(s.p95_ms)}</td>
          {catalog.can_edit && <td className="num"><button type="button" className="btn btn-secondary" onClick={() => setEditing({ ...EMPTY_ENTRY, ...s })}>Edit</button></td>}
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">Owner and on-call come from Artemis Insight teams and today's StandbyHub schedule. Administrators and leaders can edit the catalog.</p>
  </div>;
}

/** "of 83 containers · 80 without requests or limits · 3 over" — what the advice is, not only how much. */
function rightsizingNote(rows: { cpu_advice: string; memory_advice: string }[]): string {
  const count = (kind: string) => rows.filter((r) => r.cpu_advice === kind || r.memory_advice === kind).length;
  const parts = [`of ${rows.length} containers`];
  const missing = count("missing"), over = count("over"), under = count("under");
  if (missing) parts.push(`${missing} without requests or limits`);
  if (over) parts.push(`${over} over-sized`);
  if (under) parts.push(`${under} under-sized`);
  return parts.join(" · ");
}
