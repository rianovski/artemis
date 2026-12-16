import type { ReactNode } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsRequestBreakdown, ObsServiceCalls, ObsWorkspace } from "../api/observability.ts";
import { breakdownBasis, dependencyLabel, notJoinedReason, repeatedFinding, serviceCallsNote } from "../domain/observabilityBreakdown.ts";
import { ms, usePageData } from "./observabilityShared.tsx";

const KIND_LABEL: Record<string, string> = { database: "Database", queue: "Queue", service: "Service", http: "HTTP", self: "Own code" };

interface Props {
  api: ObservabilityApi;
  workspace: ObsWorkspace;
  service: string;
  endpoint: string;
  range: string;
  onTrace: (id: string) => void;
  /** The span-metric breakdown, shown when no request could be joined. */
  fallback: ReactNode | null;
}

/**
 * Where an endpoint's time goes, from its recent requests joined to the calls
 * they made (phase 16.1), with the calls one request repeats (16.2). Read on
 * its own so the endpoint page never waits for the joins.
 */
export function EndpointTimeBreakdown({ api, workspace, service, endpoint, range, onTrace, fallback }: Props) {
  // No refresh beat: joining is costly and the server keeps the answer two minutes.
  const { data, error } = usePageData<ObsRequestBreakdown>(() => api.endpointBreakdown(workspace.cluster, workspace.project, range, service, endpoint),
    [api, workspace.cluster, workspace.project, range, service, endpoint]);
  const heading = (note: ReactNode) => <div className="aira-analytics-section-heading"><div><h3>Where the time goes</h3><p className="muted">{note}</p></div></div>;
  if (error) {
    return <div className="obs-section">{heading("Calls this endpoint makes per request.")}
      {fallback ?? <p className="muted obs-empty">The joined requests could not be read. {error}</p>}</div>;
  }
  if (!data || data.endpoint !== endpoint) {
    return <div className="obs-section">{heading("Joining recent requests to the calls they made…")}<Skeleton lines={3} /></div>;
  }
  if (!data.joined) {
    return <div className="obs-section">{heading(fallback ? "Calls this endpoint makes per request: databases, queues and other services. Time per request = number of calls × median duration." : "Calls this endpoint makes per request.")}
      {fallback ?? <p className="muted obs-empty">{notJoinedReason(data)}</p>}</div>;
  }
  const rows = [...data.calls.map((c) => ({ ...c, key: `${c.kind}/${c.system}/${c.name}` }))];
  const request = data.request_ms ?? 0;
  const self = data.self_ms ?? 0;
  const busiest = Math.max(0.001, self, ...rows.map((c) => c.time_per_request_ms));
  const share = (v: number) => (request > 0 ? `${Math.round((100 * v) / request)}%` : "");
  return <div className="obs-section">
    {heading(breakdownBasis(data))}
    <div className="table-wrap aira-analytics-table-shell">
      <table className="aira-analytics-table obs-table">
        <thead><tr><th>Call</th><th>Type</th><th className="num">Requests</th><th className="num">Per request</th><th className="num">Median</th><th>Time per request</th><th><span className="sr-only">Example</span></th></tr></thead>
        <tbody>
          <tr>
            <td><strong>In {service} itself</strong><small className="muted obs-block">time outside every call</small></td>
            <td><span className="obs-chip">{KIND_LABEL.self}</span></td>
            <td className="num">{data.joined}/{data.joined}</td>
            <td className="num">-</td>
            <td className="num">-</td>
            <td><span className="obs-share"><span className="obs-toplist-bar"><span style={{ width: `${(self / busiest) * 100}%` }} /></span><strong>{ms(self)}</strong> <small className="muted">{share(self)}</small></span></td>
            <td />
          </tr>
          {rows.map((c) => <tr key={c.key}>
            <td><code>{c.name}</code>{c.system && <small className="muted obs-block">{c.system}</small>}</td>
            <td><span className="obs-chip">{KIND_LABEL[c.kind] ?? c.kind}</span></td>
            <td className="num">{c.requests}/{data.joined}</td>
            <td className="num">{`${c.calls_per_request.toFixed(c.calls_per_request < 10 ? 2 : 0)}×`}{c.max_per_request > 1 && <small className="muted obs-block">up to {c.max_per_request}</small>}</td>
            <td className="num">{ms(c.median_ms)}</td>
            <td><span className="obs-share"><span className="obs-toplist-bar"><span style={{ width: `${(c.time_per_request_ms / busiest) * 100}%` }} /></span><strong>{ms(c.time_per_request_ms)}</strong> <small className="muted">{share(c.time_per_request_ms)}</small></span></td>
            <td><button type="button" className="obs-link" onClick={() => onTrace(c.example)}>Example</button></td>
          </tr>)}
        </tbody>
      </table>
    </div>
    <p className="muted obs-meta">A request takes {ms(request)} on average here. An example opens the request that made the call most, joined.</p>
    {data.repeated.length > 0 && <>
      <h4>Repeated calls</h4>
      <ul className="obs-finding-list">{data.repeated.map((r) => {
        const f = repeatedFinding(r, ms);
        return <li key={`${r.kind}/${r.system}/${r.name}`} className="is-warn">
          <div className="obs-finding-head"><span className="obs-chip is-warn">{r.kind === "database" ? "N+1" : "repeated"}</span><strong>{f.title}</strong></div>
          <p>{f.evidence}</p>
          <ol className="obs-steps">{f.steps.map((s) => <li key={s}>{s}</li>)}</ol>
          <button type="button" className="obs-link" onClick={() => onTrace(r.example)}>Open the worst request</button>
        </li>;
      })}</ul>
    </>}
  </div>;
}

