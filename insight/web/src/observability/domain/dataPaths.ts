import type { ObsMapEdge, ObsMapNode, ObsNetworkFlow, ObsSeverity } from "../api/observability.ts";
import { workloadOf } from "./observabilityFlows.ts";

// Security › Paths to data: from the connections the agents saw and the calls
// the traces hold, which workloads stand between the internet and each
// database, and how weak each of them is. It says what is connected before
// anybody breaks in; the Attack path says what an intruder did.

export type PathNodeKind = "outside" | "workload" | "store";
/** How weak a workload is: what its image, its configuration and its signals say. Missing when nothing was reported. */
export interface PathRisk { critical: number; high: number; checks: number; signals: number }
export interface PathNode { id: string; kind: PathNodeKind; name: string; namespace: string; system: string; /** Steps from outside. */ depth: number; risk?: PathRisk }
export interface PathLink { from: string; to: string }
export interface StorePath { store: PathNode; /** From outside to the store, both included. */ path: PathNode[]; /** The workloads on it with a weak spot. */ weak: PathNode[] }
export interface DataPaths {
  nodes: PathNode[];
  links: PathLink[];
  /** One per database that can be reached, the easiest first. */
  stores: StorePath[];
  /** The workload behind the first line that the most databases are reached through. */
  gate: { node: PathNode; stores: number } | null;
  /** Workloads reachable from outside that also connect to private addresses nothing could name. */
  unnamed: PathNode[];
  /** Workloads connections from outside were seen on. */
  entries: number;
}

const STEMS = "postgres(?:ql)?|pg|timescaledb|cockroachdb|mysql|mariadb|percona|mongo(?:db)?|redis|valkey|memcached|mssql|sqlserver|oracle(?:db)?|hana|cassandra|scylla|clickhouse|elasticsearch|opensearch|couchdb|neo4j|influxdb|minio";
const STORE = new RegExp(`(?:^|[-_/])(${STEMS})(?:-(?:primary|replicas?|master|slave|cluster|server|db|headless|main|node|rw|ro|r|\\d+))*$`);
/** Named like a database, and not like something beside one (an exporter, an operator, a backup). */
export const storeSystem = (name: string): string => STORE.exec(name.toLowerCase())?.[1] ?? "";

// The ends that hand outside traffic on, as the server tells them (security_more.go, ingressPeers).
const INGRESS = /^(?:ingress-nginx|ingress|traefik|nginx-gateway|nginx-gateway-fabric|kong|istio-system|istio-ingress|envoy-gateway-system|gateway-system)\/|\/[^/]*(?:ingress|traefik)[^/]*$/;
export const INTERNET = "outside:internet", VIA_INGRESS = "outside:ingress";
const OUTSIDE: Record<string, string> = { [INTERNET]: "Internet", [VIA_INGRESS]: "Ingress" };

const base = (id: string) => id.slice(id.indexOf("/") + 1);
export const riskWeight = (r?: PathRisk): number => (r ? r.signals * 8 + r.critical * 4 + r.checks * 2 + r.high : 0);
/** Weak enough to name: an open signal, a critical vulnerability or a serious misconfiguration. */
export const isWeak = (r?: PathRisk): boolean => Boolean(r && (r.signals || r.critical || r.checks));

const many = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
export function weakText(r: PathRisk): string {
  return [r.signals && many(r.signals, "open signal"), r.critical && many(r.critical, "critical CVE"), r.checks && many(r.checks, "failed check")].filter(Boolean).join(", ");
}

interface Findings { workloads: Array<{ namespace: string; workload: string; vulnerabilities: ObsSeverity; misconfigurations: ObsSeverity }>; signals: Array<{ namespace: string; workload: string; state?: unknown }> }

export function risksOf(data: Findings): Map<string, PathRisk> {
  const out = new Map<string, PathRisk>();
  const at = (namespace: string, workload: string) => {
    const id = `${namespace}/${workload}`;
    if (!out.has(id)) out.set(id, { critical: 0, high: 0, checks: 0, signals: 0 });
    return out.get(id)!;
  };
  for (const w of data.workloads) {
    const r = at(w.namespace, w.workload);
    r.critical += w.vulnerabilities.critical;
    r.high += w.vulnerabilities.high;
    r.checks += w.misconfigurations.critical + w.misconfigurations.high;
  }
  for (const s of data.signals) if (!s.state) at(s.namespace, s.workload).signals += 1;
  return out;
}

/** Everything reached from the starts, nearest first, with the step each was reached from. */
function reach(starts: string[], next: Map<string, string[]>, without?: string): Map<string, string | null> {
  const from = new Map<string, string | null>(starts.map((s) => [s, null]));
  for (const id of from.keys()) for (const to of next.get(id) ?? []) if (to !== without && !from.has(to)) from.set(to, id);
  return from;
}

