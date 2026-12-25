import { useMemo, useState } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsNetworkFlows, ObsWorkspace } from "../api/observability.ts";
import { EmptyState, Stat, ms, usePageData, LoadError } from "./observabilityShared.tsx";
import { FacetPanel, QueryBar, type Facet } from "./observabilityKit.tsx";
import { formatQuery, matchesQuery, parseQuery } from "../domain/observabilityQuery.ts";
import { groupFlows, type FlowGroup, type GroupedFlow } from "../domain/observabilityFlows.ts";
import { useUrlFilter } from "./observabilityUrl.ts";
import { useWidth } from "./ObservabilityRootCause.tsx";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { END_LABELS, END_SUBS, FLOW_BOX_W, layoutFlows, type FlowNode } from "../domain/observabilityFlowLayout.ts";
import type { ObsEntity } from "../domain/observabilityEntity.ts";
import { flowTrouble, sharedEnd, troubleFirst } from "../domain/flowTrouble.ts";
import type { FlowEnd } from "../domain/observabilityFlows.ts";

// Phase 11.7: Datadog's Cloud Network Monitoring for a workspace — who talks
// to whom, how much, over how many connections, grouped by workload, pod or
// namespace, as a table and a source → destination map. Ends Pixie could not
// name are "external" (public addresses) or "unresolved" (private ones).

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }

/** Bytes per second in the unit that keeps a small flow readable. */
/** From 1000 KiB up a rate reads in MiB: "1.0 MiB/s", not "1000.0 KiB/s". */
const rate = (v: number) => (v >= 1024 * 999.95 ? `${(v / 1048576).toFixed(1)} MiB/s` : v >= 1024 ? `${(v / 1024).toFixed(1)} KiB/s` : `${Math.round(v)} B/s`);
const GROUPS: Array<[FlowGroup, string]> = [["workload", "Workload"], ["pod", "Pod"], ["namespace", "Namespace"]];
/** A flow end as something to open: pod and workload names may carry "namespace/". */
function flowEntity(end: FlowEnd): ObsEntity | null {
  const name = end.name.includes("/") ? end.name.slice(end.name.indexOf("/") + 1) : end.name;
  const namespace = end.namespace || (end.name.includes("/") ? end.name.split("/")[0] : "");
  if (end.kind === "namespace") return { kind: "namespace", name: end.name };
  // A Kubernetes Service here is not an APM service, so it stays text.
  if ((end.kind === "pod" || end.kind === "workload") && namespace) return { kind: end.kind, namespace, name };
  return null;
}

const KIND_LABELS: Record<string, string> = { workload: "workload", pod: "pod", service: "service", namespace: "namespace", external: "outside the cluster", unresolved: "not resolved" };
const MAP_EDGES = 15;

/** One end of a flow as the map shows it: the name, then what it is and where; the catch-all ends read in words. */
function FlowEndCell({ end }: { end: GroupedFlow["source"] }) {
  if (END_LABELS[end.kind]) return <td><strong>{END_LABELS[end.kind]}</strong><small className="muted obs-block">{END_SUBS[end.kind]}</small></td>;
  const slash = end.name.indexOf("/");
  const short = slash > 0 ? end.name.slice(slash + 1) : end.name;
  const where = end.namespace || (slash > 0 ? end.name.slice(0, slash) : "");
  return <td className="obs-clip" title={end.name}><EntityLink entity={flowEntity(end)} code>{short}</EntityLink>
    <small className="muted obs-block">{KIND_LABELS[end.kind] ?? end.kind}{where && where !== short ? ` · ${where}` : ""}</small></td>;
}
/** Lines this thick and up carry their rate as a label; the rest say it on hover. */
const LABELLED = 4;

const perSecond = (v: number) => (v < 0.1 && v > 0 ? "< 0.1" : v.toFixed(1));
const IN_WORDS: Record<string, string> = { external: "public addresses outside the cluster", unresolved: "private addresses with no name" };
const endName = (end: FlowEnd) => IN_WORDS[end.kind] ?? (end.name.includes("/") ? end.name.slice(end.name.indexOf("/") + 1) : end.name);
const TROUBLES_SAID = 3;

