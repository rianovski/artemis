import { useMemo, useState, type ReactNode } from "react";
import { explainEvent } from "../domain/observabilityExplain.ts";
import { rate as perSecond } from "../domain/rate.ts";
import { ExplainCard } from "./observabilityErrorParts.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsContainerDetail, ObsEvent, ObsLogs, ObsNetwork, ObsNetworkFlows, ObsPodDetail, ObsSecurityWorkload, ObsTraces, ObsWorkloads, ObsWorkspace } from "../api/observability.ts";
import { explainExit, explainWaiting, podFindings, type PodFinding } from "../domain/observabilityPod.ts";
import { podPeers, podTone } from "../domain/podRank.ts";
import { SidePanel, Tabs } from "./observabilityKit.tsx";
import { EmptyState, Stat, TimeChart, bytes, millicores, ms, pct, sumSeries, usePageData, LoadError } from "./observabilityShared.tsx";
import { ConnectedTo, EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { LogTable } from "./ObservabilityTelemetry.tsx";
import { usePaged } from "../components/Pager.tsx";
import { logPages, samplePages, useMorePages } from "../components/OlderPages.tsx";

// Observability phase 13.1: a pod, complete. Overview says what is wrong and
// why, Metrics shows every container series, Logs is the pod's own stream,
// Traces and Network show what it served and whom it talked to, Events and
// Security close the loop.

type Tab = "overview" | "metrics" | "logs" | "traces" | "network" | "events" | "security";
type Props = { api: ObservabilityApi; workspace: ObsWorkspace; range: string; namespace: string; pod: string; onClose: () => void };

const when = (iso: string | null) => (iso ? new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" }) : "-");
const age = (iso: string | null) => {
  if (!iso) return "-";
  const s = (Date.now() - new Date(iso).getTime()) / 1000;
  return s < 3600 ? `${Math.max(1, Math.round(s / 60))} min` : s < 86400 ? `${Math.round(s / 3600)} h` : `${Math.round(s / 86400)} d`;
};
const rate = (b: number | null) => (b === null ? "-" : b < 1024 ? `${b.toFixed(0)} B/s` : b < 1048576 ? `${(b / 1024).toFixed(1)} KiB/s` : `${(b / 1048576).toFixed(1)} MiB/s`);
function dnsLine(d: NonNullable<ObsPodDetail["dns"]>): string {
  const parts = [d.requests_per_sec == null ? "" : `${d.requests_per_sec.toFixed(2)} queries/s`, d.error_pct == null ? "" : `${d.error_pct.toFixed(1)}% failed`,
    d.timeouts_per_sec == null ? "" : `${d.timeouts_per_sec.toFixed(2)} unanswered/s`].filter(Boolean);
  return parts.join(", ") || "-";
}
const stateClass = (c: ObsContainerDetail) => (c.state === "running" && c.ready ? "is-ok" : c.state === "waiting" || c.state === "terminated" ? "is-bad" : "is-warn");

export function PodPanel(props: Props) {
  const { api, workspace, range, namespace, pod, onClose } = props;
  const [tab, setTab] = useState<Tab>("overview");
  const { data, error } = usePageData<ObsPodDetail>(() => api.podDetail(workspace.cluster, workspace.project, range, namespace, pod), [api, workspace.cluster, workspace.project, range, namespace, pod]);
  const findings = useMemo(() => (data ? podFindings(data.containers, data.ready, data.dns) : []), [data]);
  const restarts = data?.containers.reduce((n, c) => n + c.restarts, 0) ?? 0;
  const warnings = data?.events.filter((e) => e.severity !== "info").length ?? 0;
  return <SidePanel label={`Pod ${pod}`} onClose={onClose} header={<div><small className="muted">Pod · {namespace}</small><h3 className="obs-panel-title">{pod}</h3>
    {data && <div className="obs-pod-badges"><span className={`obs-chip ${data.phase === "Running" && data.ready ? "is-ok" : "is-bad"}`}>{data.phase}{data.ready ? " · ready" : " · not ready"}</span>
      {data.qos && <span className="obs-chip" title="Quality of service: how Kubernetes treats it under memory pressure">{data.qos}</span>}
      {restarts > 0 && <span className="obs-chip is-warn">{restarts} restarts</span>}
      {findings.some((f) => f.severity === "bad") && <span className="obs-chip is-bad">{findings.filter((f) => f.severity === "bad").length} problem{findings.filter((f) => f.severity === "bad").length > 1 ? "s" : ""}</span>}</div>}</div>}>
    <ConnectedTo items={[{ label: "Namespace", entity: { kind: "namespace", name: namespace } },
      { label: data?.workload_kind || "Workload", entity: data ? { kind: "workload", namespace, name: data.workload } : null },
      { label: "Node", entity: data?.node ? { kind: "node", name: data.node } : null },
      ...(data?.containers.filter((c) => c.image_id).map((c) => ({ label: `Image (${c.name})`, entity: { kind: "image" as const, name: c.image_id }, text: c.image })) ?? [])]} />
    <Tabs value={tab} onChange={setTab} label="Pod" tabs={[["overview", "Overview", findings.length || undefined], ["metrics", "Metrics"], ["logs", "Logs"], ["traces", "Traces"], ["network", "Network"], ["events", "Events", data?.events.length], ["security", "Security"]]} />
    {error ? <p className="muted obs-empty">{error === "pod not found" ? "This pod is not seen in the workspace in this range. It may have been replaced: open its workload to see the current pods." : error}</p>
      : !data ? <Skeleton lines={8} /> : <div className="obs-page">
        {tab === "overview" && <Overview data={data} findings={findings} warnings={warnings} onTab={setTab} peers={<Siblings {...props} />} />}
        {tab === "metrics" && <Metrics data={data} />}
        {tab === "logs" && <PodLogs {...props} />}
        {tab === "traces" && <PodTraces {...props} />}
        {tab === "network" && <PodNetwork {...props} data={data} />}
        {tab === "events" && <EventList events={data.events} />}
        {tab === "security" && <PodSecurity {...props} data={data} />}
      </div>}
  </SidePanel>;
}

function Findings({ findings }: { findings: PodFinding[] }) {
  if (!findings.length) return <div className="obs-callout is-ok"><strong>Nothing needs attention.</strong> Every container runs, is ready, stays within its limits and has not restarted for a reason worth reporting in this range.</div>;
  return <ul className="obs-finding-list">{findings.map((f, i) => <li key={i} className={`is-${f.severity}`}>
    <div className="obs-finding-head"><span className={`obs-chip is-${f.severity}`}>{f.severity === "bad" ? "problem" : f.severity === "warn" ? "warning" : "advice"}</span><strong>{f.title}</strong>{f.container && <code className="muted">{f.container}</code>}</div>
    <p>{f.evidence}</p>
    <ol className="obs-steps">{f.steps.map((s) => <li key={s}>{s}</li>)}</ol>
  </li>)}</ul>;
}

/** The pod beside the others of its workload: is it this pod, or all of them? */
function Siblings({ api, workspace, range, namespace, pod }: Props) {
  const { data } = usePageData<ObsWorkloads>(() => api.workloads(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const peers = useMemo(() => (data ? podPeers(data.pods, namespace, pod) : null), [data, namespace, pod]);
  if (!peers) return null;
  const shown = peers.pods.slice(0, 6);
  if (!shown.includes(peers.self)) shown[5] = peers.self;
  const cpuMost = Math.max(1e-9, ...peers.pods.map((p) => p.cpu_cores ?? 0)), memMost = Math.max(1, ...peers.pods.map((p) => p.memory_bytes ?? 0));
  return <section className="card obs-siblings">
    <div className="obs-chart-heading"><h3>Beside its siblings</h3><small className="muted">{peers.pods.length} pods of the same workload</small></div>
    <p className={`obs-siblings-says is-${peers.tone}`}><strong>{peers.says}</strong> {peers.next}</p>
    <div className="obs-siblings-rows" role="table" aria-label="Pods of the same workload">
      <div role="row" className="is-head"><span role="columnheader">Pod</span><span role="columnheader">CPU</span><span role="columnheader">Memory</span><span role="columnheader">Restarts</span></div>
      {shown.map((p) => <div key={p.pod} role="row" className={p === peers.self ? "is-self" : undefined}>
        <span role="cell"><span className={`obs-health-dot is-${podTone(p)}`} aria-hidden="true" />{p === peers.self ? <><code>{p.pod}</code> <small className="muted">this pod</small></> : <EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code />}
          {p.node && <small className="muted obs-block">{p.node}</small>}</span>
        <span role="cell"><i aria-hidden="true"><b style={{ width: `${((p.cpu_cores ?? 0) / cpuMost) * 100}%` }} /></i>{millicores(p.cpu_cores)}</span>
        <span role="cell"><i aria-hidden="true"><b className="is-memory" style={{ width: `${((p.memory_bytes ?? 0) / memMost) * 100}%` }} /></i>{bytes(p.memory_bytes)}</span>
        <span role="cell" className={p.restarts ? "is-warn" : undefined}>{p.restarts}</span>
      </div>)}
    </div>
    {peers.pods.length > shown.length && <small className="muted">and {peers.pods.length - shown.length} more on the workload's page.</small>}
  </section>;
}

function Overview({ data, findings, warnings, onTab, peers }: { peers?: ReactNode; data: ObsPodDetail; findings: PodFinding[]; warnings: number; onTab: (t: Tab) => void }) {
  const cpu = data.containers.reduce((n, c) => n + (c.cpu_cores ?? 0), 0);
  const mem = data.containers.reduce((n, c) => n + (c.memory_bytes ?? 0), 0);
  const memLimit = data.containers.every((c) => c.memory_limit_bytes !== null) ? data.containers.reduce((n, c) => n + (c.memory_limit_bytes ?? 0), 0) : null;
  return <>
    <div className="card-grid obs-stats">
      <Stat label="CPU" value={millicores(cpu)} note={`peak ${millicores(data.containers.reduce((n, c) => n + (c.cpu_peak_cores ?? 0), 0))} in range`} trend={sumSeries(data.cpu)} />
      <Stat label="Memory" value={bytes(mem)} note={memLimit ? `${Math.round((mem / memLimit) * 100)}% of ${bytes(memLimit)} limit` : "no limit set"} state={memLimit && mem / memLimit > 0.9 ? "warn" : undefined} trend={sumSeries(data.memory)} />
      <Stat label="Restarts" value={String(data.containers.reduce((n, c) => n + c.restarts, 0))} note={data.containers.find((c) => c.last_reason)?.last_reason ?? "since the pod started"} state={data.containers.some((c) => c.restarts > 0) ? "warn" : undefined} />
      <Stat label="Age" value={age(data.created_at)} note={`started ${when(data.started_at)}`} />
    </div>
    <section className="obs-section"><h4>What needs attention</h4><Findings findings={findings} />
      {warnings > 0 && <p className="muted"><button type="button" className="obs-link" onClick={() => onTab("events")}>{warnings} warning event{warnings > 1 ? "s" : ""}</button> from Kubernetes in this range.</p>}
    </section>
    {peers}
    <section className="obs-section"><h4>Containers ({data.containers.length})</h4>
      <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Container</th><th>State</th><th className="num">Restarts</th><th className="num">CPU now / request / limit</th><th className="num">Memory now / limit</th><th className="num">Throttled</th></tr></thead>
        <tbody>{data.containers.map((c) => <tr key={c.name}>
          <td><strong>{c.name}</strong><small className="muted obs-block">{c.image_id ? <EntityLink entity={{ kind: "image", name: c.image_id }} code>{c.image || c.image_id.slice(0, 19)}</EntityLink> : c.image || "image not reported"}</small></td>
          <td><span className={`obs-chip ${stateClass(c)}`}>{c.state}{c.reason ? `: ${c.reason}` : ""}</span>
            <small className="muted obs-block">{c.state === "waiting" ? explainWaiting(c.reason)?.meaning ?? "" : c.started_at ? `since ${when(c.started_at)}` : ""}</small></td>
          <td className={`num${c.restarts ? " is-warn" : ""}`}>{c.restarts}{c.last_reason && <small className="muted obs-block" title={explainExit(c.last_exit_code, c.last_reason)}>last {c.last_reason}{c.last_exit_code !== null ? ` (${c.last_exit_code})` : ""} {when(c.last_terminated_at)}</small>}</td>
          <td className="num">{millicores(c.cpu_cores)} / {c.cpu_request_cores === null ? "none" : millicores(c.cpu_request_cores)} / {c.cpu_limit_cores === null ? "none" : millicores(c.cpu_limit_cores)}</td>
          <td className="num">{bytes(c.memory_bytes)} / {c.memory_limit_bytes === null ? "none" : bytes(c.memory_limit_bytes)}<small className="muted obs-block">peak {bytes(c.memory_peak_bytes)}</small></td>
          <td className={`num${(c.throttled_pct ?? 0) >= 25 ? " is-warn" : ""}`}>{c.throttled_pct === null ? "0%" : pct(c.throttled_pct)}</td>
        </tr>)}</tbody>
      </table></div>
      {data.containers.filter((c) => (c.oom_kills ?? 0) > 0).map((c) => <p key={`oom-${c.name}`} className="muted"><code>{c.name}</code> had {Math.round(c.oom_kills ?? 0)} process{Math.round(c.oom_kills ?? 0) === 1 ? "" : "es"} killed for memory in this range.</p>)}
      {data.containers.filter((c) => c.last_exit_code !== null).map((c) => <p key={c.name} className="muted"><code>{c.name}</code> last exit: {explainExit(c.last_exit_code, c.last_reason)}</p>)}
    </section>
    <section className="obs-section"><h4>Pod</h4><dl className="obs-kv">
      <dt>Workload</dt><dd><EntityLink entity={{ kind: "workload", namespace: data.namespace, name: data.workload }} /> <span className="muted">{data.workload_kind}{data.owner_name && data.owner_name !== data.workload ? ` via ${data.owner_kind} ${data.owner_name}` : ""}</span></dd>
      <dt>Node</dt><dd>{data.node ? <EntityLink entity={{ kind: "node", name: data.node }} /> : "-"}</dd>
      <dt>QoS class</dt><dd>{data.qos || "-"} <span className="muted">{data.qos === "BestEffort" ? "first to be evicted under memory pressure" : data.qos === "Guaranteed" ? "last to be evicted" : data.qos === "Burstable" ? "evicted after BestEffort pods" : ""}</span></dd>
      <dt>Service account</dt><dd>{data.service_account || "-"}</dd>
      <dt>Network</dt><dd>{data.host_network ? "host network: shares the node's interfaces, so its traffic is the node's" : "own network namespace"}</dd>
      {data.dns && <><dt>DNS</dt><dd>{dnsLine(data.dns)}</dd></>}
      <dt>Volumes</dt><dd>{data.volumes.length ? data.volumes.join(", ") : "no persistent volume claims"}</dd>
      <dt>Created</dt><dd>{when(data.created_at)}</dd>
      {data.reason && <><dt>Status reason</dt><dd>{data.reason}</dd></>}
    </dl></section>
  </>;
}

function Metrics({ data }: { data: ObsPodDetail }) {
  const charts: [string, string, ObsPodDetail["cpu"], (v: number) => string, string][] = [
    ["CPU per container", "cores", data.cpu, millicores, "no CPU use recorded"],
    ["Memory per container", "working set", data.memory, (v) => bytes(v), "no memory use recorded"],
    ["CPU throttled", "% of periods at the limit", data.throttled, (v) => `${Math.round(v)}%`, "never throttled (or no CPU limit)"],
    [data.host_network ? "Network (host network: not the pod's own)" : "Network", "bytes/s", data.network, (v) => rate(v), "no traffic recorded"],
    ["Network errors", "per second", data.network_errors, (v) => v.toFixed(2), "no network errors"],
    ["Restarts", "per step", data.restarts, (v) => v.toFixed(0), "no restarts"],
  ];
  const has = (s: ObsPodDetail["cpu"]) => s.some((x) => x.points.some((p) => p.v));
  const quiet = charts.filter(([, , s]) => !has(s));
  return <>
    <div className="obs-chart-grid">{charts.filter(([, , s]) => has(s)).map(([title, hint, series, format]) =>
      <TimeChart key={title} title={title} hint={hint} series={series} rangeKey={data.range} format={format} />)}</div>
    {quiet.length > 0 && <p className="muted">In this range: {quiet.map(([title, , , , note]) => `${title.split(" (")[0].toLowerCase()}: ${note}`).join("; ")}.</p>}
  </>;
}

// Stable for useMorePages.
const podLines = (p: ObsLogs) => p.lines;
const podLineKey = (l: ObsLogs["lines"][number]) => `${l.time}|${l.pod}|${l.message}`;
const podTraces = (p: ObsTraces) => p.traces;
const podTraceKey = (t: ObsTraces["traces"][number]) => t.trace_id;

function PodLogs({ api, workspace, range, pod }: Props) {
  const nav = useObsNav();
  const [level, setLevel] = useState("");
  const { data, error } = usePageData<ObsLogs>(() => api.logs(workspace.cluster, workspace.project, range, { search: `pod:${pod}`, level: level || undefined }), [api, workspace.cluster, workspace.project, range, pod, level]);
  const pages = useMorePages(data, logPages(podLines, podLineKey, (before) => api.logs(workspace.cluster, workspace.project, range, { search: `pod:${pod}`, level: level || undefined, before })), `${workspace.cluster}|${workspace.project}|${range}|${pod}|${level}`);
  return <>
    <div className="obs-filter-bar"><label><span>Level</span><select value={level} onChange={(e) => setLevel(e.target.value)}>
      {["", "error", "warn", "info", "debug"].map((l) => <option key={l} value={l}>{l || "All levels"}</option>)}</select></label>
      <small className="muted">The pod's own log stream, newest first.</small></div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : !data.lines.length
      ? <p className="muted obs-empty">No log lines from this pod in this range{level ? ` at level ${level}` : ""}. The agent ships logs only from the namespaces it is set to collect; widen the range or check the agent's log settings.</p>
      : <LogTable lines={pages.rows} onTrace={(id) => nav?.open({ kind: "trace", id })} showService footer={pages.footer} />}
  </>;
}

function PodTraces({ api, workspace, range, pod }: Props) {
  const [errors, setErrors] = useState(false);
  const { data, error } = usePageData<ObsTraces>(() => api.traces(workspace.cluster, workspace.project, range, { search: `pod:${pod}`, errors }), [api, workspace.cluster, workspace.project, range, pod, errors]);
  const pages = useMorePages(data, samplePages(podTraces, podTraceKey, (round) => api.traces(workspace.cluster, workspace.project, range, { search: `pod:${pod}`, errors, round })), `${workspace.cluster}|${workspace.project}|${range}|${pod}|${errors}`);
  const { page: shown, pager } = usePaged(pages.rows, `${range}|${pod}|${errors}`);
  return <>
    <div className="obs-filter-bar"><label className="obs-check"><input type="checkbox" checked={errors} onChange={(e) => setErrors(e.target.checked)} /> Errors only</label>
      <small className="muted">Requests this pod served or made. Open one for its spans, logs and the line that failed.</small></div>
    {error ? <LoadError message={error} /> : !data ? <Skeleton lines={6} /> : !data.traces.length
      ? <p className="muted obs-empty">No traces from this pod in this range. Spans come from HTTP, gRPC and database calls the agent sees, or from an OpenTelemetry SDK in the app.</p>
      : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
        <thead><tr><th>Request</th><th>Service</th><th>Start</th><th className="num">Duration</th><th className="num">Spans</th><th className="num">Errors</th></tr></thead>
        <tbody>{shown.map((t) => <tr key={t.trace_id} className={t.errors ? "obs-event-row is-bad" : ""}>
          <td><EntityLink entity={{ kind: "trace", id: t.trace_id }}>{t.root_name || t.trace_id.slice(0, 16)}</EntityLink></td>
          <td><EntityLink entity={{ kind: "service", name: t.root_service }} /></td>
          <td>{when(t.start)}</td><td className="num">{ms(t.duration_ms)}</td><td className="num">{t.spans ?? t.matched_spans}</td><td className={`num${t.errors ? " is-bad" : ""}`}>{t.errors ?? 0}</td>
        </tr>)}</tbody>
      </table></div>}
    {data && data.traces.length > 0 && <div className="obs-trace-foot">{pages.footer}{pager}</div>}
  </>;
}

function PodNetwork({ api, workspace, range, pod, namespace, data }: Props & { data: ObsPodDetail }) {
  const net = usePageData<ObsNetwork>(() => api.network(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const flows = usePageData<ObsNetworkFlows>(() => api.networkFlows(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const http = net.data?.pods.find((p) => p.pod === pod && p.namespace === namespace);
  const mine = (flows.data?.flows ?? []).filter((f) => f.source.endsWith(`/${pod}`) || f.source === pod || f.destination.endsWith(`/${pod}`) || f.destination === pod);
  const peer = (name: string, kind: string, ns: string) => {
    const short = name.includes("/") ? name.slice(name.indexOf("/") + 1) : name;
    return kind === "pod" && ns ? <EntityLink entity={{ kind: "pod", namespace: ns, name: short }} code /> : <code>{short}</code>;
  };
  return <>
    <div className="card-grid obs-stats">
      <Stat label="HTTP served" value={http?.http_rps == null ? "-" : `${perSecond(http.http_rps)}/s`} note={http?.http_mean_ms == null ? "no HTTP seen" : `mean ${ms(http.http_mean_ms)}`} />
      <Stat label="HTTP errors" value={http?.http_error_pct == null ? "-" : pct(http.http_error_pct)} state={(http?.http_error_pct ?? 0) > 5 ? "bad" : undefined} />
      <Stat label="Received" value={rate(http?.rx_bytes_per_sec ?? null)} note={data.host_network ? "node's traffic (host network)" : undefined} />
      <Stat label="Sent" value={rate(http?.tx_bytes_per_sec ?? null)} />
    </div>
    {data.dns && <div className="card-grid obs-stats">
      <Stat label="DNS queries" value={data.dns.requests_per_sec == null ? "-" : `${perSecond(data.dns.requests_per_sec)}/s`} note={data.dns.mean_latency_ms == null ? undefined : `mean ${data.dns.mean_latency_ms < 1 ? `${data.dns.mean_latency_ms.toFixed(2)} ms` : ms(data.dns.mean_latency_ms)}`} />
      <Stat label="DNS failures" value={data.dns.error_pct == null ? "-" : pct(data.dns.error_pct)} note="SERVFAIL, REFUSED, FORMERR, NOTIMP" state={(data.dns.error_pct ?? 0) >= 5 ? "bad" : undefined} />
      <Stat label="DNS not found" value={data.dns.nxdomain_pct == null ? "-" : pct(data.dns.nxdomain_pct)} note="NXDOMAIN, often a search-domain artefact" />
      <Stat label="DNS no answer" value={data.dns.timeouts_per_sec == null ? "-" : `${perSecond(data.dns.timeouts_per_sec)}/s`} state={(data.dns.timeouts_per_sec ?? 0) > 0 ? "warn" : undefined} />
    </div>}
    <section className="obs-section"><h4>Who it talks to ({mine.length})</h4>
      {!flows.data ? <Skeleton lines={3} /> : !flows.data.available ? <EmptyState kind="not-collected" what="Connection flows need the flows exporter running next to the agent in this cluster." /> : !mine.length
        ? <p className="muted obs-empty">No connections from or to this pod were recorded in this range.</p>
        : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Direction</th><th>Peer</th><th className="num">Requests/s</th><th className="num">Latency</th><th className="num">Sent</th><th className="num">Received</th></tr></thead>
          <tbody>{mine.map((f, i) => {
            const out = f.source.endsWith(`/${pod}`) || f.source === pod;
            return <tr key={i}><td>{out ? "→ calls" : "← called by"}</td>
              <td>{out ? peer(f.destination, f.destination_kind, f.destination_namespace) : peer(f.source, f.source_kind, f.source_namespace)}<small className="muted obs-block">{out ? f.destination_kind : f.source_kind}</small></td>
              <td className="num">{f.requests_per_sec == null ? "-" : f.requests_per_sec.toFixed(2)}</td><td className="num">{f.latency_ms == null ? "-" : ms(f.latency_ms)}</td>
              <td className="num">{rate(f.sent_bytes_per_sec)}</td><td className="num">{rate(f.recv_bytes_per_sec)}</td></tr>;
          })}</tbody>
        </table></div>}
    </section>
  </>;
}

export function EventList({ events, empty }: { events: ObsEvent[]; empty?: string }) {
  // One explanation per reason: a pod repeating BackOff needs it once.
  const explained = new Set<string>();
  if (!events.length) return <p className="muted obs-empty">{empty ?? "No Kubernetes events for this pod in this range. Events are kept by the cluster for about an hour, so older ones are gone."}</p>;
  return <ul className="obs-finding-list">{events.map((e, i) => <li key={i} className={`is-${e.severity === "bad" ? "bad" : e.severity === "warn" ? "warn" : "info"}`}>
    <div className="obs-finding-head"><span className={`obs-chip is-${e.severity === "info" ? "ok" : e.severity}`}>{e.title.split(" ").pop()}</span><small className="muted">{when(e.time)}</small></div>
    <p>{e.detail}</p>
    {(() => {
      const reason = e.reason || e.title.split(" ").pop() || "";
      if (e.severity === "info" || e.severity === "ok" || explained.has(reason)) return null;
      const x = explainEvent(e);
      if (!x) return null;
      explained.add(reason);
      return <details className="obs-explain-more"><summary>Why, and what to check</summary><ExplainCard x={x} compact /></details>;
    })()}
  </li>)}</ul>;
}

function PodSecurity({ api, workspace, range, namespace, data }: Props & { data: ObsPodDetail }) {
  const kind = data.workload_kind === "Pod" ? "" : data.workload_kind;
  const sec = usePageData<ObsSecurityWorkload>(() => api.securityWorkload(workspace.cluster, workspace.project, range, namespace, data.workload, kind), [api, workspace.cluster, workspace.project, range, namespace, data.workload, kind]);
  return <>
    <section className="obs-section"><h4>Images</h4><ul className="obs-chip-list">{data.containers.map((c) => <li key={c.name}><code className="muted">{c.name}</code>{" "}
      {c.image_id ? <EntityLink entity={{ kind: "image", name: c.image_id }} code>{c.image || c.image_id}</EntityLink> : <span className="muted">not reported</span>}</li>)}</ul></section>
    {sec.error ? <p className="muted obs-empty">No security scan for this pod's workload yet. Images are scanned after the agent reports them; a new image takes a few minutes.</p> : !sec.data ? <Skeleton lines={4} /> : <>
      <div className="card-grid obs-stats">
        <Stat label="Critical" value={String(sec.data.counts.critical)} state={sec.data.counts.critical ? "bad" : undefined} />
        <Stat label="High" value={String(sec.data.counts.high)} state={sec.data.counts.high ? "warn" : undefined} />
        <Stat label="Medium" value={String(sec.data.counts.medium)} /><Stat label="Configuration" value={String(sec.data.controls.length)} note="failed checks" state={sec.data.controls.length ? "warn" : undefined} />
      </div>
      {sec.data.controls.length > 0 && <section className="obs-section"><h4>Configuration</h4><ul className="obs-finding-list">{sec.data.controls.map((c) => <li key={c.key} className={`is-${c.severity === "critical" ? "bad" : c.severity === "high" ? "warn" : "info"}`}>
        <div className="obs-finding-head"><span className="obs-chip">{c.severity}</span><strong>{c.title || c.control}</strong></div>{c.remediation && <p className="muted">{c.remediation}</p>}</li>)}</ul></section>}
      <section className="obs-section"><h4>Vulnerabilities ({sec.data.vulnerabilities.length})</h4>
        {!sec.data.vulnerabilities.length ? <p className="muted obs-empty">No known vulnerabilities in this workload's images.</p> : <div className="table-wrap ui-analytics-table-shell"><table className="ui-analytics-table obs-table">
          <thead><tr><th>Severity</th><th>Vulnerability</th><th>Package</th><th>Installed</th><th>Fixed in</th><th>Container</th></tr></thead>
          <tbody>{sec.data.vulnerabilities.map((v) => <tr key={`${v.container}|${v.id}|${v.package}`}><td><span className={`obs-chip is-${v.severity === "critical" ? "bad" : v.severity === "high" ? "warn" : "info"}`}>{v.severity}</span></td>
            <td><EntityLink entity={{ kind: "cve", id: v.id }} code /></td><td><code>{v.package}</code></td><td>{v.version}</td><td>{v.fixed || <span className="muted">no fix yet</span>}</td><td><code>{v.container}</code></td></tr>)}</tbody>
        </table></div>}
      </section>
    </>}
  </>;
}
