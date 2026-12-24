import { useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsBlockingSession, ObsDatabaseInstance, ObservabilityApi, ObsStatement, ObsWorkspace } from "../api/observability.ts";
import { rate } from "../domain/rate.ts";
import { Stat, TimeChart, bytes, fixed, ms, pct, usePageData, LoadError } from "./observabilityShared.tsx";
import { rangeText } from "../domain/observabilityQuery.ts";
import { formatSql } from "../domain/observabilitySql.ts";

// Phase 17.3: the database instance page after Datadog DBM — activity by
// state and by wait, who blocks whom, connections, tables (size, bloat,
// vacuum) and replication. Opens queries in the caller's QueryPanel.

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

function ago(iso: string | null, now: number): string {
  if (!iso) return "never";
  const seconds = Math.max(0, (now - new Date(iso).getTime()) / 1000);
  if (seconds < 3600) return `${Math.round(seconds / 60)} min ago`;
  if (seconds < 172800) return `${Math.round(seconds / 3600)} h ago`;
  return `${Math.round(seconds / 86400)} d ago`;
}

function seconds(value: number | null | undefined): string {
  if (value === null || value === undefined) return "-";
  return value < 1 ? ms(value * 1000) : value < 120 ? `${value.toFixed(1)} s` : `${Math.round(value / 60)} min`;
}

