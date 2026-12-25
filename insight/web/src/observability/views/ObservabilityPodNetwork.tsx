import { useMemo, type ReactNode } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsDns, ObsDnsPod, ObsNetwork, ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { dnsShare, shareTone, spreadByWorkload, spreadOf, type SpreadGroup, type SpreadTone } from "../domain/podSpread.ts";
import { rate as perSecond } from "../domain/rate.ts";
import { EmptyState, LoadError, Stat, TimeChart, fixed, ms, pct, usePageData } from "./observabilityShared.tsx";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";

// The Network page's tabs per pod: DNS lookups, and traffic with the HTTP it carried.

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

function bytesPerSecond(value: number | null): string {
  if (value === null) return "-";
  if (value >= 1 << 20) return `${(value / (1 << 20)).toFixed(1)} MiB/s`;
  return `${(value / 1024).toFixed(1)} KiB/s`;
}

/** Under a second of delay needs a decimal; the rest reads as whole milliseconds. */
const dnsLatency = (v: number | null) => (v === null ? "-" : v < 1 ? `${v.toFixed(2)} ms` : ms(v));
const TONE_CLASS: Record<SpreadTone, string> = { bad: " is-bad", warn: " is-warn", ok: "", idle: "" };
const rowClass = (tone: SpreadTone) => (tone === "bad" || tone === "warn" ? `obs-event-row is-${tone}` : undefined);
const RANK: Record<SpreadTone, number> = { bad: 0, warn: 1, ok: 2, idle: 2 };
const TILES = 24;

/** "payments", "payments and checkout", "payments, checkout and 3 more". */
function namesOf(groups: SpreadGroup[]): ReactNode {
  const shown = groups.length > 3 ? 2 : groups.length, more = groups.length - shown;
  return groups.slice(0, shown).map((g, i) => <span key={`${g.namespace}/${g.workload}`}>{i === 0 ? "" : i === shown - 1 && !more ? " and " : ", "}<strong>{g.workload}</strong></span>).concat(more ? [<span key="more"> and {more} more</span>] : []);
}

/** One square per pod under its workload: a whole red row is a workload's fault, red everywhere is what they share. */
function WorkloadSpread({ title, hint, groups, say, what }: { title: string; hint: string; groups: SpreadGroup[]; say: ReactNode; what: string }) {
  const nav = useObsNav();
  const shown = groups.slice(0, TILES);
  return <section className="card obs-spread">
    <div className="obs-chart-heading"><h3>{title}</h3><small className="muted">{hint}</small></div>
    <p>{say}</p>
    <ul>{shown.map((g, i) => <li key={`${g.namespace}/${g.workload}`} className={g.troubled ? `is-${g.tone}` : undefined} style={{ ["--i" as string]: i }}>
      <div><EntityLink entity={{ kind: "workload", namespace: g.namespace, name: g.workload }}>{g.workload}</EntityLink><small className="muted">{g.namespace}</small></div>
      <div className="obs-spread-pods">{g.pods.map((p) => <button key={p.pod} type="button" className={`is-${p.tone}`} title={`${p.pod}: ${p.share === null ? "no reading" : `${pct(p.share)} ${what}`}`} aria-label={`Open ${p.pod}, ${p.share === null ? "no reading" : `${pct(p.share)} ${what}`}`}
        onClick={() => nav?.open({ kind: "pod", namespace: p.namespace, name: p.pod })} />)}</div>
      <small className={g.troubled ? "" : "muted"}>{g.share === null ? "no reading" : g.troubled ? `up to ${pct(g.share)} ${what}, ${g.troubled} of ${g.pods.length} pods` : "fine"}</small>
    </li>)}</ul>
    {groups.length > shown.length && <small className="muted">The {shown.length} worst of {groups.length} workloads; the table has every pod.</small>}
  </section>;
}

const dnsTone = (p: ObsDnsPod) => shareTone(dnsShare(p));