/** Which flows fail and what they share, before the map of how much they carry. */
function FlowTroubles({ flows }: { flows: GroupedFlow[] }) {
  const bad = flows.filter((f) => flowTrouble(f));
  if (!bad.length) return null;
  const shared = sharedEnd(bad);
  return <section className={`obs-callout obs-flow-trouble${bad.some((f) => flowTrouble(f)!.severity === "bad") ? " is-bad" : " is-warn"}`}>
    <strong>{bad.length === 1 ? "1 flow is in trouble" : `${bad.length} flows are in trouble`}{shared && `, ${shared.count === shared.of ? "all" : `${shared.count} of ${shared.of}`} ${shared.side === "destination" ? "to" : "from"} ${endName({ name: shared.name, kind: shared.kind, namespace: "" })}`}</strong>
    <ul>{bad.slice(0, TROUBLES_SAID).map((f) => { const t = flowTrouble(f)!;
      return <li key={`${f.source.name}>${f.destination.name}`}><EntityLink entity={flowEntity(f.source)}>{endName(f.source)}</EntityLink> to <EntityLink entity={flowEntity(f.destination)}>{endName(f.destination)}</EntityLink>: {[
        t.failing && `${perSecond(f.connectFailed!)} connections a second are refused or time out`,
        t.lossy && `about ${t.lossPct!.toFixed(t.lossPct! < 10 ? 1 : 0)}% of its segments are sent again`].filter(Boolean).join(", and ")}</li>; })}
      {bad.length > TROUBLES_SAID && <li className="muted">and {bad.length - TROUBLES_SAID} more, on top of the table</li>}</ul>
    <small className="muted">Refused or timed out points at the destination or a firewall; segments sent again point at the network between them.</small>
  </section>;
}

