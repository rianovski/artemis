import { useMemo, useState } from "react";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsNetworkFlows, ObsSecurity, ObsServiceMap, ObsWorkspace } from "../api/observability.ts";
import { PATH_BOX_H, dataPaths, drawPaths, isWeak, risksOf, weakText, type DataPaths, type PathNode, type StorePath } from "../domain/dataPaths.ts";
import { useWidth } from "./ObservabilityRootCause.tsx";
import { EmptyCard, LoadError, usePageData } from "./observabilityShared.tsx";

// Security › Paths to data: what stands between the internet and each database.

const many = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
const short = (text: string, length: number) => (text.length > length ? `${text.slice(0, length - 1)}…` : text);
const under = (n: PathNode) => (n.kind === "outside" ? "from outside" : n.kind === "store" ? n.system || "database" : n.risk && isWeak(n.risk) ? weakText(n.risk) : n.namespace);
const toneOf = (n: PathNode) => (n.kind === "workload" && isWeak(n.risk) ? "is-weak" : `is-${n.kind}`);

type Open = (n: PathNode) => void;

export function DataPathsView({ api, workspace, range, tick, security, onWorkload }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; security: ObsSecurity; onWorkload: Open }) {
  const flows = usePageData<ObsNetworkFlows>(() => api.networkFlows(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const map = usePageData<ObsServiceMap>(() => api.serviceMap(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const paths = useMemo(() => (flows.data ? dataPaths(flows.data.flows, map.data ?? null, risksOf({ workloads: security.workloads, signals: security.signals ?? [] })) : null), [flows.data, map.data, security]);
  const [picked, setPicked] = useState<string | null>(null);
  if (flows.error) return <LoadError message={flows.error} />;
  if (!paths || (!map.data && !map.error)) return <Skeleton lines={8} />;
  const caveat = <p className="muted">Built from connections seen just now and calls in the range. A path nobody used is not here, so this shows what is connected, not everything that could connect.</p>;
  const notes = map.error && <p className="notice warning">The service map could not be read right now, so databases outside the cluster may be missing.</p>;
  if (!paths.stores.length) return <div className="obs-section">{notes}
    <EmptyCard icon={flows.data!.available ? "check" : "alert"} tone={flows.data!.available ? "ok" : undefined} title={flows.data!.available ? "No path from outside to a database was seen" : "Connections are not being recorded"}>
      <small className="muted obs-block">{flows.data!.available ? "No workload that takes outside traffic led to a database, directly or through others." : "The agent's network flows are needed to follow a connection from outside to a database."}</small>
      {flows.data!.available && caveat}
    </EmptyCard></div>;
  const open = paths.stores.filter((s) => s.path.length <= 2).length;
  const shown = paths.stores.find((s) => s.store.id === picked) ?? null;
  return <div className="obs-section">
    {notes}
    <section className="card obs-reach" aria-label="Paths from the internet to databases">
      <header className="obs-reach-head">
        <h3>{open ? `${many(open, "database")} ${open === 1 ? "takes" : "take"} connections straight from outside` : `${many(paths.stores.length, "database")} can be reached from outside the cluster through ${many(paths.entries, "workload")}`}</h3>
        {paths.gate && paths.gate.stores > 0 && <p><button type="button" className="button-link" onClick={() => onWorkload(paths.gate!.node)}>{paths.gate.node.name}</button> is the one to guard: every path seen to {paths.gate.stores === paths.stores.length ? (paths.stores.length === 1 ? "the database" : paths.stores.length === 2 ? "both databases" : `all ${paths.stores.length} databases`) : `${paths.gate.stores} of the ${paths.stores.length} databases`} runs through it.</p>}
        {caveat}
      </header>
      <Drawing paths={paths} shown={shown} onPick={(id) => setPicked(id === picked ? null : id)} onWorkload={onWorkload} />
      <ol className="obs-reach-list">{paths.stores.map((s) => <Row key={s.store.id} s={s} on={s === shown} onPick={() => setPicked(s === shown ? null : s.store.id)} onWorkload={onWorkload} />)}</ol>
      {paths.unnamed.length > 0 && <p className="obs-reach-note"><Icon name="alert" /><span><strong>{paths.unnamed.slice(0, 3).map((n) => n.name).join(", ")}{paths.unnamed.length > 3 ? ` and ${paths.unnamed.length - 3} more` : ""}</strong> can be reached from outside and also {paths.unnamed.length === 1 ? "connects" : "connect"} to private addresses without a name. That may be an on-premises database or server: check where they lead.</span></p>}
    </section>
  </div>;
}

function Drawing({ paths, shown, onPick, onWorkload }: { paths: DataPaths; shown: StorePath | null; onPick: (id: string) => void; onWorkload: Open }) {
  const [canvas, room] = useWidth();
  const drawn = useMemo(() => (room >= 560 ? drawPaths(paths, room) : null), [paths, room]);
  const on = new Set(shown?.path.map((n) => n.id));
  const chars = drawn ? Math.floor((drawn.box - 24) / 7.4) : 0;
  return <div className="obs-reach-canvas" ref={canvas}>
    {drawn && <svg width={drawn.width} height={drawn.height} role="group" aria-label="Connections from the internet on the left to databases on the right">
      {drawn.links.map((l) => {
        const lit = on.has(l.from) && on.has(l.to);
        return <g key={`${l.from}>${l.to}`} className={`obs-reach-link${lit ? " is-hot" : shown ? " is-dim" : ""}`}>
          <path d={l.d} pathLength={1} style={{ animationDelay: `${l.step * 160}ms` }} />
          {(lit || !shown) && <path className="is-flow" d={l.d} style={{ animationDelay: `${500 + l.step * 160}ms` }} />}
        </g>;
      })}
      {drawn.nodes.map((n) => {
        const act = n.kind === "store" ? () => onPick(n.id) : n.kind === "workload" ? () => onWorkload(n) : undefined;
        return <g key={n.id} className={`obs-reach-node ${toneOf(n)}${act ? " is-open" : ""}${shown && !on.has(n.id) ? " is-dim" : ""}`} transform={`translate(${n.x} ${n.y - PATH_BOX_H / 2})`}
          onClick={act} tabIndex={act ? 0 : undefined} role={act ? "button" : undefined} aria-pressed={n.kind === "store" ? n.id === shown?.store.id : undefined} aria-label={`${n.name}, ${under(n)}`} onKeyDown={(e) => { if (act && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); act(); } }}>
          <title>{`${n.name}\n${under(n)}`}</title>
          <rect width={drawn.box} height={PATH_BOX_H} rx={8} />
          <text x={12} y={19}>{short(n.name, chars)}</text>
          <text x={12} y={36} className="is-sub">{short(under(n), Math.floor((drawn.box - 24) / 6.2))}</text>
        </g>;
      })}
    </svg>}
    {drawn && drawn.hidden > 0 && <p className="muted">{drawn.hidden} more on these paths are not drawn.</p>}
  </div>;
}

function Row({ s, on, onPick, onWorkload }: { s: StorePath; on: boolean; onPick: () => void; onWorkload: Open }) {
  const between = s.path.slice(1, -1);
  return <li className={on ? "is-on" : undefined}>
    <button type="button" className="obs-reach-store" aria-pressed={on} onClick={onPick}><Icon name="database" /><span><strong>{s.store.name}</strong><small>{!between.length ? "open to the outside" : `${many(between.length, "step")} from outside`}</small></span></button>
    <div>
      <p className="obs-reach-way">{s.path.slice(0, -1).map((n, i) => <span key={n.id}>{i > 0 && <i aria-hidden="true">›</i>}{n.kind === "workload" ? <button type="button" className={`obs-chip ${isWeak(n.risk) ? "is-bad" : ""}`} onClick={() => onWorkload(n)}>{n.name}</button> : <span className="obs-chip">{n.name}</span>}</span>)}</p>
      <small className="muted">{!between.length ? "Nothing stands in between: allow only the workloads that need it." : s.weak.length ? s.weak.map((n) => `${n.name}: ${weakText(n.risk!)}`).join(". ") + "." : "No weak spot reported on the way."}</small>
    </div>
  </li>;
}
