// Network › Flows map (phase C): who talks to whom as two columns, sources on
// the left and destinations on the right, ordered so lines cross as little as
// possible (barycentre sweeps, as in a layered graph), each line as thick as
// its traffic. Pure: the view draws what this returns.
import type { GroupedFlow } from "./observabilityFlows.ts";

export const FLOW_BOX_W = 256;
export const FLOW_BOX_H = 46;
const GAP = 12;
/** The lines' part of a wide map; on a narrow one the boxes shrink first. */
const MIDDLE = 260, NARROW_MIDDLE = 48, NARROW_BOX_H = 58, MIN_BOX_W = 120;
const PAD = 8;

export interface FlowNode {
  id: string;
  side: "source" | "destination";
  /** The name without its namespace, what fits in a box. */
  label: string;
  /** Namespace, or what the end is when it has none ("outside the cluster"). */
  sub: string;
  name: string;
  kind: string;
  namespace: string;
  /** Bytes per second through this end, both directions. */
  bytes: number;
  x: number;
  y: number;
}

export interface FlowLink {
  from: string;
  to: string;
  flow: GroupedFlow;
  bytes: number;
  path: string;
  /** Where the line's label sits: just before the destination box. */
  labelX: number;
  labelY: number;
}

export interface FlowLayout { boxWidth: number; boxHeight: number; width: number; height: number; nodes: FlowNode[]; links: FlowLink[]; hidden: number }

export const END_LABELS: Record<string, string> = { external: "Outside the cluster", unresolved: "Not resolved" };
export const END_SUBS: Record<string, string> = { external: "public addresses", unresolved: "private address" };

function labelOf(name: string, kind: string): { label: string; sub: string; namespace: string } {
  if (END_LABELS[kind]) return { label: END_LABELS[kind], sub: END_SUBS[kind], namespace: "" };
  const slash = name.indexOf("/");
  if (slash > 0) return { label: name.slice(slash + 1), sub: name.slice(0, slash), namespace: name.slice(0, slash) };
  return { label: name, sub: kind === "namespace" ? "namespace" : kind, namespace: kind === "namespace" ? name : "" };
}

/** Order one column by the mean position of what it connects to, weighted by traffic. */
function sweep(order: string[], fixed: string[], links: Array<{ a: string; b: string; w: number }>): string[] {
  const at = new Map(fixed.map((id, i) => [id, i]));
  const centre = new Map<string, number>();
  for (const id of order) {
    let sum = 0;
    let weight = 0;
    for (const l of links) {
      if (l.a !== id) continue;
      const i = at.get(l.b);
      if (i === undefined) continue;
      sum += i * l.w;
      weight += l.w;
    }
    centre.set(id, weight ? sum / weight : order.indexOf(id));
  }
  return [...order].sort((x, y) => (centre.get(x) ?? 0) - (centre.get(y) ?? 0) || order.indexOf(x) - order.indexOf(y));
}

export function layoutFlows(flows: GroupedFlow[], limit = 15, room = Infinity): FlowLayout {
  const narrow = room < FLOW_BOX_W * 2 + NARROW_MIDDLE * 2;
  const boxWidth = narrow ? Math.max(MIN_BOX_W, Math.floor((room - NARROW_MIDDLE) / 2)) : FLOW_BOX_W;
  const boxHeight = narrow ? NARROW_BOX_H : FLOW_BOX_H;
  const middle = narrow ? NARROW_MIDDLE : MIDDLE;
  const top = flows.slice(0, limit);
  const bytesOf = (f: GroupedFlow) => f.sent + f.recv;
  const nodes = new Map<string, FlowNode>();
  const add = (side: FlowNode["side"], name: string, kind: string, bytes: number) => {
    const id = `${side === "source" ? "s" : "d"}:${kind}:${name}`;
    const node = nodes.get(id);
    if (node) { node.bytes += bytes; return id; }
    const l = labelOf(name, kind);
    nodes.set(id, { id, side, name, kind, label: l.label, sub: l.sub, namespace: l.namespace, bytes, x: 0, y: 0 });
    return id;
  };
  const raw = top.map((f) => ({ from: add("source", f.source.name, f.source.kind, bytesOf(f)), to: add("destination", f.destination.name, f.destination.kind, bytesOf(f)), flow: f }));
  const byBytes = (side: FlowNode["side"]) => [...nodes.values()].filter((n) => n.side === side).sort((a, b) => b.bytes - a.bytes).map((n) => n.id);
  let left = byBytes("source");
  let right = byBytes("destination");
  const forward = raw.map((l) => ({ a: l.to, b: l.from, w: Math.max(1, bytesOf(l.flow)) }));
  const backward = raw.map((l) => ({ a: l.from, b: l.to, w: Math.max(1, bytesOf(l.flow)) }));
  for (let i = 0; i < 4; i++) {
    right = sweep(right, left, forward);
    left = sweep(left, right, backward);
  }
  const rows = Math.max(left.length, right.length, 1);
  const height = PAD * 2 + rows * boxHeight + (rows - 1) * GAP;
  const place = (ids: string[], x: number) => {
    // A shorter column is centred against the taller one.
    const offset = PAD + ((rows - ids.length) * (boxHeight + GAP)) / 2;
    ids.forEach((id, i) => { const n = nodes.get(id)!; n.x = x; n.y = offset + i * (boxHeight + GAP); });
  };
  const width = boxWidth * 2 + middle;
  place(left, 0);
  place(right, boxWidth + middle);
  // Lines leave and arrive spread over the box's height, in the order of the
  // other end, so lines into one box do not pile on one point.
  const ports = new Map<string, number>();
  const spread = (id: string, other: (l: typeof raw[number]) => string) => {
    const mine = raw.filter((l) => l.from === id || l.to === id).sort((a, b) => nodes.get(other(a))!.y - nodes.get(other(b))!.y);
    mine.forEach((l, i) => ports.set(`${id}|${l.from}>${l.to}`, (i + 1) / (mine.length + 1)));
  };
  for (const id of left) spread(id, (l) => l.to);
  for (const id of right) spread(id, (l) => l.from);
  const links = raw.map((l): FlowLink => {
    const a = nodes.get(l.from)!;
    const b = nodes.get(l.to)!;
    const x1 = a.x + boxWidth;
    const y1 = a.y + boxHeight * (ports.get(`${l.from}|${l.from}>${l.to}`) ?? 0.5);
    const x2 = b.x;
    const y2 = b.y + boxHeight * (ports.get(`${l.to}|${l.from}>${l.to}`) ?? 0.5);
    const mid = (x1 + x2) / 2;
    return { from: l.from, to: l.to, flow: l.flow, bytes: bytesOf(l.flow), path: `M${x1} ${y1} C${mid} ${y1} ${mid} ${y2} ${x2} ${y2}`, labelX: x2 - 8, labelY: y2 - 4 };
  });
  return { boxWidth, boxHeight, width, height, nodes: [...left, ...right].map((id) => nodes.get(id)!), links, hidden: Math.max(0, flows.length - top.length) };
}

/** How many pairs of lines cross: the number the ordering keeps small. */
export function crossings(layout: FlowLayout): number {
  const y = new Map(layout.nodes.map((n) => [n.id, n.y]));
  let count = 0;
  for (let i = 0; i < layout.links.length; i++) {
    for (let j = i + 1; j < layout.links.length; j++) {
      const a = layout.links[i];
      const b = layout.links[j];
      const d1 = (y.get(a.from)! - y.get(b.from)!);
      const d2 = (y.get(a.to)! - y.get(b.to)!);
      if (d1 * d2 < 0) count++;
    }
  }
  return count;
}
