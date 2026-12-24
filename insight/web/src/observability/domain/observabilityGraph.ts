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

/**
 * A layered drawing for a narrow screen: callers above what they call, each
 * layer wrapped into rows of `columns` equal boxes, so names stay readable
 * without zooming and the page scrolls down through the map. Lines run from
 * box to box, behind the ones in between.
 */
export function layoutStack(
  ids: string[],
  edges: Array<{ from: string; to: string; weight?: number }>,
  options: { width: number; columns: number; boxHeight: number; gap: number; rowGap: number; rankGap: number },
): { width: number; height: number; boxWidth: number; at: Map<string, GraphPoint>; routes: Map<string, GraphPoint[]> } {
  const { width, columns, boxHeight, gap, rowGap, rankGap } = options;
  const known = new Set(ids);
  const own = edges.filter((e) => e.from !== e.to && known.has(e.from) && known.has(e.to));
  const out = new Map<string, string[]>(ids.map((id) => [id, []]));
  for (const e of own) out.get(e.from)!.push(e.to);
  // The longest way down to each box; a call back up the way it came is not counted.
  const order: string[] = [], state = new Map<string, "open" | "done">(), back = new Set<string>();
  const visit = (id: string) => {
    state.set(id, "open");
    for (const to of out.get(id)!) {
      if (state.get(to) === "open") back.add(`${id}\0${to}`);
      else if (!state.has(to)) visit(to);
    }
    state.set(id, "done");
    order.unshift(id);
  };
  const called = new Set(own.map((e) => e.to));
  for (const id of [...ids.filter((x) => !called.has(x)), ...ids]) if (!state.has(id)) visit(id);
  const rank = new Map(ids.map((id) => [id, 0]));
  for (const id of order) for (const to of out.get(id)!) if (!back.has(`${id}\0${to}`)) rank.set(to, Math.max(rank.get(to)!, rank.get(id)! + 1));
  const linked = new Set(own.flatMap((e) => [e.from, e.to]));
  const last = Math.max(0, ...rank.values());
  const layers: string[][] = Array.from({ length: last + 1 }, () => []);
  // What calls nothing and is not called goes below the rest.
  const loose = ids.filter((id) => !linked.has(id));
  for (const id of ids) if (linked.has(id)) layers[rank.get(id)!].push(id);
  if (loose.length) layers.push(loose);

  const boxWidth = Math.floor((width - gap * (columns - 1)) / columns);
  const at = new Map<string, GraphPoint>();
  const centre = (id: string) => at.get(id)!.x + boxWidth / 2;
  let y = 0;
  for (const layer of layers) {
    if (!layer.length) continue;
    // Each box near its callers, which are placed already.
    const pull = new Map(layer.map((id) => {
      const from = own.filter((e) => e.to === id && at.has(e.from));
      const weight = from.reduce((t, e) => t + (e.weight ?? 1), 0);
      return [id, weight ? from.reduce((t, e) => t + centre(e.from) * (e.weight ?? 1), 0) / weight : width / 2];
    }));
    const rows = Math.ceil(layer.length / columns);
    const sorted = [...layer].sort((a, b) => pull.get(a)! - pull.get(b)!);
    for (let r = 0; r < rows; r++) {
      const row = sorted.filter((_, i) => i % rows === r);
      const x = (width - row.length * boxWidth - (row.length - 1) * gap) / 2;
      row.forEach((id, i) => at.set(id, { x: x + i * (boxWidth + gap), y }));
      y += boxHeight + (r < rows - 1 ? rowGap : rankGap);
    }
  }
  const routes = new Map<string, GraphPoint[]>();
  for (const e of own) {
    const a = at.get(e.from)!, b = at.get(e.to)!, ax = a.x + boxWidth / 2, bx = b.x + boxWidth / 2;
    const down = b.y > a.y;
    const y1 = down ? a.y + boxHeight : a.y, y2 = down ? b.y : b.y + boxHeight;
    const bend = Math.min(rankGap, Math.abs(y2 - y1)) / 2 * (down ? 1 : -1);
    routes.set(`${e.from}\0${e.to}`, a.y === b.y
      ? [{ x: bx > ax ? a.x + boxWidth : a.x, y: a.y + boxHeight / 2 }, { x: bx > ax ? b.x : b.x + boxWidth, y: b.y + boxHeight / 2 }]
      : [{ x: ax, y: y1 }, { x: ax, y: y1 + bend }, { x: bx, y: y2 - bend }, { x: bx, y: y2 }]);
  }
  return { width, height: Math.max(boxHeight, y - rankGap), boxWidth, at, routes };
}
