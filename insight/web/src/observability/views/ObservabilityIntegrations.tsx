import { useState, type ReactNode } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { CloudDatabases } from "./ObservabilityAzure.tsx";
import type {
  ObservabilityApi,
  ObsDatabases,
  ObsKafkaGroup,
  ObsQueues,
  ObsRabbitQueue,
  ObsStatement,
  ObsProbe,
  ObsSynthetics,
  ObsWorkspace,
} from "../api/observability.ts";
import { QueryPanel } from "./ObservabilityDbm.tsx";
import { DatabaseInstanceView } from "./ObservabilityDbmInstance.tsx";
import { SidePanel } from "./observabilityKit.tsx";
import { EmptyState, Sparkline, Stat, TimeChart, bytes, errorState, fixed, ms, pct, rps, seriesOf, usePageData, LoadError } from "./observabilityShared.tsx";
import { coverageText, rangeText } from "../domain/observabilityQuery.ts";
import { DetectedCard } from "./ObservabilityDetected.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { queueOutlook, type QueueOutlook } from "../domain/queueOutlook.ts";
import { busiestStatements, databaseFindings, isParked, kafkaState, queueFindings, rabbitState, sortKafka, sortRabbit, type IntegrationFinding } from "../domain/observabilityIntegrations.ts";
import { CheckTypeIcon, EngineLogo } from "./dataBrand.tsx";
import { blankCheck, checkOutages, durationStats, failureLines, probePoints, recentOutages, uptimeSegments, uptimeSummary, probeRowKey, siteSummary, sourceLabel } from "../domain/observabilitySynthetics.ts";
import { CheckDialog, ManageChecks } from "./ObservabilitySyntheticsManage.tsx";
import { DatabaseDialog, ManageDatabases } from "./ObservabilityDatabasesManage.tsx";
import type { ObsSyntheticCheck } from "../api/observability.ts";
import { rate } from "../domain/rate.ts";
import { Paged } from "../components/Pager.tsx";


// Observability phase 2: synthetics, database and queue tabs.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const count = (value: number | null | undefined) => (value === null || value === undefined ? "-" : Math.round(value).toLocaleString("en-GB"));

/** What the numbers mean, worst first; nothing when all is well. */
function Attention({ findings }: { findings: IntegrationFinding[] }) {
  if (!findings.length) return null;
  return <div className="obs-section">
    <div className="ui-analytics-section-heading"><div><h3>What needs attention</h3><p className="muted">{findings.length} finding{findings.length === 1 ? "" : "s"}, from the numbers below.</p></div></div>
    <ul className="obs-finding-list">{findings.map((f, i) => <li key={i} className={`is-${f.severity}`}>
      <div className="obs-finding-head"><span className={`obs-chip is-${f.severity}`}>{f.severity === "bad" ? "problem" : f.severity === "warn" ? "warning" : "advice"}</span><strong>{f.title}</strong></div>
      <p>{f.evidence}</p>
      <ol className="obs-steps">{f.steps.map((s) => <li key={s}>{s}</li>)}</ol>
    </li>)}</ul>
  </div>;
}

function duration(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined) return "-";
  // A transaction of 115 ms was "0 s".
  if (seconds < 1) return `${Math.max(0, Math.round(seconds * 1000))} ms`;
  if (seconds < 10) return `${seconds.toFixed(1)} s`;
  if (seconds < 60) return `${Math.round(seconds)} s`;
  if (seconds < 3600) return `${Math.round(seconds / 60)} min`;
  return `${(seconds / 3600).toFixed(1)} h`;
}

function PageError({ error }: { error: string }) {
  return <LoadError message={error} />;
}

/** Message counts on an axis: whole numbers, one decimal between them. */
const messages = (value: number) => (Number.isInteger(value) || value >= 100 ? Math.round(value).toLocaleString("en-GB") : value.toFixed(1));

// --- Synthetics ---

const MODULE_LABELS: Record<string, string> = { http_2xx: "HTTP", http_body_ok: "HTTP + body", tcp_connect: "TCP", tls_connect: "TLS", icmp: "Ping", dns: "DNS",
  // Gatus endpoint types (lowercased by the hub's scrape).
  http: "HTTP", tcp: "TCP", tls: "TLS", ssh: "SSH", grpc: "gRPC", websocket: "WebSocket", starttls: "STARTTLS" };

/** The admin actions above the list: New check and Manage. */
function CheckActions({ onNew, onManage }: { onNew: () => void; onManage: () => void }) {
  return <div className="button-row obs-check-actions">
    <button type="button" className="btn btn-primary" onClick={onNew}>New check</button>
    <button type="button" className="btn btn-secondary" onClick={onManage}>Manage checks</button>
  </div>;
}

/** Datadog's uptime bar: one segment per slice of the range, red where a check
 * failed; each segment names its time span and worst result on hover. */
function UptimeBar({ points }: { points?: Array<{ t: number; v: number }> }) {
  const segments = uptimeSegments(points ?? []);
  if (!segments.length) return <span className="obs-uptime is-empty" aria-hidden="true" />;
  const at = (t: number) => new Date(t * 1000).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
  return <span className="obs-uptime" role="img" aria-label={uptimeSummary(segments)}>{segments.map((s) =>
    <span key={s.from} className={`is-${s.state}`} title={`${at(s.from)}${s.to !== s.from ? ` – ${at(s.to)}` : ""} · ${s.state === "ok" ? "all passed" : `lowest ${Math.round(s.worst)}%`}`} />)}</span>;
}

type CheckState = "down" | "flaky" | "up" | "cert" | "nodata";
const CHECK_STATES: ReadonlyArray<readonly [CheckState, string, string]> = [["down", "Down", "bad"], ["flaky", "Below 99%", "warn"], ["up", "Up", "ok"], ["cert", "Certificate < 30 days", "warn"], ["nodata", "No data", "idle"]];
function checkIs(p: ObsProbe, state: CheckState): boolean {
  if (state === "down") return p.up === false;
  if (state === "up") return p.up === true;
  if (state === "nodata") return p.up === null;
  if (state === "flaky") return p.uptime_pct !== null && p.uptime_pct < 99;
  return p.cert_expires_in_days !== null && p.cert_expires_in_days < 30;
}
const checkRank = (p: ObsProbe) => (p.up === false ? 0 : p.uptime_pct !== null && p.uptime_pct < 99 ? 1 : p.up === null ? 3 : 2);