export function dataPaths(flows: ObsNetworkFlow[], map: { nodes: ObsMapNode[]; edges: ObsMapEdge[] } | null, risks: Map<string, PathRisk>): DataPaths {
  const systems = new Map<string, string>(); // stores
  const edges = new Map<string, Set<string>>();
  const unnamed = new Set<string>();
  const add = (from: string, to: string) => { if (from !== to) edges.set(from, (edges.get(from) ?? new Set()).add(to)); };
  const idOf = (name: string, kind: string) => (kind === "pod" ? workloadOf(name) : name);
  const known = new Set<string>();
  for (const f of flows) {
    const outside = f.source_kind === "external";
    if (!outside && f.source_kind !== "pod" && f.source_kind !== "service") continue;
    const source = outside ? INTERNET : idOf(f.source, f.source_kind);
    const from = outside ? source : INGRESS.test(source) ? VIA_INGRESS : source;
    if (from === source && !outside) known.add(source);
    if (f.destination_kind === "unresolved" && !outside && from === source) unnamed.add(source);
    if (f.destination_kind !== "pod" && f.destination_kind !== "service") continue;
    const to = idOf(f.destination, f.destination_kind);
    // An ingress controller only passes traffic on: what is behind it counts.
    if (INGRESS.test(to)) continue;
    known.add(to);
    add(from, to);
  }
  for (const id of known) { const system = storeSystem(base(id)); if (system) systems.set(id, system); }

  // The traces name databases outside the cluster, and tell apart those the flows only have an address for.
  const byBase = new Map<string, string[]>();
  for (const id of known) byBase.set(base(id), [...(byBase.get(base(id)) ?? []), id]);
  const mapped = new Map<string, string>();
  for (const n of map?.nodes ?? []) {
    const own = n.namespace ? `${n.namespace}/${n.name}` : "", same = byBase.get(n.name) ?? [];
    const store = n.kind === "database" || n.kind === "cache";
    if (n.kind !== "service" && !store) continue;
    const id = known.has(own) ? own : same.length === 1 ? same[0] : own || `/${n.name}`;
    mapped.set(n.id, id);
    if (store) systems.set(id, n.system || storeSystem(n.name) || n.kind);
  }
  for (const e of map?.edges ?? []) {
    const from = mapped.get(e.source), to = mapped.get(e.target);
    if (from && to) add(from, to);
  }
  for (const id of systems.keys()) edges.delete(id); // a path ends at the data

  // The weaker of two equally short ways is the one an intruder would take.
  const next = new Map([...edges].map(([from, to]) => [from, [...to].sort((a, b) => riskWeight(risks.get(b)) - riskWeight(risks.get(a)) || a.localeCompare(b))]));
  const starts = [INTERNET, VIA_INGRESS].filter((s) => next.has(s));
  const from = reach(starts, next);
  const reached = [...systems.keys()].filter((id) => from.has(id));

  // Only what leads to a database is drawn.
  const back = new Map<string, string[]>();
  for (const [a, list] of next) if (from.has(a)) for (const b of list) back.set(b, [...(back.get(b) ?? []), a]);
  const useful = reach(reached, back);
  const nodes = new Map<string, PathNode>();
  for (const [id, parent] of from) {
    if (!useful.has(id)) continue;
    const kind: PathNodeKind = OUTSIDE[id] ? "outside" : systems.has(id) ? "store" : "workload";
    nodes.set(id, { id, kind, name: OUTSIDE[id] ?? base(id), namespace: kind === "outside" ? "" : id.slice(0, id.indexOf("/")), system: systems.get(id) ?? "", depth: parent === null ? 0 : nodes.get(parent)!.depth + 1, risk: risks.get(id) });
  }
  const links = [...nodes.keys()].flatMap((a) => (next.get(a) ?? []).filter((b) => nodes.has(b)).map((b) => ({ from: a, to: b })));

  const stores = reached.map((id): StorePath => {
    const path: PathNode[] = [];
    for (let at: string | null = id; at !== null; at = from.get(at) ?? null) path.unshift(nodes.get(at)!);
    return { store: nodes.get(id)!, path, weak: path.filter((n) => n.kind === "workload" && isWeak(n.risk)) };
  });
  // Share of the way that is weak, then the shorter way: a database open to the internet has nothing in the way at all.
  const open = (s: StorePath) => (s.path.length <= 2 ? 1 : s.weak.length / (s.path.length - 2));
  stores.sort((a, b) => Number(b.path.length <= 2) - Number(a.path.length <= 2) || open(b) - open(a) || a.path.length - b.path.length || a.store.id.localeCompare(b.store.id));

  const front = new Set(starts.flatMap((s) => next.get(s) ?? []));
  let gate: DataPaths["gate"] = null;
  for (const node of nodes.values()) {
    if (node.kind !== "workload" || front.has(node.id)) continue;
    const left = reach(starts, next, node.id);
    const closed = reached.filter((id) => !left.has(id)).length;
    if (closed > (gate?.stores ?? 0)) gate = { node, stores: closed };
  }
  const plain = (id: string): PathNode => nodes.get(id) ?? { id, kind: "workload", name: base(id), namespace: id.slice(0, id.indexOf("/")), system: "", depth: 0, risk: risks.get(id) };
  return { nodes: [...nodes.values()], links, stores, gate, unnamed: [...unnamed].filter((id) => from.has(id)).map(plain), entries: [...front].filter((id) => !systems.has(id)).length };
}