/** Sources on the left, destinations on the right, the largest flows only, lines as thick as their traffic. */
function FlowMap({ flows }: { flows: GroupedFlow[] }) {
  const nav = useObsNav();
  const [canvas, room] = useWidth();
  const layout = useMemo(() => layoutFlows(flows, MAP_EDGES, room || undefined), [flows, room]);
  const { boxWidth, boxHeight } = layout, narrow = boxWidth < FLOW_BOX_W;
  const [hot, setHot] = useState<string | null>(null);
  const widest = Math.max(1, ...layout.links.map((l) => l.bytes));
  const labelled = useMemo(() => new Set([...layout.links].sort((a, b) => b.bytes - a.bytes).slice(0, LABELLED).map((l) => `${l.from}>${l.to}`)), [layout]);
  const near = useMemo(() => {
    if (!hot) return null;
    const ids = new Set([hot]);
    for (const l of layout.links) { if (l.from === hot) ids.add(l.to); if (l.to === hot) ids.add(l.from); }
    return ids;
  }, [hot, layout]);
  if (!flows.length) return null;
  const openNode = (n: FlowNode) => {
    const entity = flowEntity({ name: n.name, kind: n.kind, namespace: n.namespace });
    if (entity && nav) nav.open(entity);
  };
  return <section className="card obs-flowmap" aria-label="Flow map">
    <header className="obs-flowmap-head"><span>Source</span><span className="muted">{layout.hidden ? `${flows.some((f) => flowTrouble(f)) ? "flows in trouble and " : ""}the largest, ${MAP_EDGES} of ${flows.length}; line width is traffic` : "line width is traffic"}</span><span>Destination</span></header>
    <div className="obs-flowmap-canvas" ref={canvas}>
      <svg viewBox={`0 0 ${layout.width} ${layout.height}`} width={layout.width} height={layout.height} role="img" aria-label={`Network flows between ${layout.nodes.length} ends`} onMouseLeave={() => setHot(null)}>
        {layout.links.map((l) => {
          const key = `${l.from}>${l.to}`;
          const lit = near ? near.has(l.from) && near.has(l.to) : false;
          const width = 1.5 + 9 * (l.bytes / widest);
          const outside = l.flow.destination.kind === "external";
          const trouble = flowTrouble(l.flow);
          return <g key={key} className={`obs-flowmap-link${trouble ? ` is-${trouble.severity}` : outside ? " is-outside" : ""}${lit ? " is-hot" : ""}`} opacity={near && !lit ? 0.12 : 1}>
            <path d={l.path} strokeWidth={width}><title>{`${l.flow.source.name} → ${l.flow.destination.name}\n${rate(l.flow.sent)} sent, ${rate(l.flow.recv)} received, ${Math.round(l.flow.connections)} connections${trouble?.failing ? `\n${perSecond(l.flow.connectFailed!)} connections a second fail` : ""}${trouble?.lossy ? `\nabout ${trouble.lossPct!.toFixed(1)}% sent again` : ""}`}</title></path>
            {!narrow && (lit || (!near && labelled.has(key))) && <text x={l.labelX} y={l.labelY} textAnchor="end">{rate(l.bytes)}</text>}
          </g>;
        })}
        {layout.nodes.map((n) => {
          const open = Boolean(flowEntity({ name: n.name, kind: n.kind, namespace: n.namespace }));
          return <g key={n.id} className={`obs-flowmap-node is-${n.kind}${open ? " is-open" : ""}`} transform={`translate(${n.x} ${n.y})`} opacity={near && !near.has(n.id) ? 0.35 : 1}
            onMouseEnter={() => setHot(n.id)} onFocus={() => setHot(n.id)} onBlur={() => setHot(null)} onClick={() => openNode(n)}
            tabIndex={open ? 0 : undefined} role={open ? "button" : undefined} aria-label={`${n.label}, ${n.sub}, ${rate(n.bytes)}`} onKeyDown={(e) => { if (e.key === "Enter") openNode(n); }}>
            <rect width={boxWidth} height={boxHeight} rx={8} />
            <text x={12} y={19} className="obs-flowmap-label">{shorten(n.label, labelChars(boxWidth))}</text>
            <text x={12} y={35} className="obs-flowmap-sub">{shorten(n.sub, subChars(boxWidth, narrow ? "" : rate(n.bytes)))}</text>
            <text x={narrow ? 12 : boxWidth - 12} y={narrow ? 50 : 35} textAnchor={narrow ? "start" : "end"} className="obs-flowmap-rate">{rate(n.bytes)}</text>
            <title>{n.name}</title>
          </g>;
        })}
      </svg>
    </div>
  </section>;
}

const shorten = (text: string, length: number) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);
/** Roughly how many characters fit across a box: the name in bold small text, the namespace beside its rate in extra-small text. */
const labelChars = (box: number) => Math.floor((box - 24) / 7.6);
const subChars = (box: number, rateText: string) => Math.max(6, Math.floor((box - 24 - 10) / 5.9) - rateText.length);