const when = (t: number) => new Date(t * 1000).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
const lasted = (seconds: number) => (seconds < 120 ? `${Math.round(seconds)}s` : seconds < 7200 ? `${Math.round(seconds / 60)} min` : `${(seconds / 3600).toFixed(1)} h`);

/** One check opened from the list: its sites, why it fails, its duration and
 * the stretches it failed in this range (Datadog's uptime test page). */
function CheckPanel({ probe, data, onClose }: { probe: ObsProbe; data: ObsSynthetics; onClose: () => void }) {
  const { success, duration, runs } = probePoints(probe, data.success, data.duration);
  const span = runs === null ? coverageText(data.range, success[0]?.t) : `over its last ${runs} runs`;
  const outages = checkOutages(success, probe.up);
  const stats = durationStats(duration);
  const why = failureLines(probe.failing);
  const now = Date.parse(data.generated_at) / 1000 || Date.now() / 1000;
  const downFor = outages.reduce((sum, o) => sum + Math.max(0, (o.end ?? now) - o.start), 0);
  return <SidePanel label="Uptime check" onClose={onClose} header={<div><small className="muted">Uptime Checks · {sourceLabel(probe)}{probe.group ? ` · ${probe.group}` : ""}</small><h3 className="obs-panel-title">{probe.name}</h3></div>}>
    <div className="obs-page">
      <p className="obs-web-agent-row"><CheckTypeIcon module={probe.module} />{MODULE_LABELS[probe.module] ?? probe.module} <code className="obs-clip">{probe.target}</code></p>
      <div className="card-grid obs-stats">
        <Stat label="Status" value={probe.up === null ? "No data" : probe.up ? "Up" : "Down"} state={probe.up === false ? "bad" : undefined} note={siteSummary(probe) || undefined} />
        <Stat label="Uptime" value={pct(probe.uptime_pct)} note={span} state={probe.uptime_pct !== null && probe.uptime_pct < 99 ? "warn" : undefined} />
        <Stat label="Duration p95" value={ms(stats.p95)} note={stats.p50 !== null ? `p50 ${ms(stats.p50)} · max ${ms(stats.max)}` : undefined} />
        <Stat label="Failed stretches" value={String(outages.length)} note={outages.length ? `about ${lasted(downFor)} in all` : undefined} state={outages.length ? "warn" : undefined} />
      </div>
      {why.length > 0 && <div className="obs-callout is-bad">{why.map((line) => <span key={line} className="obs-block">{line}</span>)}</div>}
      {probe.locations.length > 0 && <section className="obs-section"><h3>Sites</h3>
        <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Site</th><th>Status</th><th className="num">Duration</th></tr></thead>
          <tbody>{probe.locations.map((l) => <tr key={l.location}><td>{l.location.toUpperCase()}</td><td><span className={`obs-chip ${l.up ? "is-ok" : "is-bad"}`}>{l.up ? "Up" : "Down"}</span></td><td className="num">{ms(l.duration_ms)}</td></tr>)}</tbody>
        </table></div>
      </section>}
      <div className="obs-chart-grid">
        <TimeChart title="Duration" series={duration.length ? [{ name: probe.name, points: duration }] : []} rangeKey={data.range} format={(v) => ms(v)}
          markers={outages.map((o) => ({ t: o.start, faulty: true, label: `${o.end === null ? "Failing since" : "Down from"} ${when(o.start)}` }))} />
        <TimeChart title="Success" hint="% of sites passing" series={success.length ? [{ name: probe.name, points: success }] : []} rangeKey={data.range} format={(v) => `${Math.round(v)}%`}
          markers={outages.map((o) => ({ t: o.start, faulty: true, label: `${o.end === null ? "Failing since" : "Down from"} ${when(o.start)}${o.end !== null ? `, ${lasted(o.end - o.start)}` : ""}` }))} />
      </div>
      <section className="obs-section"><h3>Failed stretches</h3>
        {!outages.length ? <p className="muted obs-empty">{success.length ? `It passed every time ${span}.` : "No result to read yet."}</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>From</th><th>Recovered</th><th className="num">Lasted</th><th className="num">Lowest success</th></tr></thead>
          <tbody>{outages.map((o) => <tr key={o.start}><td className="obs-nowrap">{when(o.start)}</td>
            <td className="obs-nowrap">{o.end === null ? <span className="obs-chip is-bad">still failing</span> : when(o.end)}</td>
            <td className="num">{o.end === null ? "-" : lasted(o.end - o.start)}</td><td className="num">{Math.round(o.lowest)}%{o.lowest > 0 ? " (some sites)" : ""}</td></tr>)}</tbody>
        </table></div>}
        <small className="muted">{runs === null ? "Read from the success chart, so a stretch is accurate to one chart point." : `Read from the ${runs} runs the connected Gatus keeps, so older failures are not shown.`}</small>
      </section>
      {probe.conditions?.length ? <section className="obs-section"><h3>Conditions</h3><ul>{probe.conditions.map((c) => <li key={c}><code>{c}</code></li>)}</ul></section> : null}
    </div>
  </SidePanel>;
}

/** Every check's failed stretches in one log, still failing first: what an
 * on-call reader asks before opening any single check. */
function OutageLog({ data, onOpen }: { data: ObsSynthetics; onOpen: (key: string) => void }) {
  const log = recentOutages(data.probes, data.success, data.duration);
  if (!log.length) return null;
  const now = Date.parse(data.generated_at) / 1000 || Date.now() / 1000;
  const ongoing = log.filter((o) => o.outage.end === null).length;
  return <section className="obs-section obs-outage-log" aria-label="Recent outages">
    <h3>Recent outages{ongoing > 0 && <span className="obs-chip is-bad">{ongoing} ongoing</span>}</h3>
    <ol>{log.map(({ key, name, outage }) => <li key={`${key}:${outage.start}`} className={outage.end === null ? "is-bad" : "is-warn"}>
      <button type="button" className="obs-link" onClick={() => onOpen(key)}><strong>{name}</strong></button>
      <span className="muted obs-nowrap">{when(outage.start)}</span>
      <span className="obs-outage-what">{outage.end === null ? `failing for ${lasted(now - outage.start)}` : `down ${lasted(outage.end - outage.start)}`}{outage.lowest > 0 ? ", some sites" : ""}</span>
    </li>)}</ol>
  </section>;
}

