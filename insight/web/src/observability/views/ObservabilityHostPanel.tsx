import { useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { rate as perSecond } from "../domain/rate.ts";
import type { ObservabilityApi, ObsHostDetail, ObsHosts, ObsProcesses, ObsSeries, ObsWorkloads, ObsWorkspace } from "../api/observability.ts";
import { hostUse } from "../domain/hostUse.ts";
import { FULL_SOON_DAYS, hostFindings, poolApmLine, type HostFinding, type HostTab } from "../domain/observabilityHost.ts";
import { workloadOfPod } from "../domain/observabilityEntity.ts";
import { CopyBlock, Meter, Stat, TimeChart, bytes, millicores, pct, serviceColor, sumSeries, usePageData } from "./observabilityShared.tsx";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { ConnectedTo, EntityLink, useObsNav } from "./observabilityEntity.tsx";

// Observability phase 13.7: a host complete. What it is, what is wrong with
// it and why, every disk, filesystem and interface, its processes and pods.

type Tab = HostTab;
type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick?: number; host: string; hosts: ObsHosts | null; onClose: () => void };

const rate = (b: number | null) => (b === null ? "-" : b < 1024 ? `${b.toFixed(0)} B/s` : b < 1048576 ? `${(b / 1024).toFixed(1)} KiB/s` : `${(b / 1048576).toFixed(1)} MiB/s`);
const perSec = (v: number | null) => (v === null ? "-" : v === 0 ? "0" : `${perSecond(v)}/s`);
const uptime = (s: number | null) => (s === null ? "-" : s >= 86400 ? `${Math.floor(s / 86400)} d ${Math.floor((s % 86400) / 3600)} h` : `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`);
const days = (d: number | null) => (d === null ? "not filling" : d < 1 ? `${Math.max(1, Math.round(d * 24))} h` : `${Math.round(d)} days`);
const MODE_LABEL: Record<string, string> = { user: "user", system: "system (kernel)", iowait: "I/O wait", steal: "steal (hypervisor)", irq: "interrupts", softirq: "soft interrupts", nice: "low priority" };