export function NetworkFlowsView({ api, workspace, range, tick }: TabProps) {
  const { data, error } = usePageData<ObsNetworkFlows>(() => api.networkFlows(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const [state, setState] = useUrlFilter<{ search?: string; group?: FlowGroup }>("flows", {});
  const search = state.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  const group = state.group ?? "workload";
  const grouped = useMemo(() => groupFlows(data?.flows ?? [], group), [data, group]);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={6} />;
  if (!data.available) return <EmptyState kind="not-collected" what="Network flows need the flows exporter running next to the agent in this cluster." />;
  const rows = troubleFirst(grouped.filter((f) => matchesQuery({ source: f.source.name, destination: f.destination.name, source_namespace: f.source.namespace, destination_namespace: f.destination.namespace, destination_kind: f.destination.kind }, query)));
  const facetOf = (key: string, label: string, value: (f: GroupedFlow) => string, labels?: Record<string, string>): Facet => {
    const m = new Map<string, number>();
    for (const f of grouped) { const v = value(f); if (v) m.set(v, (m.get(v) ?? 0) + 1); }
    return { key, label, labels, values: [...m.entries()].map(([v, count]) => ({ value: v, count })).sort((a, b) => b.count - a.count) };
  };
  const facets = [facetOf("source_namespace", "Source namespace", (f) => f.source.namespace), facetOf("destination_namespace", "Destination namespace", (f) => f.destination.namespace),
    facetOf("destination_kind", "Destination type", (f) => f.destination.kind, KIND_LABELS)];
  const total = rows.reduce((t, f) => ({ sent: t.sent + f.sent, recv: t.recv + f.recv, conns: t.conns + f.connections }), { sent: 0, recv: 0, conns: 0 });
  const external = rows.filter((f) => f.destination.kind === "external").reduce((t, f) => t + f.sent + f.recv, 0);
  // An agent that does not count them leaves the column out rather than a row of dashes.
  const hasRetransmits = grouped.some((f) => f.retransmits !== null);
  const hasFailed = grouped.some((f) => f.connectFailed !== null);
  return <div className="obs-explorer">
    <FacetPanel facets={facets} query={query} onChange={(next) => setState({ ...state, search: formatQuery(next) || undefined })} />
    <div className="obs-explorer-main">
      <div className="obs-filter-bar">
        <label><span>Group by</span><select aria-label="Group flows by" value={group} onChange={(e) => setState({ ...state, group: e.target.value as FlowGroup })}>{GROUPS.map(([id, label]) => <option key={id} value={id}>{label}</option>)}</select></label>
      </div>
      <QueryBar value={search} onSubmit={(next) => setState({ ...state, search: next || undefined })} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. destination_kind:external -source_namespace:kube-system" />
      <div className="card-grid obs-stats">
        <Stat label="Flows" value={String(rows.length)} />
        <Stat label="Sent" value={rate(total.sent)} note="source → destination" />
        <Stat label="Received" value={rate(total.recv)} note="destination → source" />
        <Stat label="Outside the cluster" value={rate(external)} />
      </div>
      <FlowTroubles flows={rows} />
      <FlowMap flows={rows} />
      {!rows.length ? <p className="muted obs-empty">No flows match.</p> : <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table obs-flow-table">
          <thead><tr><th>Source</th><th>Destination</th><th className="num" title="To the destination, and back from it below">Sent / received</th><th className="num" title="Open connections">Conns</th><th className="num" title="Requests per second">Req/s</th><th className="num">Latency</th>{hasRetransmits && <th className="num" title="TCP segments sent again, per second">Resent/s</th>}{hasFailed && <th className="num" title="Connection attempts refused or timed out, per second">Failed/s</th>}</tr></thead>
          <tbody>{rows.map((f) => { const t = flowTrouble(f); return <tr key={`${f.source.kind}:${f.source.name}→${f.destination.kind}:${f.destination.name}`} className={t ? `obs-event-row is-${t.severity}` : undefined}>
            <FlowEndCell end={f.source} />
            <FlowEndCell end={f.destination} />
            <td className="num">{rate(f.sent)}<small className="muted obs-block">{rate(f.recv)}</small></td>
            <td className="num">{Math.round(f.connections)}</td>
            <td className="num">{f.requests ? f.requests.toFixed(f.requests < 10 ? 2 : 0) : "-"}</td>
            <td className={`num${f.latency !== null && f.latency > 500 ? " is-warn" : ""}`}>{f.latency === null ? "-" : f.latency < 1 ? `${f.latency.toFixed(2)} ms` : ms(f.latency)}</td>
            {hasRetransmits && <td className={`num${t?.lossy ? " is-warn" : ""}`}>{f.retransmits === null ? "-" : perSecond(f.retransmits)}</td>}
            {hasFailed && <td className={`num${t?.failing ? " is-warn" : ""}`}>{f.connectFailed === null ? "-" : perSecond(f.connectFailed)}</td>}
          </tr>; })}</tbody>
        </table>
      </div>}
      <p className="muted">From Pixie (eBPF) connection statistics, averaged over the last 5 minutes. Requests and latency are request-level (HTTP, PostgreSQL, MySQL, Redis, DNS, AMQP); Retransmits are TCP segments sent again and Failed connects are connection attempts that were refused or timed out, both averaged over the same window; round-trip time is not collected. Flows where either end is one of this workspace's pods; the map shows the {MAP_EDGES} largest.</p>
    </div>
  </div>;
}