export function SyntheticsTab({ api, workspace, range, tick, isAdmin = false, showToast }: TabProps & { isAdmin?: boolean; showToast?: (message: string) => void }) {
  const [changed, setChanged] = useState(0);
  const { data, error } = usePageData<ObsSynthetics>(() => api.synthetics(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, changed]);
  const [f, setF] = useUrlFilter<{ q?: string; st?: CheckState; type?: string }>("synthetics", {});
  const [dialog, setDialog] = useState<{ check: ObsSyntheticCheck; from?: string } | null>(null);
  const [managing, setManaging] = useState(false);
  const [openKey, setOpenKey] = useState<string | null>(null);
  const save = async (check: ObsSyntheticCheck) => {
    await api.addSyntheticCheck(check);
    setDialog(null);
    setChanged((n) => n + 1);
    showToast?.(`${check.name} is added; the managed Gatus runs it within a minute.`);
  };
  const admin = isAdmin && <>
    {dialog && <CheckDialog initial={dialog.check} importing={dialog.from} onSave={save} onClose={() => setDialog(null)} />}
    {managing && <ManageChecks api={api} workspace={workspace} onClose={() => setManaging(false)} onChanged={() => setChanged((n) => n + 1)} />}
  </>;
  const actions = isAdmin && <CheckActions onNew={() => setDialog({ check: blankCheck(workspace.cluster, workspace.project) })} onManage={() => setManaging(true)} />;
  if (error) return <PageError error={error} />;
  if (!data) return <Skeleton lines={6} />;
  const problems = data.problems?.length ? <div className="notice" role="status">Some checks could not be read just now: {data.problems.join("; ")}.</div> : null;
  if (!data.probes.length) return <div className="obs-page">{actions}{problems}<EmptyState kind="not-collected" what={isAdmin ? "Add a check with New check: Gatus probes it from PDC and DRC and reports uptime, duration, the condition that failed and certificate expiry here. Manage checks also connects a Gatus your team already runs." : "An administrator adds checks here; each one then reports uptime, duration and certificate expiry from PDC and DRC."} />
    <DetectedCard api={api} workspace={workspace} range={range} tick={tick} kind="external" />{admin}</div>;
  const down = data.probes.filter((probe) => probe.up === false).length;
  const certs = data.probes.map((probe) => probe.cert_expires_in_days).filter((days): days is number => days !== null);
  const soonest = certs.length ? Math.min(...certs) : null;
  const uptimes = data.probes.map((probe) => probe.uptime_pct).filter((value): value is number => value !== null);
  const stateCounts = data.probes.reduce((m, p) => { for (const [id] of CHECK_STATES) if (checkIs(p, id)) m[id] = (m[id] ?? 0) + 1; return m; }, {} as Partial<Record<CheckState, number>>);
  const types = [...data.probes.reduce((m, p) => m.set(p.module, (m.get(p.module) ?? 0) + 1), new Map<string, number>())].sort((a, b) => b[1] - a[1]);
  const needle = (f.q ?? "").trim().toLowerCase();
  // Down first, then flaky (under 99%), then by name: the order someone on call reads in.
  const shown = data.probes.filter((p) => (!f.st || checkIs(p, f.st)) && (!f.type || p.module === f.type) && (!needle || `${p.name} ${p.target} ${p.source_name ?? ""}`.toLowerCase().includes(needle)))
    .sort((a, b) => checkRank(a) - checkRank(b) || a.name.localeCompare(b.name));
  const sites = data.probes.some((p) => p.locations.length > 0);
  const outageMarkers = recentOutages(data.probes, data.success, data.duration).map(({ name, outage }) => ({ t: outage.start, faulty: true, label: `${name} ${outage.end === null ? "failing since" : "down from"} ${when(outage.start)}` }));
  const columns = sites ? 7 : 6;
  return <div className="obs-page">
    {actions}
    {problems}
    <div className="card-grid obs-stats">
      <Stat label="Checks" value={String(data.probes.length)} />
      <Stat label="Currently down" value={String(down)} state={down > 0 ? "bad" : undefined} />
      <Stat label="Lowest uptime" value={uptimes.length ? pct(Math.min(...uptimes)) : "-"} note={coverageText(data.range, Math.min(...data.success.map((series) => series.points[0]?.t ?? Infinity)))} state={uptimes.length && Math.min(...uptimes) < 99 ? "warn" : undefined} />
      <Stat label="Next certificate expiry" value={soonest === null ? "-" : `${Math.floor(soonest)} days`} state={soonest !== null && soonest < 14 ? "bad" : soonest !== null && soonest < 30 ? "warn" : undefined} />
    </div>
    <div className="obs-chart-grid">
      <TimeChart title="Check duration" hint={outageMarkers.length ? "◆ outage start" : undefined} series={data.duration} rangeKey={data.range} format={(value) => ms(value)} markers={outageMarkers} />
      <TimeChart title="Success" hint={outageMarkers.length ? "% passing · ◆ outage start" : "% passing"} series={data.success} rangeKey={data.range} format={(value) => `${Math.round(value)}%`} markers={outageMarkers} />
    </div>
    <OutageLog data={data} onOpen={setOpenKey} />
    <div className="obs-filter-bar obs-host-filter">
      <input type="search" className="obs-filter" aria-label="Filter checks" placeholder="Filter by check name, target or Gatus" value={f.q ?? ""} onChange={(e) => setF({ ...f, q: e.target.value || undefined })} />
      <div className="obs-state-pills" role="group" aria-label="Check status">
        {CHECK_STATES.filter(([id]) => stateCounts[id] || f.st === id).map(([id, label, dot]) => { const on = f.st === id;
          return <button key={id} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setF({ ...f, st: on ? undefined : id })}><span className={`obs-health-dot is-${dot}`} aria-hidden="true" />{label}<span className="obs-state-count">{stateCounts[id]}</span></button>; })}
      </div>
      {types.length > 1 && <div className="obs-state-pills" role="group" aria-label="Check type">
        {types.map(([type, n]) => { const on = f.type === type;
          return <button key={type} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => setF({ ...f, type: on ? undefined : type })}><CheckTypeIcon module={type} size={13} />{MODULE_LABELS[type] ?? type}<span className="obs-state-count">{n}</span></button>; })}
      </div>}
      <span className="obs-k8s-count muted">{shown.length === data.probes.length ? `${data.probes.length} checks` : `${shown.length} of ${data.probes.length} checks`}</span>
    </div>
    <Paged rows={shown} reset={JSON.stringify(f)}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell obs-synthetics-wrap">
      <table className="ui-analytics-table obs-table obs-synthetics" data-own-filter="">
        <thead><tr><th>Check</th><th>Status</th>{sites && <th>Sites</th>}<th className="num">Uptime</th><th className="num">Duration</th><th className="num">HTTP</th><th className="num">Certificate</th></tr></thead>
        <tbody>{!shown.length && <tr><td colSpan={columns} className="muted obs-empty">No check matches this filter.</td></tr>}{page.map((probe) => { const where = siteSummary(probe), why = failureLines(probe.failing), points = probePoints(probe, data.success, data.duration);
          return <tr key={probeRowKey(probe)} onClick={() => setOpenKey(probeRowKey(probe))} className={`obs-row-open obs-event-row is-${probe.up === false ? "bad" : checkIs(probe, "flaky") || checkIs(probe, "cert") ? "warn" : probe.up ? "ok" : "info"}`}>
          <td><button type="button" className="obs-link" onClick={(e) => { e.stopPropagation(); setOpenKey(probeRowKey(probe)); }}><strong>{probe.name}</strong></button>
            <span className="obs-check-target" title={`${MODULE_LABELS[probe.module] ?? probe.module} ${probe.target}`}><CheckTypeIcon module={probe.module} size={13} /><span className="obs-sr-only">{MODULE_LABELS[probe.module] ?? probe.module} </span><code>{probe.target}</code></span>
            {probe.source !== "agent" && <span className="obs-check-source" title={`${sourceLabel(probe)}${probe.group ? `, group ${probe.group}` : ""}`}><span className={`obs-chip${probe.source === "external" ? " is-info" : ""}`}>{probe.source === "external" ? "External Gatus" : sourceLabel(probe)}</span>{probe.source === "external" && probe.source_name && <small className="muted">{probe.source_name}</small>}</span>}
            {why.map((line) => <small key={line} className="obs-check-why">{line}</small>)}
            {isAdmin && probe.import && <button type="button" className="btn btn-secondary obs-inline-action" onClick={(e) => { e.stopPropagation(); setDialog({ check: { ...probe.import!, cluster: workspace.cluster, project: workspace.project }, from: probe.source_name ? `Gatus ${probe.source_name}` : "a connected Gatus" }); }}>Import</button>}
          </td>
          <td data-label="Status"><span className={`obs-chip${probe.up === false ? " is-bad" : probe.up ? " is-ok" : ""}`}>{probe.up === null ? "No data" : probe.up ? "Up" : "Down"}</span>{where && <small className="obs-check-why">{where}</small>}</td>
          {sites && <td data-label="Sites"><span className="obs-site-list">{probe.locations.map((l) => <span key={l.location} className="obs-web-agent-row" title={`${l.location.toUpperCase()}: ${l.up ? "up" : "down"}${l.duration_ms !== null ? `, ${ms(l.duration_ms)}` : ""}`}><span className={`obs-health-dot is-${l.up ? "ok" : "bad"}`} aria-hidden="true" />{l.location.toUpperCase()}<span className="obs-sr-only">{l.up ? " up" : " down"}</span></span>)}</span></td>}
          <td data-label="Uptime" className={`num${probe.uptime_pct !== null && probe.uptime_pct < 99 ? " is-warn" : ""}`}><span className="obs-trend-cell"><UptimeBar points={points.success} />{pct(probe.uptime_pct)}</span></td>
          <td data-label="Duration" className="num"><span className="obs-trend-cell"><Sparkline points={points.duration} />{ms(probe.duration_ms)}</span></td>
          <td data-label="HTTP" className={`num${probe.http_status !== null && probe.http_status >= 400 ? " is-bad" : ""}`}>{probe.http_status ?? "-"}</td>
          <td data-label="Certificate" className={`num${probe.cert_expires_in_days !== null && probe.cert_expires_in_days < 30 ? " is-warn" : ""}`}>{probe.cert_expires_in_days === null ? "-" : `${Math.floor(probe.cert_expires_in_days)} days`}</td>
        </tr>; })}</tbody>
      </table>
    </div>{pager}</>}</Paged>
    {(() => { const opened = openKey ? data.probes.find((p) => probeRowKey(p) === openKey) : undefined;
      return opened ? <CheckPanel probe={opened} data={data} onClose={() => setOpenKey(null)} /> : null; })()}
    {admin}
  </div>;
}

