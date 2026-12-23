import { useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsHost, ObsHosts, ObsHpa, ObsKubernetes, ObsNode, ObsPdb, ObsPod, ObsPvc, ObsWorkloads, ObsWorkspace } from "../api/observability.ts";
import { EmptyState, LimitBar, NodeRequested, NodeRole, Stat, TimeChart, bytes, maxSeries, millicores, pct, usePageData, LoadError } from "./observabilityShared.tsx";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { PodPanel } from "./ObservabilityService.tsx";
import { KubernetesTab } from "./ObservabilityOps.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { HexMap, type HexCell } from "./ObservabilityHexMap.tsx";
import { HostPanel } from "./ObservabilityHostPanel.tsx";
import { POD_PILLS, cpuShare, podLines, isNearLimit, memoryShare, pillCounts, podHas, podStatus, sortPods, type PodPill, type PodSort, type PodStatus } from "../domain/k8sPods.ts";
import { briefHost } from "../domain/hostPlatform.ts";
import { Paged } from "../components/Pager.tsx";

// Observability phase 10.4: Datadog's Host Map and Container Map (hexagons
// coloured by a metric, grouped by a tag) and a Kubernetes explorer per
// resource; every host, pod and workload opens a side panel.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

// --- Host map ---

const HOST_METRICS: Array<[string, string, (h: ObsHost) => number | null]> = [
  ["cpu", "CPU %", (h) => (h.cpu_pct === null ? null : h.cpu_pct / 100)],
  ["memory", "Memory %", (h) => (h.memory_pct === null ? null : h.memory_pct / 100)],
  ["disk", "Disk %", (h) => (h.disk_pct === null ? null : h.disk_pct / 100)],
  ["load", "Load per core", (h) => (h.load1 === null || !h.cores ? null : h.load1 / h.cores)],
];

const average = (values: (number | null)[]) => {
  const known = values.filter((v): v is number => v !== null);
  return known.length ? known.reduce((a, b) => a + b, 0) / known.length : null;
};

/** KPI tiles over every host: count, average CPU and memory with the busiest host's trend, and the fullest disk. */
export function HostStats({ hosts, kube = true, label = "Hosts" }: { hosts: ObsHosts; kube?: boolean; label?: string }) {
  const list = hosts.hosts;
  const cpu = average(list.map((h) => h.cpu_pct));
  const memory = average(list.map((h) => h.memory_pct));
  const fullest = list.reduce<ObsHost | null>((top, h) => (h.disk_pct !== null && (top?.disk_pct ?? -1) < h.disk_pct ? h : top), null);
  const filling = list.reduce<ObsHost | null>((top, h) => (h.disk_full_days != null && (top === null || h.disk_full_days < top.disk_full_days!) ? h : top), null);
  const soonest = filling?.disk_full_days ?? null;
  const inDays = (d: number) => `full in ${d < 1 ? "< 1" : Math.round(d)} d`;
  // The tile's value is one host's disk; the note says which, and names another host when that one fills sooner.
  const diskNote = !fullest ? "no disk reported" : [briefHost(fullest.node), fullest.disk_full_days != null ? inDays(fullest.disk_full_days) : "not filling",
    ...(filling && filling !== fullest ? [`${briefHost(filling.node)} ${inDays(soonest!)}`] : [])].join(" · ");
  const diskTitle = !fullest ? undefined : `${fullest.node} is the fullest disk${filling && filling !== fullest ? `; ${filling.node} fills soonest` : ""}`;
  const level = (v: number | null) => (v === null ? undefined : v >= 90 ? "bad" as const : v >= 75 ? "warn" as const : undefined);
  return <div className="card-grid obs-stats">
    <Stat label={label} value={String(list.length)} note={[...(kube ? [`${list.reduce((n, h) => n + h.pods, 0)} pods`] : []), `${list.reduce((n, h) => n + (h.cores ?? 0), 0)} cores`].join(" · ")} />
    <Stat label="CPU average" value={pct(cpu)} note="busiest host's trend" state={level(cpu)} trend={maxSeries(hosts.cpu)} />
    <Stat label="Memory average" value={pct(memory)} note="busiest host's trend" state={level(memory)} trend={maxSeries(hosts.memory)} color="var(--purple-500)" />
    <Stat label="Fullest disk" value={pct(fullest?.disk_pct ?? null)} note={diskNote} title={diskTitle}
      state={soonest !== null && soonest < 14 ? "bad" : level(fullest?.disk_pct ?? null)} />
  </div>;
}

export { HostPanel };

