// Manage Observability › Health: whether the Artemis Sensors themselves
// are healthy, from what each reports about itself. Administrators only: the
// rows name clusters and nodes, not a workspace a team was granted.
import { useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsAgent, ObsAgentStatus, ObservabilityApi } from "../api/observability.ts";
import { SidePanel } from "./observabilityKit.tsx";
import { rate } from "./ObservabilityAzure.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { Stat, TimeChart, bytes, fixed, millicores, usePageData } from "./observabilityShared.tsx";
import { Paged } from "../components/Pager.tsx";

const STATUS_LABEL: Record<ObsAgentStatus, string> = { silent: "Silent", degraded: "Degraded", healthy: "Healthy" };
const STATUS_STATE: Record<ObsAgentStatus, "" | " is-warn" | " is-bad"> = { silent: " is-bad", degraded: " is-warn", healthy: "" };

// Far above what a normal agent uses; the budget itself is a target most nodes
// are still over, so CPU and collectors only stand out when clearly unusual.
const BUSY_CORES = 0.1;
const SLOW_SECONDS = 3;

function ago(iso: string | undefined, now: number): string {
  if (!iso) return "-";
  const seconds = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000));
  if (seconds < 90) return `${seconds}s ago`;
  if (seconds < 5400) return `${Math.round(seconds / 60)}m ago`;
  return `${Math.round(seconds / 3600)}h ago`;
}

function Modules({ agent }: { agent: ObsAgent }) {
  if (!agent.modules.length) return <>-</>;
  return <>{agent.modules.map((m) => <span key={m.name} className={`obs-chip${m.state === "down" ? " is-bad" : ""}`} title={m.state === "unsupported" ? `Not supported on kernel ${agent.kernel ?? ""}` : undefined}>
    {m.name}{m.state === "up" ? "" : m.state === "down" ? " down" : " n/a"}
  </span>)}</>;
}

function AgentPanel({ api, agent, range, tick, now, onClose }: { api: ObservabilityApi; agent: ObsAgent; range: string; tick: number; now: number; onClose: () => void }) {
  const { data, error } = usePageData(() => api.agent(agent.cluster, agent.name, range), [api, agent.cluster, agent.name, range, tick]);
  const facts = [agent.version, agent.kernel && `kernel ${agent.kernel}`, agent.started_at && `started ${ago(agent.started_at, now)}`].filter(Boolean).join(" · ");
  return <SidePanel label={`Agent ${agent.name}`} onClose={onClose} header={<div><small className="muted">{agent.cluster}{facts ? ` · ${facts}` : ""}</small><h3 className="obs-panel-title">{agent.name}</h3></div>}>
    {error ? <div className="notice">{error}</div> : !data ? <Skeleton /> : <>
      <TimeChart title="CPU" hint="Millicores: 1000m is one core" series={data.cpu} rangeKey={data.range} format={millicores} />
      <TimeChart title="Memory" hint="Against the container limit" series={data.memory} rangeKey={data.range} format={bytes} />
      <TimeChart title="Series" series={data.series} rangeKey={data.range} format={(v) => fixed(v, 0)} />
      <TimeChart title="Sent to the hub" series={data.sent} rangeKey={data.range} format={rate} />
      <TimeChart title="Batches failed or dropped" hint="Per 5 minutes" series={data.failures} rangeKey={data.range} format={(v) => fixed(v, 0)} />
      <TimeChart title="Collector duration" series={data.collectors} rangeKey={data.range} format={(v) => `${fixed(v, 2)} s`} />
      <div className="aira-analytics-section-heading"><div><h3>Recent logs</h3><p className="muted">The agent's own log, last hour.</p></div></div>
      {!data.logs.length ? <p className="muted obs-empty">No log lines from this agent in the last hour.</p> :
      <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
        <thead><tr><th>Time</th><th>Level</th><th>Message</th></tr></thead>
        <tbody>{data.logs.map((l, i) => <tr key={i}><td>{new Date(l.time).toLocaleTimeString()}</td><td>{l.level}</td><td>{l.message}</td></tr>)}</tbody>
      </table></div>}
    </>}
  </SidePanel>;
}