// --- Databases ---

/** Connections in use as a bar against the limit, amber from 80% and red from 95%. */
function ConnectionUse({ value, max }: { value: number | null; max: number | null }) {
  if (value === null || !max) return <>{count(value)}</>;
  const share = value / max;
  return <span className="obs-db-use" title={`${count(value)} of ${count(max)} connections in use`}>
    <span className={`obs-bar${share >= 0.95 ? " is-bad" : share >= 0.8 ? " is-warn" : ""}`} aria-hidden="true"><span style={{ width: `${Math.min(100, share * 100)}%` }} /></span>
    <span>{Math.round(share * 100)}%<small className="muted obs-block">{count(value)} of {count(max)}</small></span>
  </span>;
}

/** The statements that keep the databases busiest, across every instance: calls × average time, in ms of work per second. */
function BusiestQueries({ data, onOpen }: { data: ObsDatabases; onOpen: (key: string) => void }) {
  const engine = (instance: string) => (data.mysql?.some((m) => m.instance === instance) ? "my" : data.mssql?.some((m) => m.instance === instance) ? "ms" : "pg");
  const top = busiestStatements(data.statements, 5);
  if (!top.length) return null;
  const most = top[0].work;
  return <section className="card obs-db-busy">
    <div className="obs-chart-heading"><h3>Queries that keep the databases busy</h3><small className="muted">ms of work per second</small></div>
    <ol>{top.map(({ statement: s, work }, i) => <li key={`${s.instance}/${s.database}/${s.query_id}`} style={{ ["--i" as string]: i, ["--w" as string]: `${(work / most) * 100}%` }}>
      <button type="button" onClick={() => onOpen(`${engine(s.instance)}:${s.instance}`)} title={s.text}>
        <code>{s.text}</code><strong>{work >= 100 ? count(Math.round(work)) : work.toFixed(1)}</strong>
        <span className="obs-db-busy-track" aria-hidden="true"><i /></span>
        <small className="muted">{s.instance} · {s.database} · {rate(s.calls_per_sec)}/s × {latencyText(s.mean_ms)}</small>
      </button>
    </li>)}</ol>
  </section>;
}