export interface PlacedNode extends PathNode { x: number; y: number }
export interface PathDrawing { width: number; height: number; box: number; nodes: PlacedNode[]; links: Array<PathLink & { d: string; step: number }>; hidden: number }
export const PATH_BOX_H = 46;
const ROW = 66, MOST = 7;

/** Columns from outside to the databases, each workload as near to them as its longest way there allows, so a line rarely passes behind a box. */
export function drawPaths(paths: DataPaths, room: number): PathDrawing {
  const byId = new Map(paths.nodes.map((n) => [n.id, n])), heights = new Map<string, number>();
  const heightOf = (n: PathNode): number => {
    if (n.kind === "store") return 0;
    const seen = heights.get(n.id);
    if (seen !== undefined) return seen;
    // Only links that lead further from outside: calls back would never end.
    const height = 1 + Math.max(0, ...paths.links.filter((l) => l.from === n.id).map((l) => byId.get(l.to)!).filter((to) => to.kind === "store" || to.depth > n.depth).map(heightOf));
    heights.set(n.id, height);
    return height;
  };
  const last = Math.max(1, ...paths.nodes.map(heightOf));
  const columns: PathNode[][] = Array.from({ length: last + 1 }, () => []);
  for (const n of paths.nodes) columns[n.kind === "outside" ? 0 : last - heightOf(n)].push(n);
  const onPath = new Set(paths.stores.flatMap((s) => s.path.map((n) => n.id)));
  const width = Math.max(room, (last + 1) * 150), step = width / (last + 1), box = Math.min(200, step - 40);
  let hidden = 0;
  const kept = columns.map((list) => {
    const sorted = [...list].sort((a, b) => Number(onPath.has(b.id)) - Number(onPath.has(a.id)) || riskWeight(b.risk) - riskWeight(a.risk));
    hidden += Math.max(0, sorted.length - MOST);
    return sorted.slice(0, MOST);
  });
  const column = new Map(kept.flatMap((list, c) => list.map((n) => [n.id, c] as const)));
  // A link over several columns keeps a free row in each, so it passes beside the boxes.
  const slots: Array<Array<{ key: string; node?: PathNode; after: string[] }>> = kept.map((list) => list.map((n) => ({ key: n.id, node: n, after: [] })));
  const wires = paths.links.flatMap((l) => {
    const a = column.get(l.from), b = column.get(l.to);
    // A call back towards the outside, or between two of a column, is no step closer.
    if (a === undefined || b === undefined || b <= a) return [];
    const stops = [l.from];
    for (let c = a + 1; c < b; c++) {
      const key = `${l.from}>${l.to}@${c}`;
      slots[c].push({ key, after: [stops[stops.length - 1]] });
      stops.push(key);
    }
    slots[b].find((s) => s.key === l.to)!.after.push(stops[stops.length - 1]);
    return [{ ...l, stops: [...stops, l.to] }];
  });
  const height = Math.max(1, ...slots.map((c) => c.length)) * ROW;
  const at = new Map<string, { x: number; y: number }>(), nodes: PlacedNode[] = [];
  slots.forEach((list, c) => {
    // Beside what leads to it, so lines cross less.
    const pull = (after: string[]) => { const y = after.map((k) => at.get(k)!.y); return y.length ? y.reduce((a, b) => a + b, 0) / y.length : height / 2; };
    const order = list.map((slot) => [slot, pull(slot.after)] as const).sort((a, b) => a[1] - b[1]);
    order.forEach(([slot], i) => {
      const place = { x: c * step + (step - box) / 2, y: (height - order.length * ROW) / 2 + (i + 0.5) * ROW };
      at.set(slot.key, place);
      if (slot.node) nodes.push({ ...slot.node, ...place });
    });
  });
  const links = wires.map(({ stops, ...l }) => {
    const points = stops.map((k) => at.get(k)!);
    let d = `M${points[0].x + box} ${points[0].y}`;
    for (let i = 1; i < points.length; i++) {
      const x1 = points[i - 1].x + box, x2 = points[i].x, mid = (x1 + x2) / 2;
      d += ` C${mid} ${points[i - 1].y} ${mid} ${points[i].y} ${x2} ${points[i].y}`;
      if (i < points.length - 1) d += ` H${x2 + box}`;
    }
    return { ...l, d, step: column.get(l.from)! };
  });
  return { width, height, box, nodes, links, hidden };
}
