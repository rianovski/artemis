// Observability phase 13.3: where a trace's time went. The critical path is
// the chain of work the request actually waited on: from the end of the root
// span backwards, the child that finished last before that point, then its
// own last-finishing child, and so on; time in no waited-on child is the
// span's own. Spans running in parallel off that chain cost no wall time.

export interface CriticalSpan { id: string; parent_id: string; service: string; name: string; start_ms: number; duration_ms: number; error: boolean }
export interface CriticalSegment { id: string; from: number; to: number }
export interface CriticalPath {
  segments: CriticalSegment[];
  /** Wall time each span holds on the path. */
  byId: Map<string, number>;
  /** Wall time per service on the path, largest first. */
  byService: Array<{ service: string; ms: number; share: number }>;
  total: number;
}

export function criticalPath<T extends CriticalSpan>(spans: T[]): CriticalPath {
  const children = new Map<string, T[]>();
  const ids = new Set(spans.map((s) => s.id));
  for (const s of spans) if (s.parent_id && ids.has(s.parent_id)) children.set(s.parent_id, [...(children.get(s.parent_id) ?? []), s]);
  const root = spans.find((s) => !s.parent_id || !ids.has(s.parent_id));
  const segments: CriticalSegment[] = [];
  const end = (s: T) => s.start_ms + s.duration_ms;
  const walk = (span: T, bound: number, guard: number) => {
    let cursor = Math.min(end(span), bound);
    const first = cursor;
    if (guard > 200) { segments.push({ id: span.id, from: span.start_ms, to: cursor }); return; }
    const kids = [...(children.get(span.id) ?? [])].sort((a, b) => end(b) - end(a));
    for (const kid of kids) {
      if (kid.start_ms >= cursor) continue;
      // Only a child that finished before the point walked back to was waited
      // on; one still running then overlapped the waited-on one (Jaeger's rule).
      // The first child may end past its parent when clocks disagree.
      if (end(kid) > cursor && cursor < first) continue;
      const kidEnd = Math.min(end(kid), cursor);
      if (kidEnd <= span.start_ms || kidEnd <= kid.start_ms) continue;
      if (kidEnd < cursor) segments.push({ id: span.id, from: kidEnd, to: cursor });
      walk(kid, kidEnd, guard + 1);
      cursor = Math.max(kid.start_ms, span.start_ms);
      if (cursor <= span.start_ms) break;
    }
    if (cursor > span.start_ms) segments.push({ id: span.id, from: span.start_ms, to: cursor });
  };
  if (root) walk(root, end(root), 0);
  segments.sort((a, b) => a.from - b.from);
  const byId = new Map<string, number>();
  for (const seg of segments) byId.set(seg.id, (byId.get(seg.id) ?? 0) + seg.to - seg.from);
  const total = segments.reduce((n, s) => n + s.to - s.from, 0);
  const service = new Map<string, number>();
  const spanOf = new Map(spans.map((s) => [s.id, s]));
  for (const [id, ms] of byId) { const s = spanOf.get(id); if (s) service.set(s.service, (service.get(s.service) ?? 0) + ms); }
  return { segments, byId, total, byService: [...service.entries()].map(([svc, ms]) => ({ service: svc, ms, share: total ? ms / total : 0 })).sort((a, b) => b.ms - a.ms) };
}

export interface GraphNode { id: string; kind: string; name: string; layer: number; row: number; spans: number; errors: number; selfMs: number; criticalMs: number; firstSpan: string }
export interface GraphEdge { from: string; to: string; calls: number; errors: number; ms: number; critical: boolean }

/**
 * Services (and the databases, queues and caches they call) as a layered
 * graph: a node's layer is its shortest call distance from the root's
 * service, and rows inside a layer follow their callers' rows so edges cross
 * as little as a simple ordering allows.
 */
export function traceGraph<T extends CriticalSpan & { self_ms?: number }>(spans: T[], peerOf: (s: T) => { kind: string; name: string } | null, critical?: CriticalPath): { nodes: GraphNode[]; edges: GraphEdge[]; layers: number } {
  const byId = new Map(spans.map((s) => [s.id, s]));
  const nodes = new Map<string, GraphNode>();
  const edges = new Map<string, GraphEdge>();
  const node = (id: string, kind: string, name: string, span: T) => {
    let n = nodes.get(id);
    if (!n) { n = { id, kind, name, layer: Infinity, row: 0, spans: 0, errors: 0, selfMs: 0, criticalMs: 0, firstSpan: span.id }; nodes.set(id, n); }
    return n;
  };
  const edge = (from: string, to: string, s: T, onPath: boolean) => {
    const key = `${from}\u0000${to}`;
    const e = edges.get(key) ?? { from, to, calls: 0, errors: 0, ms: 0, critical: false };
    e.calls++; e.errors += s.error ? 1 : 0; e.ms += s.duration_ms; e.critical ||= onPath;
    edges.set(key, e);
  };
  for (const s of spans) {
    const n = node(`service:${s.service}`, "service", s.service, s);
    n.spans++; n.errors += s.error ? 1 : 0; n.selfMs += s.self_ms ?? 0; n.criticalMs += critical?.byId.get(s.id) ?? 0;
    const onPath = (critical?.byId.get(s.id) ?? 0) > 0;
    const parent = byId.get(s.parent_id);
    if (parent && parent.service !== s.service) edge(`service:${parent.service}`, n.id, s, onPath);
    const peer = peerOf(s);
    if (peer && peer.kind !== "service" && peer.kind !== "http") {
      const p = node(`${peer.kind}:${peer.name}`, peer.kind, peer.name, s);
      p.spans++; p.errors += s.error ? 1 : 0;
      edge(n.id, p.id, s, onPath);
    }
  }
  // Layers: breadth-first from the root's service over call edges.
  const root = spans.find((s) => !byId.has(s.parent_id));
  const start = root ? `service:${root.service}` : nodes.keys().next().value;
  const out = new Map<string, string[]>();
  for (const e of edges.values()) out.set(e.from, [...(out.get(e.from) ?? []), e.to]);
  if (start) {
    nodes.get(start)!.layer = 0;
    const queue = [start];
    while (queue.length) {
      const id = queue.shift()!;
      const layer = nodes.get(id)!.layer;
      for (const to of out.get(id) ?? []) { const n = nodes.get(to)!; if (n.layer > layer + 1) { n.layer = layer + 1; queue.push(to); } }
    }
  }
  let maxLayer = 0;
  for (const n of nodes.values()) { if (n.layer === Infinity) n.layer = 0; maxLayer = Math.max(maxLayer, n.layer); }
  // Rows: each layer ordered by the mean row of its callers (barycentre).
  const incoming = new Map<string, string[]>();
  for (const e of edges.values()) incoming.set(e.to, [...(incoming.get(e.to) ?? []), e.from]);
  for (let layer = 0; layer <= maxLayer; layer++) {
    const inLayer = [...nodes.values()].filter((n) => n.layer === layer);
    const weight = (n: GraphNode) => { const from = (incoming.get(n.id) ?? []).map((id) => nodes.get(id)!).filter((p) => p.layer < layer); return from.length ? from.reduce((a, p) => a + p.row, 0) / from.length : 0; };
    inLayer.sort((a, b) => weight(a) - weight(b) || b.criticalMs - a.criticalMs || a.name.localeCompare(b.name)).forEach((n, i) => { n.row = i; });
  }
  return { nodes: [...nodes.values()], edges: [...edges.values()], layers: maxLayer + 1 };
}