/** AKS names its nodes aks-<pool>-<id>-vmss<n>; other hosts have no pool. */
const nodePool = (node: string) => /^aks-([a-z0-9]+)-\d+-vmss/i.exec(node)?.[1] ?? "";
const platformOf = (h: ObsHost) => (h.platform === "windows" ? "Windows" : "Linux");
const HOST_GROUPS: Array<[string, string, (h: ObsHost) => string]> = [["pool", "Node pool", (h) => nodePool(h.node)], ["platform", "Platform", platformOf], ["none", "No group", () => ""]];
const percent = (v: number | null) => (v === null ? "-" : `${Math.round(v * 100)}%`);

export function HostMapTab({ api, workspace, range, tick }: TabProps) {
  const [state, setState] = useUrlFilter<{ metric?: string; group?: string; platform?: string }>("hostmap", {});
  // A group of hosts has no node pools; Windows has no load average.
  const kube = !workspace.platform;
  const metrics = HOST_METRICS.filter(([id]) => id !== "load" || workspace.platform !== "windows");
  const groups = HOST_GROUPS.filter(([id]) => id !== "pool" || kube);
  const metric = metrics.find(([id]) => id === state.metric) ?? metrics[0];
  const group = groups.find(([id]) => id === state.group) ?? groups[0];
  const { data, error } = usePageData<ObsHosts>(() => api.hosts(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [open, setOpen] = useState<string | null>(null);
  const nav = useObsNav();
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const load = metric[0] === "load";
  const shown = (h: ObsHost) => (load ? (h.load1 === null ? "-" : `${h.load1.toFixed(2)} / ${h.cores ?? "?"}`) : percent(metric[2](h)));
  // Linux (nodes and VMs) and Windows Servers (phase 18); the filter shows only when both report.
  const platforms = [...new Set(data.hosts.map(platformOf))].sort();
  const listed = state.platform ? data.hosts.filter((h) => platformOf(h) === state.platform) : data.hosts;
  const cells: HexCell[] = listed.map((h) => ({ id: h.node, label: h.node, group: group[2](h), value: metric[2](h), valueText: load ? percent(metric[2](h)) : shown(h),
    facts: [["CPU", pct(h.cpu_pct)], ["Memory", pct(h.memory_pct)], ["Disk", pct(h.disk_pct)], ...(h.load1 === null ? [] : [["Load 1m", `${h.load1.toFixed(2)} on ${h.cores ?? "?"} cores`] as [string, string]]), ...(kube ? [["Pods", String(h.pods)] as [string, string]] : [])], onOpen: () => (nav ? nav.open({ kind: "node", name: h.node }) : setOpen(h.node)) }));
  return <div className="obs-page">
    <HostStats hosts={data} kube={kube} label={workspace.platform === "windows" ? "Servers" : workspace.platform ? "VMs" : "Hosts"} />
    <div className="obs-filter-bar">
      <label><span>Color by</span><select value={metric[0]} onChange={(e) => setState({ ...state, metric: e.target.value })}>{metrics.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
      <label><span>Group by</span><select value={group[0]} onChange={(e) => setState({ ...state, group: e.target.value })}>{groups.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
      {(platforms.length > 1 || state.platform) && <label><span>Platform</span><select value={state.platform ?? ""} onChange={(e) => setState({ ...state, platform: e.target.value || undefined })}>
        <option value="">All</option>{platforms.map((p) => <option key={p} value={p}>{p}</option>)}</select></label>}
    </div>
    {!cells.length ? <p className="muted obs-empty">{state.platform ? `No ${state.platform} host in this workspace.` : "No host has reported yet."}</p> : <HexMap cells={cells} legend={metric[1]} scale={percent} noun="Hosts" />}
    {open && <HostPanel api={api} workspace={workspace} range={range} tick={tick} host={open} hosts={data} onClose={() => setOpen(null)} />}
  </div>;
}

// --- Container map ---

const POD_METRICS: Array<[string, string, (p: ObsPod) => number | null, (p: ObsPod) => string, [string, string]]> = [
  ["cpu", "CPU % of limit", (p) => (p.cpu_cores === null || !p.cpu_limit_cores ? null : p.cpu_cores / p.cpu_limit_cores), (p) => (p.cpu_cores === null || !p.cpu_limit_cores ? "no limit" : percent(p.cpu_cores / p.cpu_limit_cores)), ["0%", "100%"]],
  ["memory", "Memory % of limit", (p) => (p.memory_bytes === null || !p.memory_limit_bytes ? null : p.memory_bytes / p.memory_limit_bytes), (p) => (p.memory_bytes === null || !p.memory_limit_bytes ? "no limit" : percent(p.memory_bytes / p.memory_limit_bytes)), ["0%", "100%"]],
  ["restarts", "Restarts", (p) => Math.min(1, p.restarts / 5), (p) => String(p.restarts), ["0", "5+"]],
  ["phase", "Phase", (p) => (p.phase === "Running" || p.phase === "Succeeded" ? 0 : p.phase === "Pending" ? 0.5 : 1), (p) => p.phase, ["Running", "Failed"]],
];
const POD_GROUPS: Array<[string, string, (p: ObsPod) => string]> = [["node", "Node", (p) => p.node ?? ""], ["namespace", "Namespace", (p) => p.namespace], ["owner", "Workload", (p) => p.owner || p.pod], ["none", "No group", () => ""]];

export function ContainerMapTab({ api, workspace, range, tick }: TabProps) {
  const [state, setState] = useUrlFilter<{ metric?: string; group?: string }>("containermap", {});
  const metric = POD_METRICS.find(([id]) => id === state.metric) ?? POD_METRICS[0];
  const group = POD_GROUPS.find(([id]) => id === state.group) ?? POD_GROUPS[1];
  const { data, error } = usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [open, setOpen] = useState<ObsPod | null>(null);
  const nav = useObsNav();
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={4} />;
  const cells: HexCell[] = data.pods.map((p) => ({ id: `${p.namespace}/${p.pod}`, label: p.pod, group: group[2](p), value: metric[2](p), valueText: metric[3](p),
    facts: [["Namespace", p.namespace], ["Phase", p.phase], ["CPU", millicores(p.cpu_cores)], ["Memory", bytes(p.memory_bytes)], ["Restarts", String(p.restarts)], ["Node", p.node ?? "-"]], onOpen: () => (nav ? nav.open({ kind: "pod", namespace: p.namespace, name: p.pod }) : setOpen(p)) }));
  const percentScale = metric[0] === "cpu" || metric[0] === "memory";
  return <div className="obs-page">
    <div className="obs-filter-bar">
      <label><span>Color by</span><select value={metric[0]} onChange={(e) => setState({ ...state, metric: e.target.value })}>{POD_METRICS.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
      <label><span>Group by</span><select value={group[0]} onChange={(e) => setState({ ...state, group: e.target.value })}>{POD_GROUPS.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
    </div>
    {!cells.length ? <p className="muted obs-empty">No pods yet.</p> : <HexMap cells={cells} noun="Pods" legend={metric[1]} ends={metric[4]} scale={percentScale ? percent : (v) => (v === null ? "-" : metric[0] === "restarts" ? String(Math.round(v * 5)) : v === 0 ? "ok" : v < 1 ? "pending" : "failed")} />}
    {open && <PodPanel api={api} workspace={workspace} range={range} namespace={open.namespace} pod={open.pod} onClose={() => setOpen(null)} />}
  </div>;
}

// --- Kubernetes explorer ---

// Used against the volume's own capacity, which on a local-path claim is the
// node's disk. Warn where the monitor's default does.
const PVC_WARN = 0.8;
function pvcShare(p: ObsPvc): number | null {
  return p.used_bytes != null && p.capacity_bytes ? p.used_bytes / p.capacity_bytes : null;
}

/** A budget that allows no pod to be taken down stops a node drain or a rolling upgrade. */
const pdbBlocks = (p: ObsPdb) => p.disruptions_allowed === 0 && p.expected > 0;

/** The one thing wrong with an autoscaler, worst first; null when it is fine. */
const hpaProblem = (h: ObsHpa): string | null => {
  if (h.max > 0 && h.current >= h.max) return "At maximum";
  if (h.scaling_active === false) return "Cannot read metrics";
  if (h.able_to_scale === false) return "Cannot scale";
  return null;
};

type PodFilter = { pill?: PodPill; sort?: PodSort; dir?: 1 | -1; wl?: WorkloadHealth; nt?: 1 };

/** What is wrong with a node, worst first: not ready, cordoned, then each pressure condition. */
const nodeTroubles = (n: ObsNode): string[] => [...(n.ready ? [] : ["NotReady"]), ...(n.unschedulable ? ["Cordoned"] : []), ...n.pressure];
const coreCount = (v: number | null) => (v === null ? "-" : v.toFixed(2));

/** Nodes with trouble first, each with bars of requested CPU and memory against what it can allocate. */
function NodesList({ nodes, all, onlyTrouble, onTrouble, onOpen }: { nodes: ObsNode[]; all: number; onlyTrouble: boolean; onTrouble: (on: boolean) => void; onOpen: (n: ObsNode) => void }) {
  const troubled = nodes.filter((n) => nodeTroubles(n).length).length;
  const shown = nodes.filter((n) => !onlyTrouble || nodeTroubles(n).length).sort((a, b) => Number(a.ready) - Number(b.ready) || nodeTroubles(b).length - nodeTroubles(a).length || a.node.localeCompare(b.node));
  return <>
    <div className="obs-state-pills obs-k8s-pills" role="group" aria-label="Node health">
      <button type="button" aria-pressed={!onlyTrouble} className={`obs-state-pill${!onlyTrouble ? " is-on" : ""}`} onClick={() => onTrouble(false)}>All<span className="obs-state-count">{nodes.length}</span></button>
      <button type="button" aria-pressed={onlyTrouble} disabled={!troubled && !onlyTrouble} className={`obs-state-pill${onlyTrouble ? " is-on" : ""}`} onClick={() => onTrouble(true)}><span className={`obs-health-dot is-${troubled ? "bad" : "ok"}`} aria-hidden="true" />Has a problem<span className="obs-state-count">{troubled}</span></button>
      <span className="obs-k8s-count muted">{shown.length === all ? `${all} nodes` : `${shown.length} of ${all} nodes`}</span>
    </div>
    <Paged rows={shown} reset={`${onlyTrouble}|${nodes.length}`}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table obs-k8s-pods"><thead><tr><th>Node</th><th>Status</th><th>Role</th><th className="num">CPU requested</th><th className="num">Memory requested</th><th className="num">Pod</th></tr></thead>
      <tbody>{!shown.length && <tr><td colSpan={6} className="muted obs-empty">No node matches this filter.</td></tr>}
        {page.map((n) => { const trouble = nodeTroubles(n);         return <tr key={n.node} className={`obs-row-open obs-k8s-row is-${!n.ready ? "failed" : trouble.length ? "pending" : "running"}`} onClick={() => onOpen(n)}>
        <td><EntityLink entity={{ kind: "node", name: n.node }} /><small className="muted obs-block">{n.os} · {n.kubelet}</small></td>
        <td><span className={`obs-chip${n.ready ? "" : " is-bad"}`}>{n.ready ? "Ready" : "NotReady"}</span>{trouble.filter((t) => t !== "NotReady").map((t) => <span key={t} className="obs-chip is-warn">{t}</span>)}</td>
        <td><NodeRole roles={n.roles} node={n.node} /></td>
        <td className="num"><NodeRequested used={n.cpu_requested} total={n.cpu_allocatable} format={coreCount} /></td>
        <td className="num"><NodeRequested used={n.memory_requested_bytes} total={n.memory_allocatable_bytes} format={bytes} /></td><td className="num">{n.pods}</td></tr>; })}</tbody></table></div>{pager}</>}</Paged>
  </>;
}

type Controller = { kind: string; namespace: string; name: string; desired: number; ready: number };
type WorkloadHealth = "down" | "degraded" | "ready" | "idle";
const WORKLOAD_HEALTH: ReadonlyArray<readonly [WorkloadHealth, string, string]> = [["down", "Down", "bad"], ["degraded", "Degraded", "warn"], ["ready", "Ready", "ok"], ["idle", "Scaled to zero", "idle"]];
/** Down when none of its wanted replicas is ready, degraded when some are missing, idle when it wants none. */
export const workloadHealth = (c: Controller): WorkloadHealth => (c.desired === 0 ? "idle" : c.ready === 0 ? "down" : c.ready < c.desired ? "degraded" : "ready");
const HEALTH_RANK: Record<WorkloadHealth, number> = { down: 0, degraded: 1, ready: 2, idle: 3 };

/** Workloads worst first, with health pills and a bar of ready replicas against wanted ones. */
function WorkloadsList({ rows, all, health, onHealth, onOpen }: { rows: Controller[]; all: number; health?: WorkloadHealth; onHealth: (h?: WorkloadHealth) => void; onOpen: (c: Controller) => void }) {
  const counts = rows.reduce((m, c) => ({ ...m, [workloadHealth(c)]: (m[workloadHealth(c)] ?? 0) + 1 }), {} as Partial<Record<WorkloadHealth, number>>);
  const shown = rows.filter((c) => !health || workloadHealth(c) === health)
    .sort((a, b) => HEALTH_RANK[workloadHealth(a)] - HEALTH_RANK[workloadHealth(b)] || a.namespace.localeCompare(b.namespace) || a.name.localeCompare(b.name));
  return <>
    <div className="obs-state-pills obs-k8s-pills" role="group" aria-label="Workload health">
      {WORKLOAD_HEALTH.filter(([id]) => counts[id] || health === id).map(([id, label, dot]) => { const on = health === id;
        return <button key={id} type="button" aria-pressed={on} className={`obs-state-pill${on ? " is-on" : ""}`} onClick={() => onHealth(on ? undefined : id)}><span className={`obs-health-dot is-${dot}`} aria-hidden="true" />{label}<span className="obs-state-count">{counts[id]}</span></button>; })}
      <span className="obs-k8s-count muted">{shown.length === all ? `${all} workloads` : `${shown.length} of ${all} workloads`}</span>
    </div>
    <Paged rows={shown} reset={`${health ?? ""}`}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table obs-k8s-pods"><thead><tr><th>Workload</th><th>Type</th><th className="num">Ready</th></tr></thead>
      <tbody>{!shown.length && <tr><td colSpan={3} className="muted obs-empty">No workload matches this filter.</td></tr>}
        {page.map((c) => { const h = workloadHealth(c);
        return <tr key={`${c.kind}/${c.namespace}/${c.name}`} className={`obs-row-open obs-k8s-row is-${h === "down" ? "failed" : h === "degraded" ? "pending" : h}`} onClick={() => onOpen(c)}>
        <td><EntityLink entity={{ kind: "workload", namespace: c.namespace, name: c.name }} /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: c.namespace }} /></small></td><td><span className="obs-chip is-quiet">{c.kind}</span></td>
        <td className={`num${h === "down" ? " is-bad" : h === "degraded" ? " is-warn" : ""}`}>{c.ready}/{c.desired}<span className={`obs-k8s-bar${h === "down" ? " is-bad" : h === "degraded" ? " is-warn" : ""}`}><span style={{ width: `${c.desired ? Math.min(100, (100 * c.ready) / c.desired) : 0}%` }} /></span></td></tr>; })}</tbody></table></div>{pager}</>}</Paged>
  </>;
}

function PodSortHead({ id, label, f, onFilter, num = true }: { id: PodSort; label: string; f: PodFilter; onFilter: (patch: PodFilter) => void; num?: boolean }) {
  const on = (f.sort ?? "name") === id, dir = f.dir ?? (id === "name" ? 1 : -1);
  const flip = () => onFilter(on ? { sort: id, dir: dir > 0 ? -1 : 1 } : { sort: id, dir: id === "name" ? 1 : -1 });
  return <th className={num ? "num" : undefined} aria-sort={on ? (dir > 0 ? "ascending" : "descending") : "none"}>
    <button type="button" className={`obs-th-sort obs-svc-sort${on ? " is-on" : ""}`} onClick={flip}>{label}<span className="obs-svc-arrow" aria-hidden="true">{on && dir > 0 ? "▲" : "▼"}</span></button></th>;
}

const PHASE_TONE: Record<PodStatus, string> = { running: "", succeeded: " is-quiet", pending: " is-warn", failed: " is-bad", other: " is-bad" };

/** The explorer's Pods: status pills with counts over the search's matches, sortable columns, and usage bars against each limit. */
function PodsList({ pods, all, f, onFilter, onOpen }: { pods: ObsPod[]; all: number; f: PodFilter; onFilter: (patch: PodFilter) => void; onOpen: (p: ObsPod) => void }) {
  const counts = pillCounts(pods);
  const shown = sortPods(f.pill ? pods.filter((p) => podHas(p, f.pill!)) : pods, f.sort, f.dir);
  return <>
    <div className="obs-state-pills obs-k8s-pills" role="group" aria-label="Pod status">
      {POD_PILLS.filter(([id]) => counts[id] || f.pill === id).map(([id, label]) => { const on = f.pill === id;
        return <button key={id} type="button" aria-pressed={on} className={`obs-state-pill is-${id}${on ? " is-on" : ""}`} onClick={() => onFilter({ pill: on ? undefined : id })}>{label}<span className="obs-state-count">{counts[id]}</span></button>; })}
      <span className="obs-k8s-count muted">{shown.length === all ? `${all} pods` : `${shown.length} of ${all} pods`}</span>
    </div>
    <Paged rows={shown} reset={JSON.stringify(f)}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table obs-k8s-pods"><thead><tr>
      <PodSortHead id="name" label="Pod" f={f} onFilter={onFilter} num={false} /><th>Workload</th><th>Node</th><th>Phase</th>
      <PodSortHead id="cpu" label="CPU" f={f} onFilter={onFilter} /><PodSortHead id="memory" label="Memory" f={f} onFilter={onFilter} /><PodSortHead id="restarts" label="Restart" f={f} onFilter={onFilter} /></tr></thead>
      <tbody>{!shown.length && <tr><td colSpan={7} className="muted obs-empty">No pod matches this filter.</td></tr>}
        {page.map((p) => <tr key={`${p.namespace}/${p.pod}`} className={`obs-row-open obs-k8s-row is-${podStatus(p)}`} onClick={() => onOpen(p)}>
        <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></small></td><td>{p.owner ? <>{p.owner_kind} <EntityLink entity={{ kind: "workload", namespace: p.namespace, name: p.owner }} /></> : "-"}</td><td>{p.node ? <EntityLink entity={{ kind: "node", name: p.node }} /> : "-"}</td>
        <td><span className={`obs-chip${PHASE_TONE[podStatus(p)]}`}>{p.phase}</span>{isNearLimit(p) && <span className="obs-chip is-warn" title="CPU or memory at 90% of its limit">near limit</span>}</td>
        <td className="num">{millicores(p.cpu_cores)}<LimitBar share={cpuShare(p)} /></td><td className="num">{bytes(p.memory_bytes)}<LimitBar share={memoryShare(p)} /></td><td className={`num${p.restarts ? " is-warn" : ""}`}>{p.restarts}</td></tr>)}</tbody></table></div>{pager}</>}</Paged>
  </>;
}

type Resource = "overview" | "pods" | "workloads" | "nodes" | "jobs" | "cronjobs" | "pvcs" | "pdbs" | "hpas";

export function KubernetesExplorer({ api, workspace, range, tick }: TabProps) {
  const [state, setState] = useUrlFilter<{ resource?: Resource; q?: string } & PodFilter>("kubernetes", {});
  const resource = state.resource ?? "overview";
  const needle = (state.q ?? "").trim().toLowerCase();
  const k8s = usePageData<ObsKubernetes>(() => api.kubernetes(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const workloads = usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const hosts = usePageData<ObsHosts>(() => api.hosts(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [pod, setPod] = useState<ObsPod | null>(null);
  const [node, setNode] = useState<string | null>(null);
  const nav = useObsNav();
  const [owner, setOwner] = useState<{ namespace: string; name: string; kind: string } | null>(null);
  const match = (...values: string[]) => !needle || values.some((v) => v.toLowerCase().includes(needle));
  const pods = workloads.data?.pods ?? [];
  const k = k8s.data;
  // Deployments come from the workloads page; DaemonSets and StatefulSets from Kubernetes.
  const controllers = [...(workloads.data?.deployments ?? []).map((d) => ({ kind: "Deployment", namespace: d.namespace, name: d.name, desired: d.desired, ready: d.available })),
    ...(k?.controllers ?? []).filter((c) => c.kind !== "Deployment")];
  const counts: Record<Resource, number | undefined> = {
    overview: undefined, pods: pods.length, workloads: controllers.length, nodes: k?.nodes.length, jobs: k?.jobs.length, cronjobs: k?.cronjobs.length, pvcs: k?.pvcs.length, pdbs: k?.pdbs?.length, hpas: k?.hpas?.length,
  };
  const ownerPods = owner ? pods.filter((p) => p.namespace === owner.namespace && p.owner === owner.name) : [];
  return <div className="obs-page" data-own-filter={resource === "overview" ? undefined : ""}>
    <Tabs value={resource} onChange={(r) => setState({ ...state, resource: r })} label="Resource Kubernetes" tabs={[
      ["overview", "Summary"], ["pods", "Pods", counts.pods], ["workloads", "Workloads", counts.workloads], ["nodes", "Nodes", counts.nodes],
      ["jobs", "Jobs", counts.jobs], ["cronjobs", "CronJobs", counts.cronjobs], ["pvcs", "PVC", counts.pvcs], ["pdbs", "PDB", counts.pdbs], ["hpas", "HPA", counts.hpas]]} />
    {resource !== "overview" && <input className="obs-k8s-search" type="search" aria-label="Search resources" placeholder="Search name or namespace" value={state.q ?? ""} onChange={(e) => setState({ ...state, q: e.target.value || undefined })} />}
    {resource === "overview" && <KubernetesTab api={api} workspace={workspace} range={range} tick={tick} />}
    {resource !== "overview" && (k8s.error || workloads.error) && <div className="notice error">{k8s.error || workloads.error}</div>}
    {resource !== "overview" && (!k || !workloads.data) && !k8s.error && !workloads.error && <Skeleton lines={6} />}
    {k && workloads.data && <>
      {resource === "pods" && <PodsList pods={pods.filter((p) => match(p.pod, p.namespace, p.owner ?? "", p.node ?? ""))} all={pods.length} f={state}
        onFilter={(patch) => setState({ ...state, ...patch })} onOpen={(p) => (nav ? nav.open({ kind: "pod", namespace: p.namespace, name: p.pod }) : setPod(p))} />}
      {resource === "workloads" && <WorkloadsList rows={controllers.filter((c) => match(c.name, c.namespace, c.kind))} all={controllers.length} health={state.wl}
        onHealth={(wl) => setState({ ...state, wl })} onOpen={(c) => (nav ? nav.open({ kind: "workload", namespace: c.namespace, name: c.name }) : setOwner({ namespace: c.namespace, name: c.name, kind: c.kind }))} />}
      {resource === "nodes" && <NodesList nodes={k.nodes.filter((n) => match(n.node, ...n.roles))} all={k.nodes.length} onlyTrouble={state.nt === 1}
        onTrouble={(on) => setState({ ...state, nt: on ? 1 : undefined })} onOpen={(n) => (nav ? nav.open({ kind: "node", name: n.node }) : setNode(n.node))} />}
      {resource === "jobs" && <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>Job</th><th>Owner</th><th className="num">Active</th><th className="num">Succeeded</th><th className="num">Failed</th><th>Started</th></tr></thead>
        <tbody>{k.jobs.filter((j) => match(j.name, j.namespace, j.owner)).map((j) => <tr key={`${j.namespace}/${j.name}`}><td><code>{j.name}</code><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: j.namespace }} /></small></td><td>{j.owner ? <EntityLink entity={{ kind: "workload", namespace: j.namespace, name: j.owner }} /> : "-"}</td>
          <td className="num">{j.active}</td><td className="num">{j.succeeded}</td><td className={`num${j.failed ? " is-bad" : ""}`}>{j.failed}</td><td>{j.started ? new Date(j.started).toLocaleString("en-GB") : "-"}</td></tr>)}</tbody></table></div>}
      {resource === "cronjobs" && <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>CronJob</th><th>Schedule</th><th>Last success</th><th>Next</th></tr></thead>
        <tbody>{k.cronjobs.filter((c) => match(c.name, c.namespace)).map((c) => <tr key={`${c.namespace}/${c.name}`}><td><EntityLink entity={{ kind: "workload", namespace: c.namespace, name: c.name }} /><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: c.namespace }} />{c.suspended ? " · suspended" : ""}</small></td>
          <td><code>{c.schedule}</code></td><td>{c.last_successful ? new Date(c.last_successful).toLocaleString("en-GB") : "-"}</td><td>{c.next_schedule ? new Date(c.next_schedule).toLocaleString("en-GB") : "-"}</td></tr>)}</tbody></table></div>}
      {resource === "pvcs" && (!k.pvcs.length ? <EmptyState kind="not-collected" what="No persistent volume claims exist in this workspace's namespaces." /> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>PVC</th><th>Storage class</th><th>Phase</th><th className="num">Requested</th><th className="num">Used</th><th className="num">Full</th></tr></thead>
        <tbody>{k.pvcs.filter((p) => match(p.name, p.namespace, p.storage_class)).map((p) => {
          const share = pvcShare(p);
          return <tr key={`${p.namespace}/${p.name}`}><td><code>{p.name}</code><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></small></td>
            <td>{p.storage_class || "-"}</td><td><span className={`obs-chip${p.phase === "Bound" ? "" : " is-warn"}`}>{p.phase}</span></td><td className="num">{bytes(p.requested_bytes)}</td>
            <td className="num">{p.used_bytes == null ? "-" : bytes(p.used_bytes)}</td><td className={`num${share !== null && share >= PVC_WARN ? " is-warn" : ""}`}>{share === null ? "-" : `${Math.round(share * 100)}%`}</td></tr>;
        })}</tbody></table></div>)}
      {resource === "pdbs" && (!(k.pdbs ?? []).length ? <EmptyState kind="not-collected" what="No PodDisruptionBudget exists in this workspace's namespaces. Add one to a workload to see it here." /> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>PDB</th><th>Status</th><th className="num">Healthy</th><th className="num">Wanted healthy</th><th className="num">Pods</th><th className="num">Disruptions allowed</th></tr></thead>
        <tbody>{(k.pdbs ?? []).filter((p) => match(p.name, p.namespace)).map((p) => <tr key={`${p.namespace}/${p.name}`}>
          <td><code>{p.name}</code><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></small></td>
          <td><span className={`obs-chip${pdbBlocks(p) ? " is-warn" : ""}`}>{pdbBlocks(p) ? "Blocking" : "Allows"}</span></td>
          <td className={`num${p.current_healthy < p.desired_healthy ? " is-warn" : ""}`}>{p.current_healthy}</td><td className="num">{p.desired_healthy}</td><td className="num">{p.expected}</td>
          <td className={`num${pdbBlocks(p) ? " is-warn" : ""}`}>{p.disruptions_allowed}</td></tr>)}</tbody></table></div>)}
      {resource === "hpas" && (!(k.hpas ?? []).length ? <EmptyState kind="no-data" what="No autoscaler exists in this workspace's namespaces." /> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>Autoscaler</th><th>Target</th><th>Status</th><th className="num">Current / desired</th><th className="num">Min–max</th></tr></thead>
        <tbody>{(k.hpas ?? []).filter((h) => match(h.name, h.namespace, h.target_name)).map((h) => {
          const problem = hpaProblem(h);
          const linked = h.target_kind === "Deployment" || h.target_kind === "StatefulSet";
          return <tr key={`${h.namespace}/${h.name}`}>
            <td><code>{h.name}</code><small className="muted obs-block"><EntityLink entity={{ kind: "namespace", name: h.namespace }} /></small></td>
            <td>{linked ? <EntityLink entity={{ kind: "workload", namespace: h.namespace, name: h.target_name }} /> : h.target_name || "-"}<small className="muted obs-block">{h.target_kind}</small></td>
            <td><span className={`obs-chip${problem ? " is-warn" : ""}`}>{problem ?? "OK"}</span></td>
            <td className="num">{h.current} / {h.desired}</td><td className={`num${problem === "At maximum" ? " is-warn" : ""}`}>{h.min}–{h.max}</td></tr>;
        })}</tbody></table></div>)}
    </>}
    {pod && <PodPanel api={api} workspace={workspace} range={range} namespace={pod.namespace} pod={pod.pod} onClose={() => setPod(null)} />}
    {node && <HostPanel api={api} workspace={workspace} range={range} tick={tick} host={node} hosts={hosts.data} onClose={() => setNode(null)} />}
    {owner && <SidePanel label={`${owner.kind} ${owner.name}`} onClose={() => setOwner(null)} header={<div><small className="muted">{owner.kind} · {owner.namespace}</small><h3 className="obs-panel-title">{owner.name}</h3></div>}>
      <div className="obs-page">
        <h3>Pod ({ownerPods.length})</h3>
        {!ownerPods.length ? <p className="muted obs-empty">No workspace pods with this owner.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table"><thead><tr><th>Pod</th><th>Node</th><th>Phase</th><th className="num">CPU</th><th className="num">Memory</th><th className="num">Restart</th></tr></thead>
          <tbody>{ownerPods.map((p) => <tr key={p.pod} className="obs-row-open" onClick={() => (nav ? nav.open({ kind: "pod", namespace: p.namespace, name: p.pod }) : setPod(p))}><td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td><td>{p.node ? <EntityLink entity={{ kind: "node", name: p.node }} /> : "-"}</td><td><span className="obs-chip">{p.phase}</span></td>
            <td className="num">{millicores(p.cpu_cores)}</td><td className="num">{bytes(p.memory_bytes)}</td><td className="num">{p.restarts}</td></tr>)}</tbody></table></div>}
        {workloads.data?.pending?.includes("charts") ? <div className="obs-chart-grid"><Skeleton lines={5} label="Loading CPU" /><Skeleton lines={5} label="Loading memory" /></div> : workloads.data && workloads.data.cpu.some((l) => ownerPods.some((p) => p.pod === l.name)) ? <div className="obs-chart-grid">
          <TimeChart title="CPU" series={podLines(ownerPods, workloads.data.pod_cpu, workloads.data.cpu)} rangeKey={workloads.data.range} format={millicores} />
          <TimeChart title="Memory" series={podLines(ownerPods, workloads.data.pod_memory, workloads.data.memory)} rangeKey={workloads.data.range} format={(v) => bytes(v)} />
        </div> : <p className="muted">Click a pod for its CPU and memory graphs.</p>}
      </div>
    </SidePanel>}
  </div>;
}
