import { useMemo, useState } from "react";
import type { ObsProcess } from "../api/observability.ts";
import { hostShares, largestProgram, type ShareOf } from "../domain/hostShares.ts";
import { Segmented } from "./observabilityKit.tsx";
import { bytes, serviceColor } from "./observabilityShared.tsx";

const OPTIONS = [["cpu", "CPU"], ["memory", "Memory"]] as const;
const SHOWN = 8;

/** Who takes each host's CPU and memory: a bar per host, a part per program. */
export function HostShares({ processes, onHost, onProgram }: { processes: ObsProcess[]; onHost: (node: string) => void; onProgram: (node: string, name: string) => void }) {
  const [of, setOf] = useState<ShareOf>("cpu");
  const [all, setAll] = useState(false);
  const hosts = useMemo(() => hostShares(processes, of), [processes, of]);
  const top = useMemo(() => largestProgram(processes, of), [processes, of]);
  if (!hosts.length || !top) return null;
  const amount = (v: number) => (of === "cpu" ? `${(v / 100).toFixed(v < 1000 ? 2 : 1)} cores` : bytes(v));
  const most = hosts[0].total;
  const shown = all ? hosts : hosts.slice(0, SHOWN);
  return <section className="card obs-host-shares">
    <div className="obs-chart-heading"><h3>Who uses each host</h3><Segmented label="Measure" value={of} onChange={setOf} options={OPTIONS} /></div>
    <p className="obs-host-shares-says"><strong>{top.name}</strong> takes {Math.round(top.share * 100)}% of the {of === "cpu" ? "CPU" : "memory"} of the listed processes{hosts.length > 1 ? `, on ${top.hosts} of ${hosts.length} hosts` : ""}.</p>
    <div className="obs-host-shares-rows">{shown.map((h) => <div key={h.node}>
      <button type="button" className="obs-link" title={`Only ${h.node}`} onClick={() => onHost(h.node)}>{h.node}</button>
      <div className="obs-host-shares-track"><div className="obs-host-shares-bar" style={{ width: `${(h.total / most) * 100}%` }}>
        {h.parts.map((p) => { const text = `${p.name}: ${amount(p.value)}, ${p.processes} ${p.processes === 1 ? "process" : "processes"}`; const style = { flexGrow: p.value, ["--tone" as string]: p.query ? serviceColor(p.name) : "var(--text-secondary)" };
          return p.query ? <button key={p.name} type="button" style={style} title={text} aria-label={`${text} on ${h.node}`} onClick={() => onProgram(h.node, p.query)}><span>{p.name}</span></button>
            : <i key={p.name} style={style} title={text}><span>{p.name}</span></i>; })}
      </div></div>
      <b>{amount(h.total)}</b>
    </div>)}</div>
    {hosts.length > SHOWN && <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all ${hosts.length} hosts`}</button>}
  </section>;
}