function BlockingNode({ node, root, onQuery }: { node: ObsBlockingSession; root?: boolean; onQuery: (queryId: string, text: string, database: string) => void }) {
  return <li className={`obs-plan-node${root ? " obs-block-root" : ""}`}>
    <span className="obs-block-head">
      <code>pid {node.pid}</code>
      <span className={`obs-chip${node.state === "idle in transaction" ? " is-bad" : root ? " is-warn" : ""}`}>{root ? `blocking · ${node.state || "-"}` : node.wait_event || "waiting"}</span>
      <span className="muted">{[node.user, node.application, node.database].filter(Boolean).join(" · ")}</span>
      {node.tx_ms !== null && <span className="muted">transaction {ms(node.tx_ms)}</span>}
      {!root && node.wait_ms !== null && <span className="muted">waited {ms(node.wait_ms)}</span>}
    </span>
    {node.query_id && node.query_id !== "0" ? <button type="button" className="obs-link obs-clip obs-block" title={node.text || node.query_id} onClick={() => onQuery(node.query_id, node.text, node.database)}>
      <code>{node.text ? formatSql(node.text).split("\n")[0] : `#${node.query_id}`}</code></button>
      : <small className="muted obs-block">No query id (the session's last statement was not normalized).</small>}
    {node.children.length > 0 && <ul>{node.children.map((c) => <BlockingNode key={c.pid} node={c} onQuery={onQuery} />)}</ul>}
  </li>;
}

/** The agent's hourly check of what DBM needs on this database, with the
 * SQL for the DBA when something is missing. */
function SetupSection({ data }: { data: ObsDatabaseInstance }) {
  const failing = data.setup.filter((c) => !c.ok);
  const [open, setOpen] = useState(failing.length > 0);
  if (!data.setup.length) return null;
  return <section className="obs-section"><h3>Setup {failing.length ? <span className="obs-chip is-warn">{failing.length} to fix</span> : <span className="obs-chip is-ok">complete</span>}</h3>
    <button type="button" className="obs-link" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide checks" : `Show ${data.setup.length} checks`}</button>
    {open && <ul className="obs-setup-list">{data.setup.map((c) => <li key={c.name} className={c.ok ? "is-ok" : "is-warn"}>
      <span className={`obs-chip${c.ok ? " is-ok" : " is-warn"}`}>{c.ok ? "ok" : "missing"}</span> {c.title}{c.value && <small className="muted"> ({c.value})</small>}
      {!c.ok && c.fix && <pre className="obs-setup-fix">{c.fix}</pre>}
    </li>)}</ul>}
    <small className="muted obs-block">Checked by the agent{data.agent_version ? ` ${data.agent_version}` : ""} {clock(data.setup[0].time)}, hourly. The DBA runs the fixes; the agent's docs/dbm/{data.system === "mysql" ? "mysql" : data.system === "mssql" ? "sqlserver" : "postgres"}-setup.sql does all of them.</small>
  </section>;
}

type TableSort = "size" | "rows" | "dead" | "seq";
const TABLE_SORTS: Record<TableSort, (t: ObsDatabaseInstance["tables"][number]) => number> = {
  size: (t) => t.size_bytes ?? -1, rows: (t) => t.live_rows ?? -1, dead: (t) => t.dead_pct ?? -1, seq: (t) => t.seq_scans_per_sec ?? -1,
};

/** The page refreshes with live mode (tick); a snapshot picked stays picked by its time. */
export function DatabaseInstanceView({ api, workspace, range, tick = 0, instance, onQuery }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick?: number; instance: string; onQuery: (statement: ObsStatement) => void }) {
  const { data, error } = usePageData<ObsDatabaseInstance>(() => api.dbInstance(workspace.cluster, workspace.project, range, instance), [api, workspace.cluster, workspace.project, range, instance, tick]);
  const [picked, setPicked] = useState<string | null>(null);
  const [sort, setSort] = useState<TableSort>("size");
  const [tableFilter, setTableFilter] = useState("");
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const now = new Date(data.generated_at).getTime();
  const idleTx = data.connections.filter((c) => c.state.startsWith("idle in transaction")).reduce((t, c) => t + c.count, 0);
  const totalWait = data.waits.reduce((t, w) => t + w.count, 0);
  const shown = data.blocking.find((b) => b.time === picked) ?? data.blocking[0];
  const needle = tableFilter.trim().toLowerCase();
  const tables = data.tables.filter((t) => !needle || `${t.database} ${t.schema}.${t.name}`.toLowerCase().includes(needle))
    .sort((a, b) => TABLE_SORTS[sort](b) - TABLE_SORTS[sort](a));
  const sortHeader = (key: TableSort, label: string) => <th className="num" aria-sort={sort === key ? "descending" : undefined}>
    <button type="button" className="obs-sort" aria-pressed={sort === key} onClick={() => setSort(key)}>{label}</button></th>;
  // MySQL has no dead rows, vacuum or per-table scans; its idle sessions
  // carry the oldest transaction of a sleeping session instead.
  const mysql = data.system === "mysql";
  // Dead rows, vacuum and per-table scans are PostgreSQL's alone.
  const vacuum = !data.system || data.system === "postgresql";
  const idle = data.connections.filter((c) => c.state === "idle").reduce((t, c) => t + c.count, 0);
  const idleTxAge = data.connections.filter((c) => c.state === "idle").reduce((m, c) => Math.max(m, c.longest_tx_seconds ?? 0), 0);
  const open = (queryId: string, text: string, database: string) => onQuery({ instance, database, query_id: queryId, text, calls_per_sec: null, mean_ms: null, rows_per_call: null, time_share_pct: null });
  return <>
    <div className="card-grid obs-stats">
      {mysql ? <Stat label="Sleeping sessions" value={String(Math.round(idle))} state={idleTxAge > 0 ? "warn" : undefined} note={idleTxAge > 0 ? `one holds a transaction for ${seconds(idleTxAge)}` : "none holds a transaction"} />
        : <Stat label="Idle in transaction" value={String(Math.round(idleTx))} state={idleTx > 0 ? "warn" : undefined} note={data.system === "mssql" ? "hold locks and keep the log from truncating" : "hold locks and block vacuum"} />}
      <Stat label="Blocking" value={String(data.blocking_passes)} note={`snapshots with a blocked session in ${rangeText(data.range)}`} state={data.blocking_passes ? "bad" : undefined} />
      <Stat label="Replication" value={data.replication.is_replica ? seconds(data.replication.lag_seconds) : "primary"} note={data.replication.is_replica ? "replica lag" : undefined} state={data.replication.is_replica && (data.replication.lag_seconds ?? 0) > 30 ? "warn" : undefined} />
    </div>
    <SetupSection data={data} />
    <div className="obs-chart-grid">
      <TimeChart title="Active sessions by wait" hint="sessions running, by what they wait on (CPU: not waiting)" series={data.active_by_wait} rangeKey={data.range} format={(v) => v.toFixed(1)} />
      <TimeChart title="Client sessions by state" series={data.connections_by_state} rangeKey={data.range} format={(v) => v.toFixed(0)} integer />
    </div>
    <section className="obs-section"><h3>Top waits</h3>
      {!data.waits.length ? <p className="muted obs-empty">No active sessions in this range.</p> : <ol className="obs-toplist obs-toplist-wide">{data.waits.map((w) => <li key={w.name}><span><code>{w.name}</code></span>
        <span className="obs-toplist-bar"><span style={{ width: `${(100 * w.count) / Math.max(totalWait, 0.0001)}%` }} /></span><strong>{fixed(w.count, 2)} AAS</strong></li>)}</ol>}
      <small className="muted">Average active sessions in each wait over {rangeText(data.range)}.</small>
    </section>
    <section className="obs-section"><h3>Blocking</h3>
      {!shown ? <p className="muted obs-empty">No session was blocked in this range.</p> : <>
        {data.blocking.length > 1 && <div className="obs-chip-row">{data.blocking.map((b) => <button key={b.time} type="button" aria-pressed={b === shown} className={`obs-chip obs-chip-button${b === shown ? " is-active" : ""}`} onClick={() => setPicked(b.time)}>{clock(b.time)} · {b.blocked} blocked</button>)}</div>}
        <ul className="obs-plan">{shown.roots.map((r) => <BlockingNode key={r.pid} node={r} root onQuery={open} />)}</ul>
        <small className="muted">Snapshot {clock(shown.time)}: {shown.blocked} session{shown.blocked === 1 ? "" : "s"} waiting on a lock. The top of each tree holds the lock; a holder idle in transaction is an application that opened a transaction and has not ended it.</small>
      </>}
    </section>
    <section className="obs-section"><h3>Connections</h3>
      {!data.connections.length ? <p className="muted obs-empty">No client sessions.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>State</th><th>User</th><th>Application</th><th>Database</th><th className="num">Sessions</th><th className="num">Longest transaction</th></tr></thead>
        <tbody>{data.connections.map((c) => <tr key={`${c.state}/${c.user}/${c.application}/${c.database}`}>
          <td><span className={`obs-chip${c.state.startsWith("idle in transaction") ? " is-warn" : c.state === "active" ? " is-ok" : ""}`}>{c.state || "-"}</span></td>
          <td>{c.user || "-"}{c.user === "artemis_monitor" && <span className="obs-chip" title="The Artemis Sensor's own monitoring sessions. They use connection slots, so they stay in this count.">monitoring</span>}</td><td>{c.application || "-"}</td><td>{c.database || "-"}</td><td className="num">{Math.round(c.count)}</td>
          <td className={`num${(c.longest_tx_seconds ?? 0) > 300 ? " is-warn" : ""}`}>{seconds(c.longest_tx_seconds)}</td></tr>)}</tbody>
      </table></div>}
    </section>
    <section className="obs-section"><h3>Tables ({(data.tables_total ?? 0) > data.tables.length ? `largest ${data.tables.length} of ${data.tables_total}` : data.tables.length})</h3>
      {data.tables.length > 8 && <input type="search" className="obs-filter" aria-label="Filter tables" placeholder="Filter by table, schema or database" value={tableFilter} onChange={(e) => setTableFilter(e.target.value)} />}
      {!data.tables.length ? <p className="muted obs-empty">No user tables reported.</p> : !tables.length ? <p className="muted obs-empty">No table matches “{tableFilter}”.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table" data-own-filter={data.tables.length > 8 ? "" : undefined}>
        <thead><tr><th>Table</th>{sortHeader("size", "Size")}<th className="num">Indexes</th>{sortHeader("rows", "Rows")}{vacuum && <>{sortHeader("dead", "Dead rows")}<th>Last vacuum</th>{sortHeader("seq", "Seq / index scans/s")}</>}</tr></thead>
        <tbody>{tables.map((t) => {
          const vacuumed = [t.last_autovacuum, t.last_vacuum].filter((v): v is string => !!v).sort().pop() ?? null;
          const seqHeavy = (t.seq_scans_per_sec ?? 0) > 1 && (t.seq_scans_per_sec ?? 0) > (t.idx_scans_per_sec ?? 0) && (t.size_bytes ?? 0) > 10 << 20;
          return <tr key={`${t.database}/${t.schema}/${t.name}`}>
            <td><code>{t.schema}.{t.name}</code><small className="muted obs-block">{t.database}</small></td>
            <td className="num">{bytes(t.size_bytes)}</td><td className="num">{bytes(t.index_bytes)}</td>
            <td className="num">{t.live_rows === null ? "-" : Math.round(t.live_rows).toLocaleString("en-GB")}</td>
            {vacuum && <><td className={`num${(t.dead_pct ?? 0) > 20 ? " is-warn" : ""}`}>{t.dead_rows === null ? "-" : Math.round(t.dead_rows).toLocaleString("en-GB")} <small className="muted">{pct(t.dead_pct)}</small></td>
            <td>{ago(vacuumed, now)}</td>
            <td className={`num${seqHeavy ? " is-warn" : ""}`} title={seqHeavy ? "Mostly sequential scans on a large table: a missing index?" : undefined}>{rate(t.seq_scans_per_sec)} / {rate(t.idx_scans_per_sec)}</td></>}
          </tr>;
        })}</tbody>
      </table></div>}
      <small className="muted">{!vacuum ? (mysql ? "Sizes and rows are InnoDB's estimates." : "Sort by a column header.") : "Dead rows over 20% mean vacuum is not keeping up; mostly sequential scans on a large table often mean a missing index."}</small>
    </section>
  </>;
}