export function HostPanel({ api, workspace, range, host, onClose }: Props) {
  const [tab, setTab] = useState<Tab>("overview");
  const { data, error } = usePageData<ObsHostDetail>(() => api.hostDetail(workspace.cluster, workspace.project, range, host), [api, workspace.cluster, workspace.project, range, host]);
  // A group of VMs or Windows Servers has no pods: nothing to read for them.
  const kube = !workspace.platform;
  const workloads = usePageData<ObsWorkloads | null>(() => (kube ? api.workloads(workspace.cluster, workspace.project, range) : Promise.resolve(null)), [api, workspace.cluster, workspace.project, range, kube]);
  const pods = workloads.data?.pods.filter((p) => p.node === host) ?? [];
  const windows = data?.platform === "windows";
  const findings = useMemo(() => (data ? hostFindings(data, kube, windows) : []), [data, kube, windows]);
  const bad = findings.filter((f) => f.severity === "bad").length;
  const memPct = data?.memory_total_bytes && data.memory_used_bytes !== null ? (100 * data.memory_used_bytes) / data.memory_total_bytes : null;
  const tabs: Array<[Tab, string, number | undefined]> = [["overview", "Overview", findings.length || undefined], ["metrics", "Metrics", undefined],
    ["storage", "Storage", data?.filesystems.length], ["network", "Network", data?.interfaces.length]];
  if (data?.iis) tabs.push(["iis", "IIS", data.iis.sites.length]);
  if (windows) tabs.push(["services", "Services", data?.services?.length]);
  if (data?.containers?.length) tabs.push(["containers", "Docker", data.containers.length]);
  if (!windows) tabs.push(["processes", "Processes", undefined]);
  if (!windows && kube) tabs.push(["pods", "Pods", pods.length]);
  const noun = windows ? "Windows Server" : kube ? "Host" : "VM";
  return <SidePanel label={`${noun} ${host}`} onClose={onClose} header={<div><small className="muted">{noun}{data?.os ? ` · ${data.os}` : ""}</small><h3 className="obs-panel-title">{host}</h3>
    {data && <div className="obs-pod-badges">
      <span className="obs-chip">{data.cores ?? "-"} cores · {bytes(data.memory_total_bytes)}</span>
      <span className="obs-chip" title="Time since the machine booted">up {uptime(data.uptime_sec)}</span>
      {data.kernel && <span className="obs-chip" title={windows ? "Windows release" : "Kernel"}>{data.kernel}</span>}
      {bad > 0 && <span className="obs-chip is-bad">{bad} problem{bad > 1 ? "s" : ""}</span>}</div>}</div>}>
    <ConnectedTo items={[...new Set(pods.map((p) => p.namespace))].slice(0, 5).map((ns) => ({ label: "Namespace", entity: { kind: "namespace" as const, name: ns } }))} />
    <Tabs value={tab} onChange={setTab} label="Host" tabs={tabs} />
    {error ? <p className="muted obs-empty">{error === "host not found" ? (kube ? "This host does not run this workspace's pods or report as it in this range." : `This ${noun.toLowerCase()} has not reported in this range.`) : error}</p> : !data ? <Skeleton lines={8} /> : <div className="obs-page">
      {tab === "overview" && <>
        <div className="card-grid obs-stats">
          <Stat label="CPU" value={pct(data.cpu_pct)} note={windows ? `${data.cores ?? "-"} cores` : `I/O wait ${pct(data.iowait_pct)} · steal ${pct(data.steal_pct)}`} state={data.cpu_pct !== null && data.cpu_pct >= 85 ? "warn" : undefined}
            trend={trendOf(data.cpu_modes.filter((s) => s.name !== "iowait" && s.name !== "steal"))} />
          <Stat label="Memory" value={pct(memPct)} note={`${bytes(data.memory_used_bytes)} used · ${bytes(data.memory_cached_bytes)} cache`} state={memPct !== null && memPct >= 90 ? "warn" : undefined} trend={trendOf(data.memory.filter((s) => s.name === "used"))} />
          {windows ? <>
            <Stat label="Processor queue" value={data.load1 === null ? "-" : data.load1.toFixed(0)} note={`threads waiting for ${data.cores ?? "?"} cores`} state={data.load1 !== null && data.cores ? (data.load1 > 2 * data.cores ? "warn" : undefined) : undefined} />
            <Stat label="Processes" value={data.processes == null ? "-" : String(data.processes)} note={`${data.threads ?? "-"} threads`} />
          </> : <>
            <Stat label="Load (1/5/15 min)" value={data.load1 === null ? "-" : data.load1.toFixed(2)} note={`${data.load5?.toFixed(2) ?? "-"} · ${data.load15?.toFixed(2) ?? "-"} on ${data.cores ?? "?"} cores`} trend={trendOf(data.load.filter((s) => s.name !== "cores"))} />
            <Stat label="OOM kills" value={data.oom_kills === null ? "-" : String(data.oom_kills)} note="processes killed for memory in range" state={data.oom_kills ? "bad" : undefined} />
          </>}
        </div>
        <section className="obs-section"><h4>What needs attention</h4><HostFindings findings={findings} onTab={setTab} tabs={tabs} /></section>
        {!windows && kube && pods.length > 0 && <HostUseCard data={data} pods={pods} />}
        {windows ? <section className="obs-section"><h4>At a glance</h4>
          <dl className="obs-kv">
            <dt>Context switches</dt><dd>{data.context_switches_per_sec === null ? "-" : `${Math.round(data.context_switches_per_sec).toLocaleString("en-GB")}/s`}</dd>
            <dt>Fullest volume</dt><dd>{(() => { const f = [...data.filesystems].sort((a, b) => (b.used_pct ?? 0) - (a.used_pct ?? 0))[0]; return f ? `${f.mountpoint} ${pct(f.used_pct)} · ${days(f.days_to_full)}` : "-"; })()}</dd>
            <dt>IIS</dt><dd>{data.iis ? `${data.iis.sites.length} site${data.iis.sites.length === 1 ? "" : "s"}, ${data.iis.pools.length} application pool${data.iis.pools.length === 1 ? "" : "s"}` : "not installed"}</dd>
            <dt>Watched services</dt><dd>{(data.services ?? []).filter((v) => v.state === "running").length} of {(data.services ?? []).length} running</dd>
          </dl>
        </section> : <section className="obs-section"><h4>At a glance</h4>
          <dl className="obs-kv">
            <dt>CPU pressure</dt><dd>{pct(data.cpu_pressure_pct)} <span className="muted">of the time a task waited for a CPU</span></dd>
            <dt>Memory pressure</dt><dd>{pct(data.memory_pressure_pct ?? null)} <span className="muted">of the time a task waited for memory</span></dd>
            <dt>I/O pressure</dt><dd>{pct(data.io_pressure_pct ?? null)} <span className="muted">of the time a task waited for disk</span></dd>
            <dt>Connection table</dt><dd>{pct(data.conntrack_pct ?? null)} <span className="muted">of the kernel's connection tracking table in use</span></dd>
            <dt>{windows ? "Page file" : "Swap"}</dt><dd>{data.swap_total_bytes ? `${bytes(data.swap_used_bytes ?? 0)} of ${bytes(data.swap_total_bytes)}` : "none configured"}</dd>
            <dt>TCP</dt><dd>{data.tcp_established ?? "-"} connections · {pct(data.retrans_pct)} retransmitted</dd>
            <dt>Open files</dt><dd>{data.files_open ?? "-"}{data.files_max ? ` of ${data.files_max}` : " (no system limit)"}</dd>
            <dt>Context switches</dt><dd>{data.context_switches_per_sec === null ? "-" : `${Math.round(data.context_switches_per_sec).toLocaleString("en-GB")}/s`}</dd>
            <dt>Fullest disk</dt><dd>{(() => { const f = [...data.filesystems].sort((a, b) => (b.used_pct ?? 0) - (a.used_pct ?? 0))[0]; return f ? `${f.mountpoint} ${pct(f.used_pct)} · ${days(f.days_to_full)}` : "-"; })()}</dd>
          </dl>
        </section>}
        <p className="muted">From the {windows ? "Windows performance counters (windows_exporter names)" : "node exporter metrics"} the agent collects on this machine, over the last 5 minutes unless a range is named.</p>
      </>}
      {tab === "metrics" && <HostCharts data={data} />}
      {tab === "storage" && <HostStorage data={data} />}
      {tab === "network" && <HostNetwork data={data} kube={kube} />}
      {tab === "iis" && data.iis && <HostIIS iis={data.iis} range={data.range} />}
      {tab === "services" && <HostServices services={data.services ?? []} />}
      {tab === "containers" && <HostContainers containers={data.containers ?? []} />}
      {tab === "processes" && <HostProcesses api={api} workspace={workspace} node={host} />}
      {tab === "pods" && kube && (!workloads.data ? <Skeleton lines={3} /> : !pods.length ? <p className="muted obs-empty">No workspace pods on this host.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Pod</th><th>Workload</th><th className="num">CPU</th><th className="num">Memory</th></tr></thead>
        <tbody>{[...pods].sort((a, b) => (b.memory_bytes ?? 0) - (a.memory_bytes ?? 0)).map((p) => <tr key={`${p.namespace}/${p.pod}`}>
          <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></small></td>
          <td><EntityLink entity={{ kind: "workload", namespace: p.namespace, name: workloadOfPod(p.pod, p.owner, p.owner_kind) }} /></td>
          <td className="num">{millicores(p.cpu_cores)}</td><td className="num">{bytes(p.memory_bytes)}</td></tr>)}</tbody>
      </table></div>)}
    </div>}
  </SidePanel>;
}