const SEVERITY: Record<ObsAgentStatus, number> = { silent: 0, degraded: 1, healthy: 2 };

interface ClusterHealth { cluster: string; agents: number; healthy: number; degraded: number; silent: number; versions: string[]; lastSeen?: string }

function clusterHealth(agents: ObsAgent[]): ClusterHealth[] {
  const byCluster = new Map<string, ObsAgent[]>();
  for (const a of agents) byCluster.set(a.cluster, [...(byCluster.get(a.cluster) ?? []), a]);
  return [...byCluster].map(([cluster, list]) => ({
    cluster, agents: list.length,
    healthy: list.filter((a) => a.status === "healthy").length,
    degraded: list.filter((a) => a.status === "degraded").length,
    silent: list.filter((a) => a.status === "silent").length,
    versions: [...new Set(list.map((a) => a.version).filter((v): v is string => !!v))].sort(),
    lastSeen: list.map((a) => a.last_seen).filter((t): t is string => !!t).sort().pop(),
  })).sort((a, b) => Number(a.silent === a.agents) - Number(b.silent === b.agents) || a.cluster.localeCompare(b.cluster));
}

export function AgentsTab({ api, range, tick }: { api: ObservabilityApi; range: string; tick: number }) {
  const { data, error } = usePageData(() => api.agents(), [api, tick]);
  const [open, setOpen] = useState<ObsAgent | null>(null);
  const [filter, setFilter] = useUrlFilter("agents", { cluster: "" });
  const summary = useMemo(() => clusterHealth(data?.agents ?? []), [data]);
  if (error) return <div className="notice">{error}</div>;
  if (!data) return <Skeleton />;
  const now = new Date(data.generated_at).getTime();
  // A cluster none of whose agents report is listed once above, not agent by
  // agent, unless it is the one picked.
  const gone = new Set(summary.filter((c) => c.silent === c.agents).map((c) => c.cluster));
  const shown = data.agents
    .filter((a) => filter.cluster ? a.cluster === filter.cluster : !gone.has(a.cluster))
    .sort((a, b) => SEVERITY[a.status] - SEVERITY[b.status] || a.cluster.localeCompare(b.cluster) || a.name.localeCompare(b.name));
  const count = (status: ObsAgentStatus) => shown.filter((a) => a.status === status).length;
  const overBudget = shown.filter((a) => a.memory_bytes !== null && a.memory_bytes > a.memory_budget_bytes).length;
  const unsupported = shown.filter((a) => a.modules.some((m) => m.state === "unsupported")).length;
  return <div className="obs-agents manage-obs-stack">
    <section className="agent-install-card">
      <div className="manage-obs-head"><div><h3>Clusters</h3><p>Every cluster whose agents reported in the last 24 hours. Pick one to see only its agents.</p></div></div>
      {!summary.length ? <p className="muted obs-empty">No agent has reported in the last 24 hours.</p> :
      <div className="table-wrap aira-analytics-table-shell"><table className="aira-analytics-table obs-table">
        <thead><tr><th>Cluster</th><th>Status</th><th className="num">Agents</th><th className="num">Healthy</th><th className="num">Degraded</th><th className="num">Silent</th><th>Version</th><th>Last report</th></tr></thead>
        <tbody>{summary.map((c) => {
          const state = c.silent === c.agents ? "silent" : c.silent || c.degraded ? "degraded" : "healthy";
          return <tr key={c.cluster} className={filter.cluster === c.cluster ? "is-selected" : ""}>
            <td><button type="button" className="obs-link" onClick={() => setFilter({ cluster: filter.cluster === c.cluster ? "" : c.cluster })}>{c.cluster}</button></td>
            <td><span className={`obs-agent-status is-${state}`}>{state === "silent" ? "Not reporting" : state === "degraded" ? "Needs attention" : "Healthy"}</span></td>
            <td className="num">{c.agents}</td>
            <td className="num">{c.healthy}</td>
            <td className={`num${c.degraded ? " is-warn" : ""}`}>{c.degraded}</td>
            <td className={`num${c.silent ? " is-bad" : ""}`}>{c.silent}</td>
            <td>{c.versions.join(", ") || "-"}</td>
            <td>{ago(c.lastSeen, now)}</td>
          </tr>;
        })}</tbody>
      </table></div>}
    </section>
    <section className="agent-install-card">
      <div className="manage-obs-head">
        <div><h3>Agents</h3><p>{filter.cluster ? `The agents on ${filter.cluster}.` : gone.size ? `Clusters that are not reporting at all are left out; pick one above to see its agents.` : "Problems first."}</p></div>
        <label className="obs-select"><span>Cluster</span>
          <select aria-label="Cluster" value={filter.cluster} onChange={(event) => setFilter({ cluster: event.target.value })}>
            <option value="">All reporting clusters</option>
            {summary.map((c) => <option key={c.cluster} value={c.cluster}>{c.cluster}</option>)}
          </select>
        </label>
      </div>
      <div className="card-grid obs-stats">
        <Stat label="Silent" value={String(count("silent"))} state={count("silent") ? "bad" : undefined} note="No report for 5 minutes" />
        <Stat label="Degraded" value={String(count("degraded"))} state={count("degraded") ? "warn" : undefined} note={`Problems in the last ${data.window}`} />
        <Stat label="Healthy" value={String(count("healthy"))} />
        <Stat label="Over memory budget" value={`${overBudget} of ${shown.length}`} state={overBudget ? "warn" : undefined} note="A target, not a fault" />
      </div>
      {unsupported > 0 && <p className="muted obs-agents-note">Profiling is not supported on {unsupported} {unsupported === 1 ? "node" : "nodes"} with a kernel older than 5.10. Those show n/a and do not count as a problem.</p>}
      {!shown.length ? <p className="muted obs-empty">No agent to show.</p> :
      <Paged rows={shown} reset={JSON.stringify(filter)}>{(page, pager) => <><div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table">
          <thead><tr><th>Status</th><th>Agent</th><th>Cluster</th><th>Last seen</th><th className="num" title="Millicores: 1000m is one CPU core">CPU (millicores)</th><th className="num">Memory</th><th className="num">Series</th><th className="num">Sent</th><th>Slowest collector</th><th>Modules</th></tr></thead>
          <tbody>{page.map((a) => {
            const over = a.memory_bytes !== null && a.memory_bytes > a.memory_budget_bytes;
            return <tr key={`${a.cluster}/${a.name}`}>
              <td className={STATUS_STATE[a.status]}><span className={`obs-agent-status is-${a.status}`}>{STATUS_LABEL[a.status]}</span>{a.problems.map((p) => <small key={p} className="muted obs-block">{p}</small>)}</td>
              <td><button type="button" className="obs-link" onClick={() => setOpen(a)}>{a.name}</button><small className="muted obs-block">{a.role === "cluster" ? "Cluster agent" : "Node agent"}{a.version ? ` · ${a.version}` : ""}{a.started_at ? ` · started ${ago(a.started_at, now)}` : ""}</small></td>
              <td>{a.cluster}</td>
              <td>{ago(a.last_seen, now)}</td>
              <td className={`num${a.cpu_cores !== null && a.cpu_cores > BUSY_CORES ? " is-warn" : ""}`}>{a.cpu_cores === null ? "-" : <span title={`${(a.cpu_cores).toFixed(3)} CPU cores`}>{millicores(a.cpu_cores)}</span>}</td>
              <td className={`num${over ? " is-warn" : ""}`}>{a.memory_bytes === null ? "-" : bytes(a.memory_bytes)}</td>
              <td className="num">{a.series === null ? "-" : fixed(a.series, 0)}</td>
              <td className="num">{a.export_bytes_per_second === null ? "-" : rate(a.export_bytes_per_second)}</td>
              <td className={a.slowest_seconds !== null && a.slowest_seconds > SLOW_SECONDS ? "is-warn" : ""}>{a.slowest_collector ? `${a.slowest_collector} ${fixed(a.slowest_seconds ?? 0, 2)} s` : "-"}</td>
              <td><Modules agent={a} /></td>
            </tr>;
          })}</tbody>
        </table>
      </div>{pager}</>}</Paged>}
    </section>
    {open && <AgentPanel api={api} agent={open} range={range} tick={tick} now={now} onClose={() => setOpen(null)} />}
  </div>;
}
