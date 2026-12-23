import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsDependency, ObsServiceLinks } from "../api/observability.ts";
import { PEER_KIND_ORDER, peerKind } from "../domain/observabilityPeers.ts";
import { Sparkline, errorState, ms, pct, rps, EmptyState, LoadError } from "./observabilityShared.tsx";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { PeerGlyph } from "./observabilityPeerGlyph.tsx";

// Phase 15.2: everything a service is connected to, on one tab. core-api names
// every peer; nothing here is an address.

type Jump = "traces" | "logs" | "errors" | "infrastructure" | "scorecard" | "dependencies";

interface Props { service: string; links: { data: ObsServiceLinks | null; error: string }; onOpen: (name: string) => void; onJump: (tab: Jump) => void; onCatalog: () => void }

const stateOf = (row: ObsDependency) => errorState(row.error_pct);

function PeerCard({ row, onOpen }: { row: ObsDependency; onOpen: (name: string) => void }) {
  const state = stateOf(row);
  const system = row.system && row.system !== "http" ? row.system : "";
  return <article className={`obs-linked-card${state ? ` has-${state}` : (row.rps ?? 0) > 0 ? " is-ok" : ""}`}>
    <header>
      <strong title={row.service}><PeerGlyph kind={row.kind} /> {row.kind === "service" ? <button type="button" className="obs-link" onClick={() => onOpen(row.service)}>{row.service}</button> : row.service}</strong>
      <span className="obs-chip">{peerKind(row.kind).label}{system ? ` · ${system}` : ""}</span>
      {row.via && <span className="obs-chip" title="Called through a public address (its own hostname) that leads back in here.">via public address</span>}
    </header>
    <dl>
      <div><dt>Requests</dt><dd>{rps(row.rps)}/s</dd></div>
      <div><dt>Errors</dt><dd className={state ? `is-${state}` : ""}>{pct(row.error_pct)}</dd></div>
      <div><dt>p95</dt><dd>{ms(row.p95_ms ?? null)}</dd></div>
    </dl>
    <Sparkline points={row.rps_trend} label={`${row.service} requests/s`} />
  </article>;
}

function byTraffic(rows: ObsDependency[]) {
  return [...rows].sort((a, b) => (b.rps ?? -1) - (a.rps ?? -1) || a.service.localeCompare(b.service));
}

function Peers({ title, hint, rows, grouped, onOpen }: { title: string; hint: string; rows: ObsDependency[]; grouped?: boolean; onOpen: (name: string) => void }) {
  const kinds = grouped ? PEER_KIND_ORDER.filter((k) => rows.some((r) => r.kind === k)) : [];
  return <section className="obs-linked-section">
    <h3>{title} <small className="muted">{rows.length}</small></h3>
    <p className="muted">{hint}</p>
    {!rows.length ? <EmptyState kind="no-data" what="No peers in this range." /> : grouped
      ? kinds.map((kind) => {
        const list = byTraffic(rows.filter((r) => r.kind === kind));
        return <div key={kind}>
          <p className="obs-linked-kind"><PeerGlyph kind={kind} /> {peerKind(kind).label} <span className="muted">{list.length}</span></p>
          <div className="obs-linked-cards">{list.map((row) => <PeerCard key={row.id ?? row.service} row={row} onOpen={onOpen} />)}</div>
        </div>;
      })
      : <div className="obs-linked-cards">{byTraffic(rows).map((row) => <PeerCard key={row.id ?? row.service} row={row} onOpen={onOpen} />)}</div>}
  </section>;
}

