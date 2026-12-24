import { useState } from "react";
import type { ObsNode, ObsPod } from "../api/observability.ts";
import { nodeMap } from "../domain/nodeMap.ts";
import { hostPlatform } from "../domain/hostPlatform.ts";
import { EntityLink, useObsNav } from "./observabilityEntity.tsx";
import { LimitBar, NodeRole, bytes } from "./observabilityShared.tsx";

// The cluster drawn as its nodes: what each has given away, and its pods as
// tiles in the colour of their state. Click a tile for its pod.

const SHOWN = 12;
const LEGEND = [["ok", "Running"], ["warn", "Pending or near a limit"], ["bad", "Failing"], ["idle", "Finished"]] as const;

function Requested({ label, used, total, format }: { label: string; used: number | null; total: number | null; format: (v: number) => string }) {
  const share = used === null || !total ? null : used / total;
  return <div className="obs-nodecard-share"><span className="muted">{label}</span><LimitBar share={share} none="No requests on this node" />
    <span title={used !== null && total ? `${format(used)} of ${format(total)} requested` : undefined}>{share === null ? "-" : `${Math.round(share * 100)}%`}</span></div>;
}

export function NodeMap({ nodes, pods }: { nodes: ObsNode[]; pods: ObsPod[] }) {
  const nav = useObsNav();
  const [all, setAll] = useState(false);
  const map = nodeMap(nodes, pods);
  const seen = new Set(map.flatMap((n) => n.pods.map((p) => p.tone)));
  return <>
    <p className="obs-nodemap-key">{LEGEND.filter(([tone]) => seen.has(tone)).map(([tone, label]) => <span key={tone}><i className={`is-${tone}`} aria-hidden="true" />{label}</span>)}</p>
    <div className="obs-nodemap">{(all ? map : map.slice(0, SHOWN)).map(({ name, node, tone, pods: list, troubled }) => <article key={name || "none"} className={`card obs-nodecard is-${tone}`}>
      <header><span className={`obs-health-dot is-${tone}`} aria-hidden="true" />
        <strong title={name}>{name ? <EntityLink entity={{ kind: "node", name }}>{hostPlatform(name, "").shortName}</EntityLink> : "Not on a node yet"}</strong>
        <span className="muted">{list.length} {list.length === 1 ? "pod" : "pods"}</span></header>
      {node ? <small className="muted"><NodeRole roles={node.roles} node={node.node} />{node.kubelet && ` · ${node.kubelet}`}</small>
        : <small className="muted">{name ? "This node sent no state of its own." : "Waiting for a node with room, or for what they mount."}</small>}
      {node && (!node.ready || node.pressure.length > 0 || node.unschedulable) && <div className="obs-reasons">
        {!node.ready && <span className="obs-chip is-bad">NotReady</span>}
        {node.pressure.map((p) => <span key={p} className="obs-chip is-warn">{p}</span>)}
        {node.unschedulable && <span className="obs-chip is-warn">cordoned</span>}</div>}
      {node && <><Requested label="CPU" used={node.cpu_requested} total={node.cpu_allocatable} format={(v) => `${v.toFixed(2)} cores`} />
        <Requested label="Memory" used={node.memory_requested_bytes} total={node.memory_allocatable_bytes} format={bytes} /></>}
      <div className="obs-podtiles" role="group" aria-label={`Pods${name ? ` on ${name}` : " without a node"}${troubled ? `, ${troubled} with trouble` : ""}`}>{list.map(({ pod, tone: t, why }) =>
        <button key={`${pod.namespace}/${pod.pod}`} type="button" className={`is-${t}`} title={`${pod.namespace}/${pod.pod}\n${why}`} aria-label={`${pod.namespace}/${pod.pod}, ${why}`}
          disabled={!nav} onClick={() => nav?.open({ kind: "pod", namespace: pod.namespace, name: pod.pod })} />)}</div>
    </article>)}</div>
    {map.length > SHOWN && <button type="button" className="btn btn-secondary obs-more" onClick={() => setAll(!all)}>{all ? "Show less" : `Show all (${map.length})`}</button>}
  </>;
}
