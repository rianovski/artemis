import { HostShares } from "./ObservabilityHostShares.tsx";
import { useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type {
  ObservabilityApi,
  ObsDeployments,
  ObsHost,
  ObsHosts,
  ObsProcesses,
  ObsSlos,
  ObsWorkspace,
} from "../api/observability.ts";
import { Meter, Stat, TimeChart, bytes, ms, pct, rps, usePageData, LoadError } from "./observabilityShared.tsx";
import { HostPanel, HostStats } from "./ObservabilityInfra.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { Badge, InfoTip, Segmented } from "./observabilityKit.tsx";
import { FULL_SOON_DAYS } from "../domain/observabilityHost.ts";
import { deployLanes, deployVerdict, isSteady, type DeployVerdict, type VersionStep } from "../domain/deployLanes.ts";
import { rangeBounds } from "../domain/observabilityQuery.ts";
import { processTracer, sortProcesses, type ProcessSort } from "../domain/processList.ts";
import { groupHosts, hostHealth, sortHosts, type HostHealth, type HostSort } from "../domain/hostList.ts";
import { hostPlatform } from "../domain/hostPlatform.ts";
import { CloudLogo, KubeMark, TechLogo } from "./infraBrand.tsx";
import { processTech, processTechCounts } from "../domain/imageTech.ts";
import { Paged } from "../components/Pager.tsx";

// Observability phase 4: hosts, profiling, deployments, SLOs (error tracking moved to ObservabilityExplorers).

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

/** Error counts as bars, at most 30 so each one reads (Datadog's issue trend). */
export function Spark({ points }: { points: Array<{ t: number; v: number }> }) {
  const size = Math.max(1, Math.ceil(points.length / 30));
  const bars = Array.from({ length: Math.ceil(points.length / size) }, (_, i) => points.slice(i * size, (i + 1) * size).reduce((sum, p) => sum + p.v, 0));
  const max = Math.max(1, ...bars);
  return <span className="obs-spark" aria-hidden="true">{bars.map((v, i) => <span key={i} style={{ height: `${v ? Math.max(12, (v / max) * 100) : 0}%` }} />)}</span>;
}

// --- Hosts ---

const heat = (value: number | null) => (value === null ? "" : value >= 90 ? " is-bad" : value >= 75 ? " is-warn" : "");

function rate(value: number | null): string {
  if (value === null) return "-";
  if (value >= 1 << 20) return `${(value / (1 << 20)).toFixed(1)} MiB/s`;
  return `${Math.round(value / 1024)} KiB/s`;
}

function uptime(seconds: number | null): string {
  if (seconds === null) return "-";
  const days = Math.floor(seconds / 86400);
  return days >= 1 ? `${days} d` : `${Math.round(seconds / 3600)} h`;
}

const hostState = hostHealth;
type HostFilter = { q?: string; state?: HostHealth; sort?: HostSort; dir?: 1 | -1; group?: "pool" };

function HostSortHead({ id, label, f, onFilter, num = true }: { id: HostSort; label: string; f: HostFilter; onFilter: (f: HostFilter) => void; num?: boolean }) {
  const on = f.sort === id, dir = f.dir ?? (id === "name" ? 1 : -1);
  // Third click goes back to the default: worst first.
  const next = (): HostFilter => !on ? { ...f, sort: id, dir: id === "name" ? 1 : -1 } : dir === (id === "name" ? 1 : -1) ? { ...f, dir: id === "name" ? -1 : 1 } : { ...f, sort: undefined, dir: undefined };
  return <th className={num ? "num" : undefined} aria-sort={on ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={() => onFilter(next())}>{label}<span className="obs-svc-arrow" aria-hidden="true">{on && dir > 0 ? "▲" : "▼"}</span></button></th>;
}

const HOST_STATES: ReadonlyArray<readonly ["" | "bad" | "warn" | "ok" | "idle", string]> = [["", "All"], ["bad", "Critical"], ["warn", "Warning"], ["ok", "Healthy"], ["idle", "No data"]];

export function HostsTab({ api, workspace, range, tick }: TabProps) {
  const [open, setOpen] = useState<string | null>(null);
  const [folded, setFolded] = useState<ReadonlySet<string>>(new Set());
  const [filter, setFilter] = useUrlFilter<HostFilter>("hosts", {});
  const nav = useObsNav();
  const { data, error } = usePageData<ObsHosts>(() => api.hosts(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  // A group of VMs or Windows Servers has no pods, pools or Kubernetes nodes to show.
  const kube = !workspace.platform;
  const noun = workspace.platform === "windows" ? "server" : workspace.platform ? "VM" : "host";
  const nouns = workspace.platform === "windows" ? "Servers" : workspace.platform ? "VMs" : "Hosts";
  const columns = 5 + (workspace.platform !== "windows" ? 1 : 0) + (kube ? 1 : 0);
  if (!data.hosts.length) return <div className="obs-empty-state">
    <p><strong>No {noun} has reported yet.</strong></p>
    <p className="muted">{kube ? "Hosts show once the agent on this workspace's cluster sends metrics." : `Each ${noun} shows here within a minute of running the install line.`}</p>
  </div>;
  const needle = (filter.q ?? "").trim().toLowerCase();
  const shown = sortHosts(data.hosts.filter((h) => (!filter.state || hostState(h) === filter.state) && (!needle || [h.node, h.kernel ?? "", hostPlatform(h.node, h.kernel).pool ?? ""].some((v) => v.toLowerCase().includes(needle)))), filter.sort, filter.dir);
  const counts = new Map<string, number>();
  for (const h of data.hosts) counts.set(hostState(h), (counts.get(hostState(h)) ?? 0) + 1);
  const poolOf = (h: ObsHost) => { const p = hostPlatform(h.node, h.kernel); return p.pool ?? p.cloudLabel; };
  const pooled = data.hosts.some((h) => hostPlatform(h.node, h.kernel).pool);
  const groups = pooled && filter.group === "pool" ? groupHosts(shown, poolOf) : null;
  const fold = (key: string) => setFolded((prev) => { const next = new Set(prev); if (!next.delete(key)) next.add(key); return next; });
  const hostRow = (host: ObsHost) => {
          const overloaded = host.load1 !== null && !!host.cores && host.load1 > host.cores;
          const platform = hostPlatform(host.node, host.kernel || (host.platform === "windows" ? "windows" : ""));
          const fullSoon = host.disk_full_days != null && host.disk_full_days < FULL_SOON_DAYS ? " is-bad" : host.disk_full_days != null && host.disk_full_days < 30 ? " is-warn" : "";
          return <tr key={host.node} className={`obs-row-open obs-k8s-row is-${hostState(host) === "bad" ? "failed" : hostState(host) === "warn" ? "pending" : "running"}`} onClick={() => (nav ? nav.open({ kind: "node", name: host.node }) : setOpen(host.node))}>
            <td data-sort={host.node}><span className={`obs-health-dot is-${hostState(host)}`} /><span className="obs-host-cloud" title={platform.cloudLabel}><CloudLogo cloud={platform.cloud} size={18} /></span><strong className="obs-host-name" title={host.node}><EntityLink entity={{ kind: "node", name: host.node }}>{platform.shortName}</EntityLink></strong><small className="muted obs-block obs-host-meta" title={host.kernel || undefined}>{[platform.os, platform.pool ? `pool ${platform.pool}` : null, platform.region, host.uptime_seconds !== null ? `up ${uptime(host.uptime_seconds)}` : null].filter(Boolean).join(" · ") || "-"}</small></td>
            <td className={`num${heat(host.cpu_pct)}`} data-sort={host.cpu_pct ?? ""}><Meter value={host.cpu_pct} />{pct(host.cpu_pct)}<small className={`muted obs-block${overloaded ? " is-warn" : ""}`}>{host.cores ?? "-"} core{host.load1 !== null && ` · load ${host.load1.toFixed(2)}`}</small></td>
            <td className={`num${heat(host.memory_pct)}`} data-sort={host.memory_pct ?? ""}><Meter value={host.memory_pct} />{pct(host.memory_pct)}<small className="muted obs-block">{bytes(host.memory_total_bytes)}</small></td>
            <td className={`num${heat(host.disk_pct)}`} data-sort={host.disk_pct ?? ""}><Meter value={host.disk_pct} />{pct(host.disk_pct)}<small className={`muted obs-block${fullSoon}`}>{host.disk_full_days == null ? "not filling" : `full in ${host.disk_full_days < 1 ? "< 1 d" : `${Math.round(host.disk_full_days)} d`}`}</small></td>
            <td className="num" data-sort={host.net_rx_bytes_per_sec ?? ""}><span title="In">↓ {rate(host.net_rx_bytes_per_sec)}</span><small className="muted obs-block" title="Out">↑ {rate(host.net_tx_bytes_per_sec)}</small></td>
            {workspace.platform !== "windows" && <td className={`num${host.tcp_retrans_pct !== null && host.tcp_retrans_pct > 1 ? " is-warn" : ""}`}>{host.tcp_retrans_pct === null ? "-" : `${host.tcp_retrans_pct.toFixed(2)}%`}</td>}
            {kube && <td className="num">{host.pods > 0 ? <span className="obs-web-agent-row obs-host-pods" title="Kubernetes pods on this host"><KubeMark size={14} />{host.pods}</span> : host.pods}</td>}
          </tr>;
  };
  return <div className="obs-page">
    <HostStats hosts={data} kube={kube} label={nouns} />
    <div className="obs-chart-grid">
      <TimeChart title="CPU per host" hint="%" series={data.cpu} rangeKey={data.range} format={(value) => `${Math.round(value)}%`} />
      <TimeChart title="Memory per host" hint="% used" series={data.memory} rangeKey={data.range} format={(value) => `${Math.round(value)}%`} />
    </div>
    <div className="obs-section-head"><h3>{nouns} <span className="obs-tab-count">{shown.length === data.hosts.length ? data.hosts.length : `${shown.length} of ${data.hosts.length}`}</span></h3><small className="muted">{kube ? "Click a host for its pods and charts." : workspace.platform === "windows" ? "Click a server for its charts, IIS sites, services and Event Log." : "Click a VM for its charts, processes and containers."}</small></div>
    <div className="obs-filter-bar obs-host-filter">
      <input type="search" className="obs-filter" aria-label="Filter hosts" placeholder={kube ? "Filter by host, pool or kernel" : `Filter by ${noun} or OS`} value={filter.q ?? ""} onChange={(e) => setFilter({ ...filter, q: e.target.value || undefined })} />
      <div className="obs-state-pills" role="group" aria-label="Host health">
        {HOST_STATES.filter(([id]) => !id || counts.get(id)).map(([id, label]) => <button key={id || "all"} type="button" aria-pressed={(filter.state ?? "") === id} className={`obs-state-pill${id ? ` is-${id}` : ""}${(filter.state ?? "") === id ? " is-on" : ""}`}
          onClick={() => setFilter({ ...filter, state: id || undefined })}>{id && <span className={`obs-health-dot is-${id}`} aria-hidden="true" />}{label}<span className="obs-state-count">{id ? counts.get(id) : data.hosts.length}</span></button>)}
      </div>
      {pooled && <button type="button" className={`obs-state-pill obs-group-toggle${groups ? " is-on" : ""}`} aria-pressed={!!groups} onClick={() => setFilter({ ...filter, group: groups ? undefined : "pool" })}>Group by pool</button>}
    </div>
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table obs-hosts-table obs-k8s-pods" data-own-filter="">
        <thead><tr><HostSortHead id="name" label={kube ? "Host" : workspace.platform === "windows" ? "Server" : "VM"} f={filter} onFilter={setFilter} num={false} /><HostSortHead id="cpu" label="CPU" f={filter} onFilter={setFilter} /><HostSortHead id="memory" label="Memory" f={filter} onFilter={setFilter} /><HostSortHead id="disk" label="Disk" f={filter} onFilter={setFilter} /><HostSortHead id="net" label="Network" f={filter} onFilter={setFilter} />{workspace.platform !== "windows" && <HostSortHead id="retrans" label="TCP retrans" f={filter} onFilter={setFilter} />}{kube && <HostSortHead id="pods" label="Pods" f={filter} onFilter={setFilter} />}</tr></thead>
        <tbody>{!shown.length && <tr><td colSpan={columns} className="muted obs-empty">No {noun} matches this filter.</td></tr>}
          {groups ? groups.flatMap((g) => [
            <tr key={`group:${g.key}`} className="obs-host-group">
              <td colSpan={columns}>
                <button type="button" className="obs-host-group-head" aria-expanded={!folded.has(g.key)} onClick={() => fold(g.key)}>
                  <span className="obs-host-group-caret" aria-hidden="true">▾</span>
                  <span className={`obs-health-dot is-${g.health}`} aria-hidden="true" />
                  <strong>{g.key}</strong>
                  <span className="obs-state-count">{g.hosts.length}</span>
                  <span className="muted obs-host-group-stats">CPU avg {pct(g.cpuPct)} · memory avg {pct(g.memoryPct)}{kube && ` · ${g.pods} pods`}</span>
                </button>
              </td>
            </tr>,
            ...(folded.has(g.key) ? [] : g.hosts.map(hostRow)),
          ]) : shown.map(hostRow)}
        </tbody>
      </table>
    </div>
    {open && <HostPanel api={api} workspace={workspace} range={range} tick={tick} host={open} hosts={data} onClose={() => setOpen(null)} />}
    <p className="muted">{kube ? "Hosts are the nodes this workspace's pods run on, plus machines (VMs) whose agent is registered to this workspace." : `Every ${noun} whose agent joined this group.`} Disk is the {kube ? "host" : noun}'s fullest {workspace.platform === "windows" ? "volume" : "filesystem"}; "full in" extrapolates the last 6 hours of the one filling fastest.</p>
  </div>;
}

// --- Processes ---

// Phase 12.5: Datadog's live process list. Each agent reports its node's 30
// busiest and 30 largest processes every 30 s, arguments masked.

function age(startedAt: number | null): string {
  if (startedAt === null) return "-";
  const seconds = Date.now() / 1000 - startedAt;
  if (seconds < 3600) return `${Math.max(1, Math.round(seconds / 60))} min`;
  if (seconds < 86400) return `${Math.round(seconds / 3600)} h`;
  return `${Math.round(seconds / 86400)} d`;
}

type ProcFilter = { node?: string; q?: string; sort?: ProcessSort; dir?: 1 | -1; tech?: string };

/** Column head that sorts the process list; a second click flips the direction. CPU descending is the default and stays out of the URL. */
function ProcSortHead({ id, label, f, onFilter, num = true }: { id: ProcessSort; label: string; f: ProcFilter; onFilter: (f: ProcFilter) => void; num?: boolean }) {
  const natural = id === "name" ? 1 : -1;
  const on = (f.sort ?? "cpu") === id, dir = f.dir ?? natural;
  const next = (): ProcFilter => {
    const d = on ? (dir === 1 ? -1 : 1) : natural;
    return { ...f, sort: id === "cpu" ? undefined : id, dir: d === natural ? undefined : d };
  };
  return <th className={num ? "num" : undefined} aria-sort={on ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={() => onFilter(next())}>{label}<span className="obs-svc-arrow" aria-hidden="true">{on && dir > 0 ? "▲" : "▼"}</span></button></th>;
}

export function ProcessesTab({ api, workspace, tick }: TabProps) {
  const [state, setState] = useUrlFilter<ProcFilter>("processes", {});
  const { data, error } = usePageData<ObsProcesses>(() => api.processes(workspace.cluster, workspace.project, state.node), [api, workspace.cluster, workspace.project, state.node, tick]);
  const rows = useMemo(() => {
    if (!data) return [];
    const needle = (state.q ?? "").trim().toLowerCase();
    const found = data.processes.filter((p) => (!state.tech || (processTech(p.name)?.key ?? "other") === state.tech)
      && (!needle || [p.name, p.command, p.user, p.pod, p.namespace, p.node].some((v) => v.toLowerCase().includes(needle))));
    return sortProcesses(found, state.sort, state.dir);
  }, [data, state.q, state.sort, state.dir, state.tech]);
  const techs = useMemo(() => (data ? processTechCounts(data.processes) : []), [data]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const hosts = data.counts.map((c) => c.node);
  const total = data.counts.reduce((sum, c) => sum + c.count, 0);
  const topCpu = data.processes.reduce<typeof data.processes[number] | null>((top, p) => ((p.cpu_pct ?? -1) > (top?.cpu_pct ?? -1) ? p : top), null);
  const topMemory = data.processes.reduce<typeof data.processes[number] | null>((top, p) => ((p.rss_bytes ?? -1) > (top?.rss_bytes ?? -1) ? p : top), null);
  const perHost = new Map<string, number>();
  for (const p of data.processes) perHost.set(p.node, (perHost.get(p.node) ?? 0) + (p.cpu_pct ?? 0));
  const busiest = [...perHost.entries()].sort((a, b) => b[1] - a[1])[0];
  return <div className="obs-page">
    {data.processes.length > 0 && <div className="card-grid obs-stats">
      <Stat label="Processes" value={total.toLocaleString("en-GB")} note={`on ${data.counts.length} hosts · ${data.processes.length.toLocaleString("en-GB")} busiest listed`} />
      <Stat label="Most CPU" value={topCpu?.cpu_pct == null ? "-" : `${topCpu.cpu_pct.toFixed(0)}%`} note={topCpu ? `${topCpu.name} on ${topCpu.pod || topCpu.node}` : undefined} state={(topCpu?.cpu_pct ?? 0) >= 200 ? "warn" : undefined} />
      <Stat label="Most memory" value={bytes(topMemory?.rss_bytes ?? null)} note={topMemory ? `${topMemory.name} on ${topMemory.pod || topMemory.node}` : undefined} />
      <Stat label="Busiest host" value={busiest ? `${(busiest[1] / 100).toFixed(busiest[1] >= 1000 ? 0 : 1)} cores` : "-"} note={busiest ? `${busiest[0]} · used by its listed processes (100% = 1 core)` : undefined} />
    </div>}
    <HostShares processes={data.processes} onHost={(node) => setState({ ...state, node })} onProgram={(node, q) => setState({ ...state, node, q })} />
    <div className="obs-filter-bar obs-profile-controls">
      <label><span>Host</span>
        <select aria-label="Host" value={state.node ?? ""} onChange={(e) => setState({ ...state, node: e.target.value || undefined })}>
          <option value="">All hosts</option>
          {hosts.map((name) => <option key={name} value={name}>{name}</option>)}
        </select>
      </label>
      <label><span>Sort by</span>
        <select aria-label="Sort by" value={state.sort ?? "cpu"} onChange={(e) => setState({ ...state, sort: e.target.value === "cpu" ? undefined : e.target.value as ProcessSort, dir: undefined })}>
          <option value="cpu">CPU</option>
          <option value="memory">Memory</option>
          <option value="threads">Threads</option>
          <option value="age">Running longest</option>
          <option value="name">Name</option>
        </select>
      </label>
      <input type="search" className="obs-filter" aria-label="Filter processes" placeholder="Filter by name, command, user or pod" value={state.q ?? ""} onChange={(e) => setState({ ...state, q: e.target.value || undefined })} />
    </div>
    {techs.length > 1 && <div className="obs-state-pills obs-tech-pills" role="group" aria-label="Processes by technology">
      <button type="button" aria-pressed={!state.tech} className={`obs-state-pill${!state.tech ? " is-on" : ""}`} onClick={() => setState({ ...state, tech: undefined })}>All listed<span className="obs-state-count">{data.processes.length}</span></button>
      {techs.map((t) => <button key={t.key} type="button" aria-pressed={state.tech === t.key} className={`obs-state-pill${state.tech === t.key ? " is-on" : ""}`} onClick={() => setState({ ...state, tech: state.tech === t.key ? undefined : t.key })}>
        {t.key === "other" ? <span className="obs-pod-image-mark is-plain" aria-hidden="true" /> : <TechLogo tech={t.key} size={14} />}{t.label}<span className="obs-state-count">{t.count}</span>
      </button>)}
    </div>}
    {!data.processes.length ? <p className="muted obs-empty">No host of this workspace reports processes yet. Agents from version shadow.79 send them.</p> :
      <Paged rows={rows} reset={JSON.stringify(state)}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table" data-own-filter="">
          <thead><tr><ProcSortHead id="name" label="Process" f={state} onFilter={setState} num={false} /><th>Host</th><th>User</th><th>Pod</th><ProcSortHead id="cpu" label="CPU" f={state} onFilter={setState} /><ProcSortHead id="memory" label="Memory" f={state} onFilter={setState} /><ProcSortHead id="threads" label="Threads" f={state} onFilter={setState} /><ProcSortHead id="age" label="Running for" f={state} onFilter={setState} num={false} /></tr></thead>
          <tbody>{!rows.length && <tr><td colSpan={8} className="muted obs-empty">No process matches this filter.</td></tr>}{page.map((p) => <tr key={`${p.node}-${p.pid}`}>
            <td><span className="obs-proc-cell">{(() => { const t = processTech(p.name); return t ? <span className="obs-proc-mark" title={t.label}><TechLogo tech={t.key} size={22} /></span> : <span className="obs-proc-mark is-plain" aria-hidden="true" />; })()}<span className="obs-proc-text"><span className="obs-proc-name"><strong>{p.name}</strong> <small className="muted">PID {p.pid}</small>{(() => { const t = processTracer(p.command); return t && <span className={`obs-chip obs-tracer-chip is-${t.key}`} title={`Loads the ${t.label} agent: its requests carry a trace id`}>{t.label}</span>; })()}</span><small className="muted obs-block obs-command" title={p.command}>{p.command}</small></span></span></td>
            <td className="obs-ident" title={p.node}><EntityLink entity={{ kind: "node", name: p.node }} /></td>
            <td>{p.user || "-"}</td>
            <td className="obs-ident" title={p.pod || undefined}>{p.pod ? <><EntityLink entity={{ kind: "pod", namespace: p.namespace ?? "", name: p.pod }} code /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: p.namespace ?? "" }} /></small></> : <span className="muted">host</span>}</td>
            <td className={`num${heat(p.cpu_pct)}`}>{p.cpu_pct === null ? "-" : `${p.cpu_pct.toFixed(1)}%`}</td>
            <td className="num">{bytes(p.rss_bytes)}</td>
            <td className="num">{p.threads ?? "-"}</td>
            <td>{age(p.started_at)}</td>
          </tr>)}</tbody>
        </table>
      </div>{pager}</>}</Paged>}
    <p className="muted">Per host: the 30 processes using the most CPU and the 30 using the most memory, refreshed every 30 seconds. CPU is a share of one core; credentials in arguments are masked. {data.counts.length > 0 && `${data.counts.reduce((sum, c) => sum + c.count, 0).toLocaleString("en-GB")} processes run on ${data.counts.length} hosts in all.`}</p>
  </div>;
}

// --- Deployments ---

const signed = (v: number, unit: string, digits = 1) => `${v > 0 ? "+" : v < 0 ? "−" : "±"}${Math.abs(v).toFixed(digits)}${unit}`;

/** The last deploy against the version it replaced, as before and after. */
function Verdict({ verdict: { version, before, worse, errors, p95 } }: { verdict: DeployVerdict }) {
  const side = (label: string, pair: [number, number] | null, format: (v: number) => string) => pair &&
    <span className="obs-deploy-delta"><span className="muted">{label}</span> {format(pair[0])} <span aria-label="to">→</span> <strong className={worse && pair[1] > pair[0] ? "is-up" : undefined}>{format(pair[1])}</strong></span>;
  return <span className="obs-deploy-verdict" title={`${version} against ${before}`}>{side("Errors", errors, pct)}{side("p95", p95, ms)}</span>;
}

/** One lane per service: each version with its change against the one it replaced and a bar for when it ran in the range. */
function DeployLanes({ data }: { data: ObsDeployments }) {
  const generated = Date.parse(data.generated_at) || Date.now();
  const bounds = rangeBounds(data.range, generated / 1000);
  const fromMs = bounds ? bounds.from * 1000 : Math.min(...data.versions.map((v) => Date.parse(v.first_seen) || generated));
  const toMs = bounds ? bounds.to * 1000 : generated;
  const lanes = deployLanes(data.versions, fromMs, toMs);
  const span = toMs - fromMs;
  const tickText = (t: number) => new Date(t).toLocaleString("en-GB", span > 36 * 3_600_000 ? { day: "2-digit", month: "short" } : { hour: "2-digit", minute: "2-digit" });
  const ticks = [0, 25, 50, 75, 100].map((p) => ({ p, text: p === 100 && toMs >= generated - 60_000 ? "now" : tickText(fromMs + (span * p) / 100) }));
  const ran = (v: (typeof lanes)[number]["versions"][number]) => {
    const start = v.deployed ? clock(v.first_seen) : "before this range";
    const quiet = toMs - (Date.parse(v.last_seen) || toMs) > 10 * 60_000;
    return quiet ? `First seen ${start}, no spans since ${clock(v.last_seen)}` : `First seen ${start}, still sending spans`;
  };
  const steady = lanes.filter(isSteady);
  const row = (v: VersionStep, current: boolean, named: boolean) => <li key={`${v.service}/${v.version}`} className={`${v.regressed ? "is-regressed" : ""}${current ? " is-current" : ""}`}>
    <span className="obs-deploy-version">{named ? <><EntityLink entity={{ kind: "service", name: v.service }} className="obs-service-tag" /><code>{v.version}</code></>
      : <><code>{v.version}</code>{v.deployed && <Badge tone="info">new</Badge>}<small className="muted">{v.deployed ? clock(v.first_seen) : "before this range"}</small></>}</span>
    <span className="obs-deploy-track" role="img" aria-label={ran(v)} title={ran(v)}><span style={{ left: `${v.from}%`, width: `${Math.max(1, v.to - v.from)}%` }} /></span>
    <span className="obs-deploy-num" data-label="Requests">{v.requests === null ? "-" : Math.round(v.requests).toLocaleString("en-GB")}</span>
    <span data-label="Errors" className={`obs-deploy-num${v.error_pct !== null && v.error_pct >= 5 ? " is-bad" : v.error_pct !== null && v.error_pct >= 1 ? " is-warn" : ""}`}>{pct(v.error_pct)}
      {v.errorDelta !== null && <small className={v.errorDelta >= 1 ? "is-up" : v.errorDelta <= -1 ? "is-down" : "muted"}>{signed(v.errorDelta, " pt")}</small>}</span>
    <span className="obs-deploy-num" data-label="p95">{ms(v.p95_ms)}
      {v.p95Delta !== null && <small className={v.p95Delta > 0 && v.regressed ? "is-up" : v.p95Delta < 0 ? "is-down" : "muted"}>{signed(v.p95Delta, " ms", 0)}</small>}</span>
  </li>;
  return <div className="obs-deploy-lanes">
    <div className="obs-deploy-axis" aria-hidden="true">
      <span />
      <span className="obs-deploy-ticks">{ticks.map((t) => <span key={t.p} style={{ left: `${t.p}%` }}>{t.text}</span>)}</span>
      <span>Requests</span><span>Errors</span><span>p95</span>
    </div>
    {lanes.filter((l) => !isSteady(l)).map((lane) => { const verdict = deployVerdict(lane); return <section key={lane.service} className={`obs-deploy-lane${lane.regressed ? " is-regressed" : ""}`}>
      <header><EntityLink entity={{ kind: "service", name: lane.service }} className="obs-service-tag" />
        <span className="muted">{lane.versions.length} {lane.versions.length === 1 ? "version" : "versions"}</span>
        {lane.regressed && <span className="obs-chip is-warn">got worse after a deploy</span>}
        {verdict && <Verdict verdict={verdict} />}</header>
      <ol>{lane.versions.map((v, i) => row(v, i === 0, false))}</ol>
    </section>; })}
    {steady.length > 0 && <section className="obs-deploy-lane is-steady">
      <header><strong>No new version in this range</strong><span className="muted">{steady.length} {steady.length === 1 ? "service" : "services"}, busiest first</span></header>
      <ol>{steady.map((lane) => row(lane.versions[0]!, true, true))}</ol>
    </section>}
  </div>;
}

export function DeploymentsTab({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsDeployments>(() => api.deployments(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [view, setView] = useUrlFilter<{ v?: "table" }>("deployments", {});
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.versions.length) return <p className="muted obs-empty">No service sent traces in this range.</p>;
  const deployed = data.versions.filter((v) => v.deployed);
  const worse = deployLanes(data.versions, 0, 1).filter((l) => l.regressed);
  const latest = deployed.reduce<typeof deployed[number] | null>((top, v) => (!top || v.first_seen > top.first_seen ? v : top), null);
  const versionNote = "A version is the service.version its spans carry when the app sends one, otherwise its container image: the image tag, or a short digest when the image has no tag.";
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Deploys in range" value={String(deployed.length)} note="versions first seen" />
      <Stat label="Worse after a deploy" value={String(worse.length)} note={worse.length ? worse.map((l) => l.service).join(", ") : "errors and p95 held"} state={worse.length ? "warn" : undefined} />
      <Stat label="Serving traffic" value={String(data.versions.filter((v) => (v.requests ?? 0) > 0).length)} note={`of ${data.versions.length} versions seen`} />
      <Stat label="Versions with errors" value={String(data.versions.filter((v) => (v.error_pct ?? 0) >= 1).length)} note="1% of requests or more"
        state={data.versions.some((v) => (v.error_pct ?? 0) >= 5) ? "bad" : data.versions.some((v) => (v.error_pct ?? 0) >= 1) ? "warn" : undefined} />
    </div>
    <div className="obs-section">
      <div className="obs-table-toolbar">
        <Segmented label="Deployments view" value={view.v ?? "lanes"} onChange={(id) => setView({ v: id === "table" ? "table" : undefined })} options={[["lanes", "By service"], ["table", "Table"]]} />
        <span className="obs-toolbar-meta"><span>{data.versions.length} {data.versions.length === 1 ? "version" : "versions"}{latest ? ` · latest ${latest.service} ${latest.version} at ${clock(latest.first_seen)}` : " · no new version in this range"}</span><InfoTip text={versionNote} label="Where versions come from" /></span>
      </div>
      {view.v !== "table" ? <DeployLanes data={data} /> : <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>Service</th><th>Version</th><th className="num">Requests</th><th className="num">Error</th><th className="num">p95</th><th>First seen</th><th>Last seen</th></tr></thead>
          <tbody>{deployLanes(data.versions, 0, 1).flatMap((lane) => lane.versions).map((v) => <tr key={`${v.service}/${v.version}`}>
            <td><EntityLink entity={{ kind: "service", name: v.service }} className="obs-service-tag" /></td>
            <td><code>{v.version}</code>{v.deployed && <> <Badge tone="info">new</Badge></>}</td>
            <td className="num">{v.requests === null ? "-" : Math.round(v.requests).toLocaleString("en-GB")}</td>
            <td className={`num${v.error_pct !== null && v.error_pct >= 5 ? " is-bad" : v.error_pct !== null && v.error_pct >= 1 ? " is-warn" : ""}`}>{pct(v.error_pct)}</td>
            <td className="num">{ms(v.p95_ms)}</td>
            <td className="obs-nowrap">{v.deployed ? clock(v.first_seen) : "before this range"}</td>
            <td className="obs-nowrap">{clock(v.last_seen)}</td>
          </tr>)}</tbody>
        </table>
      </div>}
    </div>
    {data.traffic.length > 0 && <TimeChart title="Traffic per version" hint="requests/s" series={data.traffic} rangeKey={data.range} format={rps} />}
  </div>;
}

// --- SLO ---

export { SloTab } from "./ObservabilitySlo.tsx";