function used(value: number | null, limit: number | null, format: (v: number | null) => string): string {
  if (value === null) return "-";
  if (!limit) return format(value);
  return `${format(value)} / ${format(limit)} (${Math.round((value / limit) * 100)}%)`;
}

// Phase 11.8: Datadog DBM's Databases list — one row per monitored instance,
// whatever the engine, opening a side panel with the instance's numbers,
// trend, databases and heaviest queries.

type DbRow = { key: string; engine: "PostgreSQL" | "MySQL" | "SQL Server" | "Redis"; instance: string; namespace: string; up: boolean; connections: ReactNode; load: number | null; latency: number | null; hit: number | null };

const latencyText = (v: number | null | undefined) => (v === null || v === undefined ? "-" : v < 1 ? `${v.toFixed(3)} ms` : ms(v));

export function DatabasesTab({ api, workspace, range, tick, onOpenAzure, isAdmin = false, showToast }: TabProps & { onOpenAzure?: (kind: string) => void; isAdmin?: boolean; showToast?: (message: string) => void }) {
  const { data, error } = usePageData<ObsDatabases>(() => api.databases(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  // The open instance is in the address: a link opens it, Back closes it.
  const [panel, setPanel] = useUrlFilter<{ i?: string }>("databases", {});
  const open = panel.i ?? null;
  const setOpen = (key: string | null) => setPanel({ i: key ?? undefined }, { push: !!key });
  const [adding, setAdding] = useState(false);
  const [managing, setManaging] = useState(false);
  const [saved, setSaved] = useState(0);
  const [notice, setNotice] = useState("");
  const cloud = onOpenAzure ? <CloudDatabases api={api} workspace={workspace} tick={tick} onOpen={onOpenAzure} isAdmin={isAdmin} /> : null;
  // Phase 17.3d: databases added from a form, monitored by the cluster's agent.
  const actions = isAdmin && <div className="button-row obs-check-actions">
    <button type="button" className="btn btn-primary" onClick={() => setAdding(true)}>Add database</button>
    <button type="button" className="btn btn-secondary" onClick={() => setManaging(true)}>Manage databases</button>
  </div>;
  const admin = isAdmin && <>
    {adding && <DatabaseDialog api={api} workspace={workspace} onClose={() => setAdding(false)} onSaved={(d) => {
      setAdding(false); setSaved((n) => n + 1);
      setNotice(d.admin_user ? `${d.name} is added. The agent sets artemis_monitor up and starts monitoring it within a minute or two.` : `${d.name} is added. The agent starts monitoring it within a minute or two.`);
      // After the dialog hands focus back, so the panel takes it.
      window.setTimeout(() => setManaging(true), 0);
    }} />}
    {managing && <ManageDatabases api={api} workspace={workspace} refresh={saved} notice={notice} onAdd={() => setAdding(true)} onClose={() => { setManaging(false); setNotice(""); }} onChanged={() => undefined} />}
  </>;
  if (error) return <PageError error={error} />;
  if (!data) return <Skeleton lines={6} />;
  const mysql = data.mysql ?? [];
  const mssql = data.mssql ?? [];
  const sql = [...data.postgres, ...mysql, ...mssql];
  if (!sql.length && !data.redis.length) return <div className="obs-page">
    {actions}
    <EmptyState kind="not-collected" what={isAdmin ? "Use Add database with the host, a user and a password. This cluster's agent then reports connections, load, latency, query samples, plans and waits here." : "An administrator adds PostgreSQL, MySQL and SQL Server here; each instance then reports connections, load, latency, query samples and plans."} />
    <DetectedCard api={api} workspace={workspace} range={range} tick={tick} kind="database" />
    {cloud}{admin}
  </div>;
  const rows: DbRow[] = [
    ...data.postgres.map((pg): DbRow => ({ key: `pg:${pg.instance}`, engine: "PostgreSQL", instance: pg.instance, namespace: pg.namespace, up: pg.up, connections: <ConnectionUse value={pg.connections} max={pg.max_connections} />, load: pg.queries_per_sec ?? pg.tps, latency: pg.avg_latency_ms ?? null, hit: pg.cache_hit_pct })),
    ...mysql.map((my): DbRow => ({ key: `my:${my.instance}`, engine: "MySQL", instance: my.instance, namespace: my.namespace, up: my.up, connections: <ConnectionUse value={my.connections} max={my.max_connections} />, load: my.queries_per_sec ?? null, latency: my.avg_latency_ms ?? null, hit: my.cache_hit_pct })),
    ...mssql.map((ms): DbRow => ({ key: `ms:${ms.instance}`, engine: "SQL Server", instance: ms.instance, namespace: ms.namespace, up: ms.up, connections: <ConnectionUse value={ms.connections} max={ms.max_connections} />, load: ms.queries_per_sec ?? ms.tps, latency: ms.avg_latency_ms ?? null, hit: ms.cache_hit_pct })),
    ...data.redis.map((rd): DbRow => ({ key: `redis:${rd.instance}`, engine: "Redis", instance: rd.instance, namespace: rd.namespace, up: rd.up, connections: count(rd.clients), load: rd.ops_per_sec, latency: null, hit: rd.hit_pct })),
  ];
  const down = rows.filter((r) => !r.up).length;
  const pg = data.postgres.find((p) => `pg:${p.instance}` === open) ?? mysql.find((m) => `my:${m.instance}` === open) ?? mssql.find((m) => `ms:${m.instance}` === open);
  const rd = data.redis.find((r) => `redis:${r.instance}` === open);
  return <div className="obs-page">
    {actions}
    <div className="card-grid obs-stats">
      <Stat label="Databases" value={String(rows.length)} note={([[data.postgres.length, "PostgreSQL"], [mysql.length, "MySQL"], [mssql.length, "SQL Server"], [data.redis.length, "Redis"]] as const).filter(([n]) => n > 0).map(([n, engine]) => `${n} ${engine}`).join(" · ")} />
      <Stat label="Down" value={String(down)} state={down ? "bad" : undefined} />
      {/* The sum of the table's Queries/s column (TPS where an engine has no statement rate). */}
      <Stat label="Queries/s" value={rate(rows.filter((r) => r.engine !== "Redis").reduce((t, r) => t + (r.load ?? 0), 0))} note="SQL databases, last 5 minutes" />
      {data.redis.length > 0 && <Stat label="Redis ops/s" value={rate(data.redis.reduce((t, r) => t + (r.ops_per_sec ?? 0), 0))} />}
    </div>
    <Attention findings={databaseFindings(data)} />
    <div className="obs-chart-grid">
      <TimeChart title="Load per database" hint="TPS; MySQL queries/s, SQL Server batches/s" series={[...data.pg_tps, ...(data.mysql_qps ?? []), ...(data.mssql_batches ?? [])]} rangeKey={data.range} format={rate} />
      <BusiestQueries data={data} onOpen={setOpen} />
    </div>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-db-list">
        <thead><tr><th>Instance</th><th>Engine</th><th>Status</th><th className="num">Connections</th><th className="num">Queries/s</th><th className="num">Average latency</th><th className="num">Cache hit</th><th className="num">Trend</th></tr></thead>
        <tbody>{rows.map((row) => <tr key={row.key} className={`obs-row-open obs-event-row is-${row.up ? "ok" : "bad"}`} onClick={() => setOpen(row.key)}>
          <td><button type="button" className="obs-link" onClick={(e) => { e.stopPropagation(); setOpen(row.key); }}>{row.instance}</button><small className="muted obs-block">{row.namespace || "-"}</small></td>
          <td><span className="obs-web-agent-row"><EngineLogo engine={row.engine} />{row.engine}</span></td>
          <td><span className={`obs-chip${row.up ? " is-ok" : " is-bad"}`}>{row.up ? "Up" : "Down"}</span></td>
          <td className="num">{row.connections}</td>
          <td className="num">{rate(row.load)}</td>
          <td className={`num${row.latency !== null && row.latency > 200 ? " is-warn" : ""}`}>{latencyText(row.latency)}</td>
          <td className={`num${row.hit !== null && row.hit < (row.engine === "Redis" ? 80 : 90) ? " is-warn" : ""}`}>{pct(row.hit)}</td>
          <td className="num"><Sparkline points={seriesOf(row.engine === "Redis" ? data.redis_ops : row.engine === "MySQL" ? data.mysql_qps ?? [] : row.engine === "SQL Server" ? data.mssql_batches ?? [] : data.pg_tps, row.instance)} /></td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">Numbers from the last 5 minutes. Queries/s and latency come from pg_stat_statements (MySQL: performance_schema's statement digests; SQL Server: query statistics) without the monitoring agent's own queries; the trend is TPS (MySQL: queries/s, SQL Server: batch requests/s, Redis: ops/s) over {rangeText(data.range)}. Every query is listed in Query Metrics.</p>
    {cloud}
    {admin}
    {pg && <PostgresPanel api={api} workspace={workspace} range={range} tick={tick} data={data} pg={pg} onClose={() => setOpen(null)} />}
    {rd && <SidePanel label={`Redis ${rd.instance}`} wide={false} onClose={() => setOpen(null)} header={<div><small className="muted obs-web-agent-row"><EngineLogo engine="redis" size={13} />Redis · {rd.namespace || "-"}</small><h3 className="obs-panel-title">{rd.instance}</h3></div>}>
      <div className="obs-page">
        <div className="card-grid obs-stats">
          <Stat label="Ops/s" value={rate(rd.ops_per_sec)} />
          <Stat label="Hit ratio" value={pct(rd.hit_pct)} state={rd.hit_pct !== null && rd.hit_pct < 80 ? "warn" : undefined} />
          <Stat label="Memory" value={used(rd.memory_bytes, rd.max_memory_bytes, bytes)} />
          <Stat label="Clients" value={count(rd.clients)} note={`${rate(rd.evicted_per_sec)} evicted/s`} />
        </div>
        <TimeChart title="Ops/s" series={data.redis_ops.filter((l) => l.name === rd.instance)} rangeKey={data.range} format={rate} />
      </div>
    </SidePanel>}
  </div>;
}

function PostgresPanel({ api, workspace, range, tick, data, pg, onClose }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; data: ObsDatabases; pg: ObsDatabases["postgres"][number]; onClose: () => void }) {
  const [query, setQuery] = useState<ObsStatement | null>(null);
  const databases = data.pg_databases.filter((d) => d.instance === pg.instance);
  const statements = data.statements.filter((s) => s.instance === pg.instance);
  const mysql = pg.system === "mysql";
  const mssql = pg.system === "mssql";
  const engine = mysql ? "MySQL" : mssql ? "SQL Server" : "PostgreSQL";
  return <SidePanel label={`${engine} ${pg.instance}`} onClose={onClose} header={<div><small className="muted obs-web-agent-row"><EngineLogo engine={engine} size={13} />{engine} · {pg.namespace || "-"} · {pg.up ? "up" : "down"}</small><h3 className="obs-panel-title">{pg.instance}</h3></div>}>
    <div className="obs-page">
      <div className="card-grid obs-stats">
        <Stat label="Connections" value={used(pg.connections, pg.max_connections, count)} state={pg.connections !== null && pg.max_connections && pg.connections / pg.max_connections > 0.8 ? "warn" : undefined} />
        <Stat label="Queries/s" value={rate(pg.queries_per_sec)} note={mysql ? "statement digests" : `${rate(pg.tps)} TPS`} />
        <Stat label="Average latency" value={latencyText(pg.avg_latency_ms)} />
        <Stat label="Cache hit" value={pct(pg.cache_hit_pct)} state={pg.cache_hit_pct !== null && pg.cache_hit_pct < 90 ? "warn" : undefined} />
        {mssql ? <Stat label="Blocked processes" value={count(pg.blocked)} note={`${count(pg.deadlocks)} deadlocks in ${rangeText(data.range)}`} state={pg.deadlocks ? "bad" : pg.blocked ? "warn" : undefined} />
          : mysql ? <Stat label="Row lock waits" value={count(pg.locks)} note={`${count(pg.blocked)} transactions waiting`} state={pg.blocked ? "warn" : undefined} />
          : <Stat label="Locks" value={count(pg.locks)} note={`${count(pg.deadlocks)} deadlocks in ${rangeText(data.range)}`} state={pg.deadlocks ? "bad" : undefined} />}
        <Stat label="Longest transaction" value={duration(pg.longest_tx_seconds)} state={pg.longest_tx_seconds !== null && pg.longest_tx_seconds > 300 ? "warn" : undefined} />
      </div>
      {mssql ? <TimeChart title="Batch requests/s" hint="batches the server received per second" series={(data.mssql_batches ?? []).filter((l) => l.name === pg.instance)} rangeKey={data.range} format={rate} />
        : mysql ? <TimeChart title="Queries/s" hint="statements the server ran per second" series={(data.mysql_qps ?? []).filter((l) => l.name === pg.instance)} rangeKey={data.range} format={rate} />
        : <TimeChart title="TPS" hint="commits + rollbacks per second" series={data.pg_tps.filter((l) => l.name === pg.instance)} rangeKey={data.range} format={rate} />}
      <DatabaseInstanceView api={api} workspace={workspace} range={range} tick={tick} instance={pg.instance} onQuery={setQuery} />
      <section className="obs-section"><h3>{mysql ? "Schemas" : "Databases"} ({databases.length})</h3>
        {!databases.length ? <p className="muted">None.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Database</th><th className="num">Size</th><th className="num">TPS</th><th className="num">Rollback</th></tr></thead>
          <tbody>{databases.map((db) => <tr key={db.name}><td>{db.name}</td><td className="num">{bytes(db.size_bytes)}</td><td className="num">{rate(db.tps)}</td>
            <td className={`num${db.rollback_pct !== null && db.rollback_pct > 5 ? " is-warn" : ""}`}>{pct(db.rollback_pct)}</td></tr>)}</tbody>
        </table></div>}
      </section>
      <section className="obs-section"><h3>Heaviest queries</h3>
        {!statements.length ? <p className="muted">No queries in this range.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Query</th><th className="num">Time share</th><th className="num">Average</th><th className="num">Calls/s</th></tr></thead>
          <tbody>{statements.map((st) => <tr key={`${st.database}/${st.query_id}`} className="obs-row-open" onClick={() => setQuery(st)}>
            <td className="obs-clip obs-clip-wide" title={st.text || st.query_id}><code>{st.text || `#${st.query_id}`}</code><small className="muted obs-block">{st.database}</small></td>
            <td className="num">{pct(st.time_share_pct)}</td><td className="num">{latencyText(st.mean_ms)}</td><td className="num">{rate(st.calls_per_sec)}</td>
          </tr>)}</tbody>
        </table></div>}
        <p className="muted">Click a query for its samples, waits and explain plan.</p>
      </section>
    </div>
    {query && <QueryPanel api={api} workspace={workspace} range={range} statement={query} onClose={() => setQuery(null)} />}
  </SidePanel>;
}

// --- Queues ---

/** What arrives over what is read, drawn to one scale, so a gap between them shows. */
function FlowBars({ inRate, outRate, most, words }: { inRate: number | null; outRate: number | null; most: number; words: [string, string] }) {
  const short = inRate !== null && outRate !== null && outRate < inRate * .95;
  const bar = (value: number | null, kind: string, word: string) => <span className={`obs-rates-line is-${kind}`}>
    <span className="obs-rates-track" aria-hidden="true">{value ? <i style={{ width: `${Math.max(3, value / most * 100)}%` }} /> : null}</span>
    <b>{rate(value)}</b><small>/s {word}</small></span>;
  return <span className="obs-rates">{bar(inRate, "in", words[0])}{bar(outRate, short ? "short" : "out", words[1])}</span>;
}

/** How long a message sent now waits, and where the backlog is heading. */
function OutlookCell({ o, parked = false }: { o: QueueOutlook | null; parked?: boolean }) {
  if (!o || parked) return <span className="muted">-</span>;
  if (o.trend === "stopped") return <><strong className="obs-outlook is-bad">Not read</strong>{o.perMinute > 0 && <small className="muted obs-block">+{count(Math.round(o.perMinute))} a minute</small>}</>;
  if (o.trend === "clear") return <><strong className="obs-outlook is-ok">Right away</strong><small className="muted obs-block">keeping up</small></>;
  return <><strong className={`obs-outlook${o.trend === "growing" ? " is-warn" : ""}`}>{duration(o.wait)}</strong>
    <small className="muted obs-block">{o.trend === "growing" ? `▲ ${count(Math.round(o.perMinute))} more a minute` : o.trend === "draining" ? `▼ gone in ${duration(o.clearIn)}` : "not getting shorter"}</small></>;
}

export function QueuesTab({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsQueues>(() => api.queues(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <PageError error={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.rabbitmq.length && !data.kafka.length) return <div className="obs-page"><EmptyState kind="not-collected" what="RabbitMQ and Kafka are added in the agent's integration configuration; queues then report depth, consumers, rates and lag here." />
    <DetectedCard api={api} workspace={workspace} range={range} tick={tick} kind="queue" /></div>;
  const backlog = data.rabbitmq.reduce((sum, q) => sum + (q.ready ?? 0), 0);
  const lag = data.kafka.reduce((sum, g) => sum + (g.lag ?? 0), 0);
  const rabbitOutlook = (q: ObsRabbitQueue) => queueOutlook(q.ready, q.publish_per_sec, q.deliver_per_sec);
  const kafkaOutlook = (g: ObsKafkaGroup) => queueOutlook(g.lag, g.produce_per_sec, g.consume_per_sec);
  const longest = [...data.rabbitmq.map((q) => ({ name: q.queue, wait: rabbitOutlook(q)?.wait ?? 0 })), ...data.kafka.map((g) => ({ name: `${g.group} on ${g.topic}`, wait: kafkaOutlook(g)?.wait ?? 0 }))]
    .sort((a, b) => b.wait - a.wait)[0];
  const most = (rates: Array<number | null>) => Math.max(...rates.map((x) => x ?? 0), .001);
  const rabbitMost = most(data.rabbitmq.flatMap((q) => [q.publish_per_sec, q.deliver_per_sec]));
  const kafkaMost = most(data.kafka.flatMap((g) => [g.produce_per_sec, g.consume_per_sec]));
  const noConsumer = data.rabbitmq.filter((q) => q.consumers === 0 && !isParked(q.queue)).length + data.kafka.filter((g) => g.members === 0).length;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="RabbitMQ backlog" value={count(backlog)} note="messages waiting" state={backlog > 1000 ? "warn" : undefined} />
      <Stat label="Kafka lag" value={count(lag)} note="unread messages" state={lag > 1000 ? "warn" : undefined} />
      <Stat label="Without consumers" value={String(noConsumer)} state={noConsumer > 0 ? "bad" : undefined} />
      <Stat label="Longest wait" value={longest && longest.wait >= 5 ? duration(longest.wait) : "None"} note={longest && longest.wait >= 5 ? `${longest.name}, for a message sent now` : "consumers keep up"} state={longest && longest.wait >= 60 ? "warn" : undefined} />
    </div>
    <Attention findings={queueFindings(data)} />
    <div className="obs-chart-grid">
      {data.rabbitmq.length > 0 && <TimeChart title="RabbitMQ backlog" hint="ready messages per queue" series={data.backlog} rangeKey={data.range} format={messages} />}
      {data.kafka.length > 0 && <TimeChart title="Kafka lag" hint="per consumer group → topic" series={data.lag} rangeKey={data.range} format={messages} />}
    </div>
    {data.rabbitmq.length > 0 && <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3 className="obs-web-agent-row"><EngineLogo engine="rabbitmq" size={18} />RabbitMQ</h3><p className="muted">Rates from the last 5 minutes.</p></div></div>
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>Queue</th><th className="num">Ready</th><th className="num">Unacked</th><th className="num">Consumers</th><th>Arriving and delivered</th><th className="num" title="How long a message sent now waits at the present rate">New message waits</th><th className="num">Redeliver/s</th><th className="num">Oldest message</th></tr></thead>
          <tbody>{sortRabbit(data.rabbitmq).map((q) => <tr key={`${q.instance}/${q.vhost}/${q.queue}`} className={`obs-event-row is-${rabbitState(q)}`}>
            <td><strong>{q.queue}</strong><small className="muted obs-block">{q.instance}{q.vhost && q.vhost !== "/" ? ` · ${q.vhost}` : ""}</small></td>
            <td className={`num${q.ready !== null && q.ready > 1000 ? " is-warn" : ""}`}>{count(q.ready)}</td>
            <td className="num">{count(q.unacked)}</td>
            <td className={`num${q.consumers === 0 && !isParked(q.queue) ? " is-bad" : ""}`}>{q.consumers === 0 && isParked(q.queue) ? <span className="obs-chip" title="A dead-letter, retry or delay queue has no reader by design">parked</span> : q.consumers === 0 ? <span className="obs-chip is-bad">none</span> : count(q.consumers)}</td>
            <td><FlowBars inRate={q.publish_per_sec} outRate={q.deliver_per_sec} most={rabbitMost} words={["in", "out"]} /></td>
            <td className="num"><OutlookCell o={rabbitOutlook(q)} parked={q.consumers === 0 && isParked(q.queue)} /></td>
            <td className={`num${q.redeliver_per_sec ? " is-warn" : ""}`}>{rate(q.redeliver_per_sec)}</td>
            <td className="num">{duration(q.oldest_age_seconds)}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>}
    {data.kafka.length > 0 && <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3 className="obs-web-agent-row"><EngineLogo engine="kafka" size={18} />Kafka</h3><p className="muted">Lag per consumer group and topic; rates from the last 5 minutes.</p></div></div>
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>Consumer group</th><th>Topic</th><th className="num">Lag</th><th className="num">Members</th><th>Produced and consumed</th><th className="num" title="How long a message sent now waits at the present rate">New message waits</th></tr></thead>
          <tbody>{sortKafka(data.kafka).map((g) => <tr key={`${g.instance}/${g.group}/${g.topic}`} className={`obs-event-row is-${kafkaState(g)}`}>
            <td><strong>{g.group}</strong><small className="muted obs-block">{g.instance}</small></td>
            <td>{g.topic}</td>
            <td className={`num${g.lag !== null && g.lag > 1000 ? " is-warn" : ""}`}>{count(g.lag)}</td>
            <td className={`num${g.members === 0 ? " is-bad" : ""}`}>{g.members === 0 ? <span className="obs-chip is-bad">none</span> : count(g.members)}</td>
            <td><FlowBars inRate={g.produce_per_sec} outRate={g.consume_per_sec} most={kafkaMost} words={["in", "out"]} /></td>
            <td className="num"><OutlookCell o={kafkaOutlook(g)} /></td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>}
  </div>;
}
