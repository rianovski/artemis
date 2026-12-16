import dagre from "@dagrejs/dagre";

export interface GraphPoint { x: number; y: number }

/** A layered drawing: long edges route around boxes instead of through them. */
export function layoutGraph(
  nodes: Array<{ id: string; width: number; height: number }>,
  edges: Array<{ from: string; to: string; weight?: number }>,
  options: { direction: "TB" | "LR"; nodeGap: number; rankGap: number },
): { width: number; height: number; at: Map<string, GraphPoint>; routes: Map<string, GraphPoint[]> } {
  const g = new dagre.graphlib.Graph();
  g.setGraph({ rankdir: options.direction, nodesep: options.nodeGap, ranksep: options.rankGap, edgesep: 14, marginx: 16, marginy: 16 });
  g.setDefaultEdgeLabel(() => ({}));
  for (const n of nodes) g.setNode(n.id, { width: n.width, height: n.height });
  for (const e of edges) if (e.from !== e.to && g.hasNode(e.from) && g.hasNode(e.to)) g.setEdge(e.from, e.to, { weight: e.weight ?? 1 });
  dagre.layout(g);
  const at = new Map<string, GraphPoint>();
  for (const n of nodes) { const p = g.node(n.id); at.set(n.id, { x: p.x - n.width / 2, y: p.y - n.height / 2 }); }
  const routes = new Map<string, GraphPoint[]>();
  for (const e of g.edges()) routes.set(`${e.v}\0${e.w}`, g.edge(e).points as GraphPoint[]);
  const size = g.graph();
  return { width: Math.max(40, size.width ?? 40), height: Math.max(40, size.height ?? 40), at, routes };
}

/** A smooth line through a route's points. */
export function smoothPath(points: GraphPoint[]): string {
  if (!points.length) return "";
  let d = `M${points[0].x} ${points[0].y}`;
  for (let i = 1; i < points.length - 1; i++) {
    const mid = { x: (points[i].x + points[i + 1].x) / 2, y: (points[i].y + points[i + 1].y) / 2 };
    d += ` Q${points[i].x} ${points[i].y} ${mid.x} ${mid.y}`;
  }
  const last = points[points.length - 1];
  return `${d} L${last.x} ${last.y}`;
}

type Placed = ReturnType<typeof layoutGraph> & { down: boolean };

/**
 * Lays out each connected part on its own and packs the parts in rows no wider
 * than `maxWidth`, largest first. One dagre drawing of everything stacks every
 * unconnected service in the first rank: a column taller than any screen.
 * A part is drawn left to right when that fits the row, else top to bottom.
 */
export function layoutPacked(
  nodes: Array<{ id: string; width: number; height: number }>,
  edges: Array<{ from: string; to: string; weight?: number }>,
  options: { maxWidth: number; across: { nodeGap: number; rankGap: number }; down: { nodeGap: number; rankGap: number }; gap: number },
): { width: number; height: number; at: Map<string, GraphPoint>; routes: Map<string, GraphPoint[]> } {
  const parent = new Map(nodes.map((n) => [n.id, n.id]));
  const root = (id: string): string => { let r = id; while (parent.get(r) !== r) r = parent.get(r)!; parent.set(id, r); return r; };
  for (const e of edges) if (parent.has(e.from) && parent.has(e.to)) parent.set(root(e.from), root(e.to));
  const parts = new Map<string, typeof nodes>();
  for (const n of nodes) { const r = root(n.id); if (!parts.has(r)) parts.set(r, []); parts.get(r)!.push(n); }
  const placed: Placed[] = [...parts.values()].map((members) => {
    const ids = new Set(members.map((m) => m.id));
    const own = edges.filter((e) => ids.has(e.from) && ids.has(e.to));
    const across = { ...layoutGraph(members, own, { direction: "LR", ...options.across }), down: false };
    if (across.width <= options.maxWidth || members.length === 1) return across;
    const down = { ...layoutGraph(members, own, { direction: "TB", ...options.down }), down: true };
    return down.width < across.width ? down : across;
  }).sort((a, b) => b.at.size - a.at.size || b.height - a.height);
  const at = new Map<string, GraphPoint>(), routes = new Map<string, GraphPoint[]>();
  let x = 0, y = 0, row = 0, width = 0;
  for (const part of placed) {
    if (x > 0 && x + part.width > options.maxWidth) { x = 0; y += row + options.gap; row = 0; }
    for (const [id, p] of part.at) at.set(id, { x: p.x + x, y: p.y + y });
    for (const [key, points] of part.routes) routes.set(key, points.map((p) => ({ x: p.x + x, y: p.y + y })));
    width = Math.max(width, x + part.width);
    row = Math.max(row, part.height);
    x += part.width + options.gap;
  }
  return { width: Math.max(40, width), height: Math.max(40, y + row), at, routes };
}