/** The points of a tile's trend; none while the charts are read or when nothing was measured. */
function trendOf(series: ObsSeries[]) {
  const points = sumSeries(series);
  return points.length > 1 ? points : undefined;
}

/** Where the machine's CPU and memory go: a part per workload, the rest of the machine's work, and what is free. */
function HostUseCard({ data, pods }: { data: ObsHostDetail; pods: ObsWorkloads["pods"] }) {
  const nav = useObsNav();
  const of = (value: (p: ObsWorkloads["pods"][number]) => number | null) => pods.map((p) => ({ workload: `${p.namespace}/${workloadOfPod(p.pod, p.owner, p.owner_kind)}`, value: value(p) }));
  const cores = data.cores && data.cpu_pct !== null ? (data.cpu_pct / 100) * data.cores : null;
  const rows = [
    { label: "CPU", amount: millicores, use: hostUse(of((p) => p.cpu_cores), cores, data.cores) },
    { label: "Memory", amount: bytes, use: hostUse(of((p) => p.memory_bytes), data.memory_used_bytes, data.memory_total_bytes) },
  ].filter((r) => r.use && r.use.parts.length > 0);
  if (!rows.length) return null;
  return <section className="card obs-host-shares obs-host-use">
    <div className="obs-chart-heading"><h3>Who uses this host</h3><small className="muted">of the whole machine</small></div>
    <div className="obs-host-shares-rows">{rows.map(({ label, amount, use }) => <div key={label}>
      <span>{label}</span>
      <div className="obs-host-shares-track"><div className="obs-host-shares-bar">
        {use!.parts.map((p) => { const [namespace, name] = p.name.split("/"); const text = `${name}: ${amount(p.value)}, ${p.pods} ${p.pods === 1 ? "pod" : "pods"}`;
          return <button key={p.name} type="button" style={{ flexGrow: p.value / use!.total, ["--tone" as string]: serviceColor(name) }} title={text} aria-label={text}
            onClick={() => nav?.open({ kind: "workload", namespace, name })}><span>{name}</span></button>; })}
        {use!.more > 0 && <i style={{ flexGrow: use!.more / use!.total, ["--tone" as string]: "var(--text-secondary)" }} title={`Smaller workloads: ${amount(use!.more)}`}><span>smaller</span></i>}
        {use!.other > 0 && <i style={{ flexGrow: use!.other / use!.total, ["--tone" as string]: "var(--text-secondary)" }} title={`Everything else on the machine: ${amount(use!.other)}`}><span>everything else</span></i>}
        <i className="is-free" style={{ flexGrow: use!.free / use!.total }} title={`Free: ${amount(use!.free)}`}><span>free</span></i>
      </div></div>
      <b>{Math.round(100 * (1 - use!.free / use!.total))}% used</b>
      <ul className="obs-host-use-key">{use!.parts.map((p) => <li key={p.name}><i style={{ background: serviceColor(p.name.split("/")[1]) }} />{p.name.split("/")[1]} <span className="muted">{amount(p.value)}</span></li>)}</ul>
    </div>)}</div>
    <small className="muted">Everything else is the system, the kubelet and pods outside this workspace.</small>
  </section>;
}

