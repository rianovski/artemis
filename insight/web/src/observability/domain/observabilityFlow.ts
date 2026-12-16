import type { ObsFlowEdge, ObsFlowNode } from "../api/observability.ts";
import { layoutGraph, type GraphPoint } from "./observabilityGraph.ts";

export const FLOW_BOX_W = 214;
export const FLOW_BOX_H = 62;

export interface FlowBox { id: string; label: string; members: ObsFlowNode[]; inferred: boolean; kind: string; spans: number; errors: number; avgMs: number; x: number; y: number }
export interface FlowLink { from: string; to: string; traces: number; calls: number; errors: number; route: GraphPoint[] }
export interface FlowLayout { boxes: FlowBox[]; links: FlowLink[]; width: number; height: number }

/**
 * Callers left of callees. Grouped merges inferred nodes only when they have
 * the same callers, so a group never suggests a call that did not happen.
 */
export function layoutFlow(nodes: ObsFlowNode[], edges: ObsFlowEdge[], grouped: boolean): FlowLayout {
  const callers = new Map<string, string[]>();
  for (const e of edges) callers.set(e.to, [...(callers.get(e.to) ?? []), e.from]);
  const boxOf = new Map<string, string>();
  const boxes = new Map<string, FlowBox>();
  for (const n of nodes) {
    const id = grouped && n.inferred ? `group:${[...(callers.get(n.id) ?? [])].sort().join("\0")}` : n.id;
    boxOf.set(n.id, id);
    const box = boxes.get(id) ?? { id, label: n.name, members: [], inferred: n.inferred, kind: n.kind, spans: 0, errors: 0, avgMs: 0, x: 0, y: 0 };
    box.avgMs = (box.avgMs * box.spans + n.avg_ms * n.spans) / ((box.spans + n.spans) || 1);
    box.spans += n.spans;
    box.errors += n.errors;
    box.members.push(n);
    boxes.set(id, box);
  }
  for (const box of boxes.values()) {
    if (box.members.length > 1) {
      box.label = `${box.members.length} inferred services`;
      if (new Set(box.members.map((m) => m.kind)).size > 1) box.kind = "group";
    }
  }
  const links = new Map<string, FlowLink>();
  for (const e of edges) {
    const from = boxOf.get(e.from), to = boxOf.get(e.to);
    if (!from || !to || from === to) continue;
    const key = `${from}\0${to}`;
    const link = links.get(key) ?? { from, to, traces: 0, calls: 0, errors: 0, route: [] };
    link.traces = Math.max(link.traces, e.traces);
    link.calls += e.calls;
    link.errors += e.errors;
    links.set(key, link);
  }
  const drawn = layoutGraph([...boxes.keys()].map((id) => ({ id, width: FLOW_BOX_W, height: FLOW_BOX_H })),
    [...links.values()].map((l) => ({ from: l.from, to: l.to, weight: l.traces })), { direction: "LR", nodeGap: 18, rankGap: 76 });
  for (const box of boxes.values()) Object.assign(box, drawn.at.get(box.id));
  for (const [key, link] of links) link.route = drawn.routes.get(key) ?? [];
  return { boxes: [...boxes.values()], links: [...links.values()], width: drawn.width, height: drawn.height };
}