/**
 * Which endpoints call each dependency, and how much of their requests it
 * takes (phase 16.3), from the busiest endpoints' joined requests. Refreshes
 * with the page so endpoints still being joined fill in.
 */
export function ServiceCallsSection({ api, workspace, service, range, tick, onOpen, onEndpoint, onTrace }: {
  api: ObservabilityApi; workspace: ObsWorkspace; service: string; range: string; tick: number;
  onOpen: (service: string) => void; onEndpoint: (name: string) => void; onTrace: (id: string) => void;
}) {
  const { data, error } = usePageData<ObsServiceCalls>(() => api.serviceCalls(workspace.cluster, workspace.project, range, service),
    [api, workspace.cluster, workspace.project, range, service, tick]);
  const heading = <div className="aira-analytics-section-heading"><div><h3>Which endpoints call what</h3>
    <p className="muted">{data ? serviceCallsNote(data) : "Calls per request of each endpoint, from requests joined to the calls they made."}</p></div></div>;
  if (error) return <div className="obs-section">{heading}<p className="muted obs-empty">The joined requests could not be read. {error}</p></div>;
  if (!data || data.service !== service) return <div className="obs-section" aria-busy="true">{heading}<p className="muted obs-loading-note">Joining recent requests to the calls they made. This can take up to a minute the first time.</p><Skeleton lines={3} /></div>;
  if (!data.calls.length) {
    return <div className="obs-section">{heading}<p className="muted obs-empty">{data.pending ? "Joining recent requests…" : "No joined request of these endpoints made a call."}</p></div>;
  }
  return <div className="obs-section">{heading}
    <div className="table-wrap aira-analytics-table-shell">
      <table className="aira-analytics-table obs-table">
        <thead><tr><th>Dependency</th><th>Endpoint</th><th>Call</th><th className="num">Requests</th><th className="num">Per request</th><th className="num">Time per request</th><th><span className="sr-only">Example</span></th></tr></thead>
        <tbody>{data.calls.flatMap((c) => c.endpoints.map((e, i) => <tr key={`${c.kind}/${c.peer_id}/${c.system}/${e.endpoint}/${e.operation}`}>
          {i === 0 && <td rowSpan={c.endpoints.length}>
            {c.kind === "service" ? <button type="button" className="obs-link" onClick={() => onOpen(dependencyLabel(c))}>{dependencyLabel(c)}</button> : <strong>{dependencyLabel(c)}</strong>}
            <small className="muted obs-block">{KIND_LABEL[c.kind] ?? c.kind}{c.kind !== "service" && c.system && c.system !== dependencyLabel(c) ? ` · ${c.system}` : ""}</small>
          </td>}
          <td><button type="button" className="obs-link" onClick={() => onEndpoint(e.endpoint)}><code>{e.endpoint}</code></button></td>
          <td><code>{e.operation}</code></td>
          <td className="num">{e.requests}/{e.joined}</td>
          <td className="num">{`${e.calls_per_request.toFixed(e.calls_per_request < 10 ? 2 : 0)}×`}</td>
          <td className="num">{ms(e.time_per_request_ms)} <small className="muted">{Math.round(e.share_pct)}%</small></td>
          <td><button type="button" className="obs-link" onClick={() => onTrace(e.example)}>Example</button></td>
        </tr>))}</tbody>
      </table>
    </div>
  </div>;
}