function HostFindings({ findings, onTab, tabs }: { findings: HostFinding[]; onTab: (t: Tab) => void; tabs: Array<[Tab, string, number | undefined]> }) {
  // A finding points at the tab with its evidence; a VM has no Pods tab (its processes stand in) and a Windows Server no Processes tab.
  const target = (t?: Tab) => {
    const found = tabs.find(([id]) => id === t) ?? (t === "pods" ? tabs.find(([id]) => id === "processes") : undefined);
    return found && found[0] !== "overview" ? found : undefined;
  };
  if (!findings.length) return <div className="obs-callout is-ok"><strong>Nothing needs attention.</strong> CPU, memory, disks and network are within normal bounds and no process was killed for memory in this range.</div>;
  return <ul className="obs-finding-list">{findings.map((f, i) => <li key={i} className={`is-${f.severity}`}>
    <div className="obs-finding-head"><span className={`obs-chip is-${f.severity}`}>{f.severity === "bad" ? "problem" : f.severity === "warn" ? "warning" : "advice"}</span><strong>{f.title}</strong>
      {(() => { const t = target(f.tab); return t && <button type="button" className="obs-link obs-explain-go" onClick={() => onTab(t[0])}>Show {t[1] === "IIS" ? t[1] : t[1].toLowerCase()} →</button>; })()}</div>
    <p>{f.evidence}</p>
    <ol className="obs-steps">{f.steps.map((s) => <li key={s}>{s}</li>)}</ol>
  </li>)}</ul>;
}