/** Pods ranked by how badly their DNS lookups go, and whether it is one workload's names or the resolver. */
export function DnsView({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsDns>(() => api.dns(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const groups = useMemo(() => spreadByWorkload<ObsDnsPod>(data?.pods ?? [], dnsShare), [data]);
  const rows = useMemo(() => [...(data?.pods ?? [])].sort((a, b) => RANK[dnsTone(a)] - RANK[dnsTone(b)] || (dnsTone(a) === "ok" || dnsTone(a) === "idle" ? 0 : (dnsShare(b) ?? 0) - (dnsShare(a) ?? 0))), [data]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.available || !data.pods.length) return <EmptyState kind="not-collected" what="DNS is read by the node agent's network capture from version 0.15.5." />;
  const requests = data.pods.reduce((t, p) => t + (p.requests_per_sec ?? 0), 0);
  const timeouts = data.pods.reduce((t, p) => t + (p.timeouts_per_sec ?? 0), 0);
  const failing = rows.filter((p) => RANK[dnsTone(p)] < 2);
  const spread = spreadOf(groups), bad = groups.filter((g) => g.troubled);
  const lostShare = requests ? (100 * timeouts) / requests : null;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="DNS queries" value={`${perSecond(requests)}/s`} note={`${data.pods.length} pods`} />
      <Stat label="No answer" value={`${perSecond(timeouts)}/s`} note={lostShare ? `${pct(lostShare)} of queries, no reply within 5 seconds` : "no reply within 5 seconds"} state={failing.some((p) => p.timeouts_per_sec) ? "warn" : undefined} />
      <Stat label="Pods with failures" value={String(failing.length)} note="at least 1% of their queries" state={failing.some((p) => dnsTone(p) === "bad") ? "bad" : failing.length ? "warn" : undefined} />
    </div>
    <WorkloadSpread title="Lookups by workload" hint="one square per pod" groups={groups} what="fail" say={spread === "none" ? "No pod loses more than 1% of its lookups."
      : spread === "everywhere" ? <><strong>{bad.length} of {groups.length} workloads</strong> lose lookups, so look at what they share first: the cluster's resolver (CoreDNS) and the servers it forwards to.</>
        : spread === "pods" ? <>Only some pods of {namesOf(bad)} lose lookups while their siblings are fine, so look at those pods' nodes first.</>
          : <>Only {namesOf(bad)} lose{bad.length === 1 ? "s" : ""} lookups. The resolver answers everyone else, so look at the names {bad.length === 1 ? "it asks" : "they ask"} for and at {bad.length === 1 ? "its" : "their"} network policy.</>} />
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Namespace</th><th>Pod</th><th className="num">Queries/s</th><th className="num">Failed</th><th className="num">Not found</th><th className="num">No answer/s</th><th className="num">Average time</th></tr></thead>
        <tbody>{rows.map((p) => { const tone = dnsTone(p); return <tr key={`${p.namespace}/${p.pod}`} className={rowClass(tone)}>
          <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td>
          <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td>
          <td className="num">{perSecond(p.requests_per_sec)}</td>
          <td className={`num${TONE_CLASS[shareTone(p.error_pct)]}`}>{pct(p.error_pct)}</td>
          <td className="num">{pct(p.nxdomain_pct)}</td>
          <td className={`num${p.timeouts_per_sec ? TONE_CLASS[tone] : ""}`}>{perSecond(p.timeouts_per_sec)}</td>
          <td className="num">{dnsLatency(p.mean_latency_ms)}</td>
        </tr>; })}</tbody>
      </table>
    </div>
    <p className="muted">Failed is the share of a pod's queries the resolver could not answer (SERVFAIL, REFUSED, FORMERR or NOTIMP). Not found is NXDOMAIN, a name that does not exist; it is often normal, because pods try each search domain in turn before the real name, so a high share alone is not a fault. Averaged over the last 5 minutes, worst pods first.</p>
  </div>;
}

export function PodTraffic({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsNetwork>(() => api.network(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const groups = useMemo(() => spreadByWorkload(data?.pods ?? [], (p) => p.http_error_pct), [data]);
  // Pods that answer with errors first; the rest stay in the server's order.
  const rows = useMemo(() => [...(data?.pods ?? [])].sort((a, b) => RANK[shareTone(a.http_error_pct)] - RANK[shareTone(b.http_error_pct)] || (RANK[shareTone(a.http_error_pct)] < 2 ? b.http_error_pct! - a.http_error_pct! : 0)), [data]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.pods.length) return <p className="muted obs-empty">No pod traffic for this workspace yet.</p>;
  const http = data.http_status.reduce((sum, s) => sum + s.count, 0);
  const http5xx = data.http_status.filter((s) => s.name.startsWith("5")).reduce((sum, s) => sum + s.count, 0);
  const share = http ? (100 * http5xx) / http : null, tone = shareTone(share);
  const spread = spreadOf(groups), bad = groups.filter((g) => g.troubled);
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Inbound" value={bytesPerSecond(data.rx_bytes_per_sec)} />
      <Stat label="Outbound" value={bytesPerSecond(data.tx_bytes_per_sec)} />
      <Stat label="Interface errors" value={perSecond(data.errors_per_sec)} note="per second" state={data.errors_per_sec ? "warn" : undefined} />
      <Stat label="HTTP captured" value={`${perSecond(http)}/s`} note={share !== null ? `${pct(share)} 5xx` : "no SDK, from eBPF"} state={tone === "bad" || tone === "warn" ? tone : undefined} />
    </div>
    <div className="obs-chart-grid">
      {data.pending?.includes("traffic") ? <><Skeleton lines={5} label="Loading inbound traffic" /><Skeleton lines={5} label="Loading outbound traffic" /></> : <>
        <TimeChart title="Inbound per pod" hint="top 10" series={data.receive} rangeKey={data.range} format={bytesPerSecond} />
        <TimeChart title="Outbound per pod" hint="top 10" series={data.transmit} rangeKey={data.range} format={bytesPerSecond} />
      </>}
    </div>
    {groups.some((g) => g.share !== null) && <WorkloadSpread title="HTTP errors by workload" hint="one square per pod" groups={groups} what="answered 5xx" say={spread === "none" ? "No pod answers 1% of its requests or more with a 5xx."
      : spread === "pods" ? <>Only some pods of {namesOf(bad)} answer with errors while their siblings are fine: compare those pods' nodes and versions.</>
        : spread === "everywhere" ? <><strong>{bad.length} of {groups.length} workloads</strong> answer with errors. One failing service shows in all its callers, so start with the one that fails most: <strong>{bad[0].workload}</strong>.</>
          : <>{namesOf(bad)} answer{bad.length === 1 ? "s" : ""} with errors; the other workloads do not.{bad.length > 1 && <> One failing service shows in its callers too, so start with the one that fails most: <strong>{bad[0].workload}</strong>.</>}</>} />}
    <div className="table-wrap ui-analytics-table-shell">
      <table className="ui-analytics-table obs-table">
        <thead><tr><th>Namespace</th><th>Pod</th><th className="num">Inbound</th><th className="num">Outbound</th><th className="num">Error/s</th><th className="num">HTTP/s</th><th className="num">HTTP error</th><th className="num">Average HTTP</th></tr></thead>
        <tbody>{rows.map((p) => <tr key={`${p.namespace}/${p.pod}`} className={rowClass(shareTone(p.http_error_pct))}>
          <td><EntityLink entity={{ kind: "namespace", name: p.namespace }} /></td>
          <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} code /></td>
          <td className="num">{bytesPerSecond(p.rx_bytes_per_sec)}</td>
          <td className="num">{bytesPerSecond(p.tx_bytes_per_sec)}</td>
          <td className={`num${p.errors_per_sec ? " is-warn" : ""}`}>{perSecond(p.errors_per_sec)}</td>
          <td className="num">{fixed(p.http_rps, 2)}</td>
          <td className={`num${TONE_CLASS[shareTone(p.http_error_pct)]}`}>{pct(p.http_error_pct)}</td>
          <td className="num">{ms(p.http_mean_ms)}</td>
        </tr>)}</tbody>
      </table>
    </div>
    <p className="muted">Traffic from container statistics; the HTTP columns come from Pixie (eBPF) without an SDK, averaged over the last 30 seconds.</p>
  </div>;
}