export function ServiceLinksTab({ service, links, onOpen, onJump, onCatalog }: Props) {
  const nav = useObsNav();
  const { data, error } = links;
  if (error) return <LoadError message={error} />;
  if (!data || data.service.name !== service) return <Skeleton lines={6} />;
  const stores = data.dependencies.filter((d) => d.kind === "database" || d.kind === "cache" || d.kind === "queue");
  const catalog = data.catalog;
  return <div className="obs-linked">
    <nav className="obs-connected-to" aria-label="Jump to">
      <span className="muted">See also</span>
      {([["traces", "Traces"], ["logs", "Logs"], ["errors", "Errors"], ["infrastructure", "Infrastructure"], ["scorecard", "Scorecard"]] as const).map(([id, label]) =>
        <button key={id} type="button" className="obs-link" onClick={() => onJump(id)}>{label}</button>)}
    </nav>

    <Peers title="Called by" hint="Who calls this service, from the service graph." rows={data.callers} onOpen={onOpen} />
    <Peers title="Calls" hint="What this service calls. Databases, caches and queues are named by their system; the internet and private endpoints are numbered, never shown by address." rows={data.dependencies} grouped onOpen={onOpen} />

    <section className="obs-linked-section">
      <h3>Databases <small className="muted">{stores.length}</small></h3>
      {data.pending?.includes("operations") ? <Skeleton lines={3} label="Loading database operations" /> : data.unavailable?.includes("operations") ? <p className="muted obs-empty">The database operations could not be read right now. It tries again at the next refresh.</p> : !stores.length && !data.operations.length ? <EmptyState kind="no-data" what="No database, cache or queue calls." /> : <>
        {data.operations.length > 0 && <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>System</th><th>Operation</th><th>Table</th><th className="num" title="Averaged over the range, from sampled traces">Calls/s</th></tr></thead>
            <tbody>{data.operations.map((op) => <tr key={`${op.system}|${op.operation}|${op.table}`}>
              <td>{op.system || "-"}</td><td><code>{op.operation}</code></td><td>{op.table ? <code>{op.table}</code> : "-"}</td><td className="num">{rps(op.calls_per_sec)}</td>
            </tr>)}</tbody>
          </table>
        </div>}
        <p className="muted">The most frequent operations from this service's traces (7 days at most). {nav?.view && <button type="button" className="obs-link" onClick={() => nav.view?.("db-queries")}>Open query metrics</button>}</p>
      </>}
    </section>

    <section className="obs-linked-section">
      <h3>Workloads and pods <small className="muted">{data.pods.length}</small></h3>
      {!data.workloads.length && !data.pods.length ? <EmptyState kind="not-collected" what="No running pods are tagged with this service." /> : <>
        {data.workloads.length > 0 && <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Workload</th><th>Kind</th><th className="num">Pods running</th><th className="num">Ready</th></tr></thead>
            <tbody>{data.workloads.map((w) => <tr key={`${w.namespace}/${w.kind}/${w.name}`}>
              <td><EntityLink entity={{ kind: "workload", namespace: w.namespace, name: w.name }} /></td><td>{w.kind}</td>
              <td className="num">{w.running} of {w.pods}</td>
              <td className={`num${w.desired !== null && w.available !== null && w.available < w.desired ? " is-bad" : ""}`}>{w.desired !== null && w.available !== null ? `${w.available} of ${w.desired}` : "-"}</td>
            </tr>)}</tbody>
          </table>
        </div>}
        {data.pods.length > 0 && <div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Pod</th><th>Node</th><th>Phase</th><th className="num">Restarts</th></tr></thead>
            <tbody>{data.pods.map((p) => <tr key={`${p.namespace}/${p.pod}`}>
              <td><EntityLink entity={{ kind: "pod", namespace: p.namespace, name: p.pod }} /></td>
              <td>{p.node ? <EntityLink entity={{ kind: "node", name: p.node }} /> : "-"}</td>
              <td>{p.phase}</td><td className={`num${p.restarts > 0 ? " is-warn" : ""}`}>{p.restarts}</td>
            </tr>)}</tbody>
          </table>
        </div>}
      </>}
    </section>

    <section className="obs-linked-section">
      <h3>Nodes <small className="muted">{data.nodes.length}</small></h3>
      {!data.nodes.length ? <EmptyState kind="no-data" what="No node is known for this service's pods." /> : <ul className="obs-map-peers">
        {data.nodes.map((n) => <li key={n.node}><EntityLink entity={{ kind: "node", name: n.node }} /><small className="muted">{n.pods} {n.pods === 1 ? "pod" : "pods"}</small></li>)}
      </ul>}
      {data.nodes.length === 1 && data.pods.length > 1 && <p className="muted">Every pod of this service runs on one node.</p>}
    </section>

    <section className="obs-linked-section">
      <h3>Ownership</h3>
      {!catalog ? <EmptyState kind="not-collected" what="No owner is recorded for this service."><p><button type="button" className="obs-link" onClick={onCatalog}>Open ownership</button></p></EmptyState> : <>
        <dl className="obs-linked-owner">
          <div><dt>Team</dt><dd>{catalog.team_id || "-"}</dd></div>
          <div><dt>Tier</dt><dd>{catalog.tier || "-"}</dd></div>
          <div><dt>Repository</dt><dd>{catalog.repository_url ? <a href={catalog.repository_url} target="_blank" rel="noopener noreferrer">Open repository</a> : "-"}</dd></div>
          <div><dt>Runbook</dt><dd>{catalog.runbook_url ? <a href={catalog.runbook_url} target="_blank" rel="noopener noreferrer">Open runbook</a> : "-"}</dd></div>
        </dl>
        {catalog.description && <p>{catalog.description}</p>}
        <p><button type="button" className="obs-link" onClick={onCatalog}>Edit ownership</button></p>
      </>}
    </section>
  </div>;
}