const nonEmpty = (s: ObsSeries[]) => s.some((x) => x.points.length > 0);

function HostCharts({ data }: { data: ObsHostDetail }) {
  const charts: Array<[string, string, ObsSeries[], (v: number) => string]> = [
    ["CPU by mode", "% of all cores", data.cpu_modes.map((s) => ({ ...s, name: MODE_LABEL[s.name] ?? s.name })), (v) => `${v.toFixed(1)}%`],
    ["Memory", "used excludes cache", data.memory, (v) => bytes(v)],
    ["Load and cores", "load above cores = queueing", data.load, (v) => v.toFixed(2)],
    ["Network", "physical interfaces", data.network, (v) => rate(v)],
    ["Disk I/O", "all disks", data.disk_io, (v) => rate(v)],
    ["Filesystem used", "% per mount", data.disk_usage, (v) => `${Math.round(v)}%`],
  ];
  if (data.pending?.includes("charts")) return <div className="obs-chart-grid">{charts.map(([title]) => <Skeleton key={title} lines={5} label={`Loading ${title.toLowerCase()}`} />)}</div>;
  const drawn = charts.filter(([, , s]) => nonEmpty(s));
  const missing = charts.filter(([, , s]) => !nonEmpty(s)).map(([t]) => t);
  return <>
    <div className="obs-chart-grid">{drawn.map(([title, hint, series, format]) => <TimeChart key={title} title={title} hint={hint} series={series} rangeKey={data.range} format={format} />)}</div>
    {missing.length > 0 && <p className="muted">No data in this range for: {missing.join(", ")}.</p>}
  </>;
}

function HostStorage({ data }: { data: ObsHostDetail }) {
  // Windows has no inodes; the column shows only when a filesystem reports them.
  const inodes = data.filesystems.some((f) => f.inodes_used_pct !== null && f.inodes_used_pct !== undefined);
  return <>
    <section className="obs-section"><h4>Filesystems</h4>
      {!data.filesystems.length ? <p className="muted obs-empty">No host filesystem reported (container and kubelet mounts are left out).</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Mount</th><th>Device</th><th className="num">Size</th><th className="num">Free</th><th>Used</th>{inodes && <th className="num">Inodes</th>}<th className="num">Full in</th></tr></thead>
        <tbody>{data.filesystems.map((f) => <tr key={f.mountpoint} className={f.read_only || (f.used_pct ?? 0) >= 90 ? "obs-event-row is-bad" : (f.used_pct ?? 0) >= 85 || (f.days_to_full ?? 99) < FULL_SOON_DAYS ? "obs-event-row is-warn" : undefined}>
          <td><code>{f.mountpoint}</code>{f.read_only && <span className="obs-chip is-bad">read-only</span>}</td><td><code className="muted">{f.device}</code> <small className="muted">{f.fstype}</small></td>
          <td className="num">{bytes(f.size_bytes)}</td><td className="num">{bytes(f.avail_bytes)}</td><td><Meter value={f.used_pct} /> {pct(f.used_pct)}</td>
          {inodes && <td className="num">{pct(f.inodes_used_pct)}</td>}<td className="num">{days(f.days_to_full)}</td></tr>)}</tbody>
      </table></div>}
      <p className="muted">"Full in" extrapolates the last 6 hours; it is empty while free space stays flat or grows.</p>
    </section>
    <section className="obs-section"><h4>Disks</h4>
      {!data.disks.length ? <p className="muted obs-empty">No block device reported.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Device</th><th className="num">Read</th><th className="num">Write</th><th>Busy</th></tr></thead>
        <tbody>{data.disks.map((d) => <tr key={d.device} className={(d.busy_pct ?? 0) >= 80 ? "obs-event-row is-warn" : undefined}><td><code>{d.device}</code></td><td className="num">{rate(d.read_bps)}</td><td className="num">{rate(d.write_bps)}</td>
          <td><Meter value={d.busy_pct} /> {pct(d.busy_pct)}</td></tr>)}</tbody>
      </table></div>}
      <p className="muted">Busy is the share of time the device had requests in flight; near 100% they queue.</p>
    </section>
  </>;
}

function HostNetwork({ data, kube }: { data: ObsHostDetail; kube: boolean }) {
  return <section className="obs-section"><h4>Interfaces</h4>
    {!data.interfaces.length ? <p className="muted obs-empty">No physical interface reported.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Interface</th><th className="num">Received</th><th className="num">Sent</th><th className="num">Errors in/out</th><th className="num">Drops in/out</th></tr></thead>
      <tbody>{[...data.interfaces].sort((a, b) => ((b.rx_bps ?? 0) + (b.tx_bps ?? 0)) - ((a.rx_bps ?? 0) + (a.tx_bps ?? 0))).map((i) => {
        const trouble = (i.rx_errors_per_sec ?? 0) + (i.tx_errors_per_sec ?? 0) > 0.01 || (i.rx_drops_per_sec ?? 0) + (i.tx_drops_per_sec ?? 0) > 1;
        return <tr key={i.device} className={trouble ? "obs-event-row is-warn" : undefined}><td><code>{i.device}</code></td><td className="num">{rate(i.rx_bps)}</td><td className="num">{rate(i.tx_bps)}</td>
          <td className="num">{perSec(i.rx_errors_per_sec)} / {perSec(i.tx_errors_per_sec)}</td><td className="num">{perSec(i.rx_drops_per_sec)} / {perSec(i.tx_drops_per_sec)}</td></tr>;
      })}</tbody>
    </table></div>}
    <p className="muted">{kube ? "Pod and bridge interfaces (veth, CNI, AWS ENI links) are left out: their traffic is the pods', shown on each pod's Network tab. " : data.platform === "windows" ? "" : "Bridge interfaces (veth, docker0) are left out: their traffic is the containers'. "}{data.tcp_established ?? "-"} TCP connections are open; {pct(data.retrans_pct)} of segments were retransmitted.</p>
  </section>;
}

function HostProcesses({ api, workspace, node }: { api: ObservabilityApi; workspace: ObsWorkspace; node: string }) {
  // On a VM a process runs on the host or in a Docker container; there are no pods.
  const kube = !workspace.platform;
  const { data, error } = usePageData<ObsProcesses>(() => api.processes(workspace.cluster, workspace.project, node), [api, workspace.cluster, workspace.project, node]);
  if (error) return <p className="muted obs-empty">Processes could not be read for this host.</p>;
  if (!data) return <Skeleton lines={5} />;
  const rows = [...data.processes].filter((p) => p.node === node || !p.node).sort((a, b) => (b.cpu_pct ?? 0) - (a.cpu_pct ?? 0)).slice(0, 50);
  if (!rows.length) return <p className="muted obs-empty">The agent on this host reports no processes (process collection may be off).</p>;
  return <>
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Process</th><th>{kube ? "Pod" : "Runs in"}</th><th className="num">CPU</th><th className="num">Memory</th><th className="num">Threads</th></tr></thead>
      <tbody>{rows.map((p) => <tr key={`${p.pid}/${p.name}`}><td><code>{p.name}</code><small className="muted obs-block">pid {p.pid}{p.user ? ` · ${p.user}` : ""}</small></td>
        <td>{p.pod ? (kube ? <EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /> : <code>{p.pod}</code>) : <span className="muted">host</span>}</td>
        <td className="num">{pct(p.cpu_pct)}</td><td className="num">{bytes(p.rss_bytes)}</td><td className="num">{p.threads ?? "-"}</td></tr>)}</tbody>
    </table></div>
    <p className="muted">The 50 busiest of {data.processes.length} processes, as the agent saw them a moment ago. CPU is of one core.</p>
  </>;
}

function HostIIS({ iis, range }: { iis: NonNullable<ObsHostDetail["iis"]>; range: string }) {
  const [apmPool, setApmPool] = useState<string | null>(null);
  return <>
    {nonEmpty(iis.requests) && <div className="obs-chart-grid"><TimeChart title="Requests by site" hint="per second" series={iis.requests} rangeKey={range} format={(v) => `${v.toFixed(1)}/s`} /></div>}
    <section className="obs-section"><h4>Sites</h4>
      {!iis.sites.length ? <p className="muted obs-empty">No site reported.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Site</th><th className="num">Requests</th><th className="num">Not found</th><th className="num">Connections</th><th className="num">Received</th><th className="num">Sent</th></tr></thead>
        <tbody>{[...iis.sites].sort((a, b) => (b.requests_per_sec ?? 0) - (a.requests_per_sec ?? 0)).map((x) => <tr key={x.site}>
          <td>{x.site}</td><td className="num">{perSec(x.requests_per_sec)}</td><td className="num">{perSec(x.not_found_per_sec)}</td><td className="num">{x.connections ?? "-"}</td>
          <td className="num">{rate(x.received_bps)}</td><td className="num">{rate(x.sent_bps)}</td></tr>)}</tbody>
      </table></div>}
    </section>
    <section className="obs-section"><h4>Application pools</h4>
      {!iis.pools.length ? <p className="muted obs-empty">No application pool reported.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Pool</th><th>State</th><th className="num">Workers</th><th className="num">Queue</th><th className="num">Recycles</th><th className="num">Failures</th><th className="num">Up</th><th><span className="obs-sr-only">APM</span></th></tr></thead>
        <tbody>{iis.pools.map((p) => <tr key={p.app} className={p.state && p.state !== "Running" ? "obs-event-row is-bad" : p.failures ? "obs-event-row is-warn" : undefined}>
          <td>{p.app}</td><td>{p.state || "-"}</td><td className="num">{p.workers ?? "-"}</td><td className="num">{p.queue ?? "-"}</td>
          <td className="num">{p.recycles ?? "-"}</td><td className="num">{p.failures ?? "-"}</td><td className="num">{uptime(p.uptime_sec)}</td>
          <td><button type="button" className="obs-link" aria-expanded={apmPool === p.app} onClick={() => setApmPool(apmPool === p.app ? null : p.app)}>{apmPool === p.app ? "Hide" : "Trace this pool"}</button></td></tr>)}</tbody>
      </table></div>}
      {apmPool && <div className="obs-callout">
        <p>Run on this server in PowerShell as administrator. It installs OpenTelemetry .NET once, turns it on for <strong>{apmPool}</strong> only and recycles that pool; its requests show in APM within a minute. <code>host-apm disable --pool</code> turns it off.</p>
        <CopyBlock code={poolApmLine(apmPool)} label={`Trace ${apmPool}`} />
      </div>}
    </section>
    <p className="muted">From IIS's performance counters. Each request with its status, URL and time taken is in Logs (source iis); recycles and failures count over the range.</p>
  </>;
}

function HostServices({ services }: { services: NonNullable<ObsHostDetail["services"]> }) {
  if (!services.length) return <p className="muted obs-empty">None of the watched services is installed here.</p>;
  return <>
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Service</th><th>State</th></tr></thead>
      <tbody>{services.map((v) => <tr key={v.name} className={v.state !== "running" ? "obs-event-row is-bad" : undefined}><td><code>{v.name}</code></td><td>{v.state.replace("_", " ")}</td></tr>)}</tbody>
    </table></div>
    <p className="muted">The services the agent watches (ARTEMIS_WINDOWS_SERVICES in its install; IIS, WAS, SQL Server, time and remote management by default).</p>
  </>;
}

function HostContainers({ containers }: { containers: NonNullable<ObsHostDetail["containers"]> }) {
  return <>
    <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
      <thead><tr><th>Container</th><th>Image</th><th className="num">CPU</th><th className="num">Memory</th><th className="num">Memory kills</th></tr></thead>
      <tbody>{[...containers].sort((a, b) => (b.memory_bytes ?? 0) - (a.memory_bytes ?? 0)).map((c) => <tr key={`${c.name}/${c.image}`} className={c.oom_kills ? "obs-event-row is-bad" : undefined}>
        <td><code>{c.name}</code></td><td><small className="muted">{c.image}</small></td><td className="num">{millicores(c.cpu_cores)}</td><td className="num">{bytes(c.memory_bytes)}</td><td className="num">{c.oom_kills ?? "-"}</td></tr>)}</tbody>
    </table></div>
    <p className="muted">Docker containers on this VM. Their output is in Logs (source docker, one stream per container).</p>
  </>;
}
