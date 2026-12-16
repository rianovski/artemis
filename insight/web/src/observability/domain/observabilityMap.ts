import type { ObsNodeHealth, ObsMapEdge, ObsMapNode, ObsServiceMap } from "../api/observability.ts";

/** Peers outside the cluster that call in and are called out sit on opposite sides, so the map flows one way. */
export const EXTERNAL_IN = "External callers";
export const EXTERNAL_OUT = "External destinations";
export const DEPENDENCY_GROUP = "Databases & queues";
/** Unnamed private addresses, folded into one box until asked for one by one. */
export const PRIVATE_GROUP = "Private endpoints";
/** The Kubernetes API and calls within a pod: a controller's watch, not application traffic. */
export const PLATFORM = "Platform";
/** Calls the platform makes for the app: the Kubernetes API, within the pod, and another tracer posting to its own agent. */
const isPlatform = (node: ObsMapNode | undefined) => node?.kind === "kubernetes" || node?.kind === "local" || node?.kind === "telemetry";
/** core-api's id for callers Tempo could not pair with a span (peers.go): not a host, and calls nearly everything. */
export const UNTRACED = "user";
/** A grouped box that holds no services to open. */
export const isPlainGroup = (id: string) => id === EXTERNAL_IN || id === EXTERNAL_OUT || id === DEPENDENCY_GROUP || id === PRIVATE_GROUP || id === PLATFORM;
/** More services than this opens on namespaces: one box each is unreadable. */
export const MANY_NODES = 40;

export interface MapOptions {
  namespaces: string[];
  search: string;
  errorsOnly: boolean;
  /** Boxes per namespace rather than per service. */
  grouped: boolean;
  /** Draw "Untraced callers" and its lines; otherwise their rate is noted on the boxes they call. */
  untraced?: boolean;
  /** One box per private endpoint rather than one for them all. */
  endpoints?: boolean;
  /** Draw calls to the Kubernetes API and within a pod; otherwise they are left out and counted. */
  platform?: boolean;
}

export interface MapBox extends ObsMapNode {
  namespace: string;
  /** How many services a namespace box holds. */
  members: number;
  group: boolean;
  /** Shown only because it calls or is called by what was asked for. */
  context: boolean;
  /** Requests per second from untraced callers while their box is hidden; null when none. */
  untraced: number | null;
}

export interface MapLink extends ObsMapEdge {
  calls: number;
  /** Requests per second of this link that went out through a public address and back in; null when none. */
  via_rps: number | null;
}
/** One line per pair of boxes: calls both ways are drawn once, with the busier direction first. */
export interface MapPair { link: MapLink; back?: MapLink }
export interface MapView {
  boxes: MapBox[]; links: MapLink[]; total: number;
  /** What the quiet defaults folded away: boxes untraced callers reach, private endpoints in the group. */
  folded: { untraced: number; endpoints: number; platform: number };
}

const HEALTH_RANK: Record<ObsNodeHealth, number> = { unknown: 0, ok: 1, warn: 2, critical: 3 };
const worstHealth = (a: ObsNodeHealth, b: ObsNodeHealth): ObsNodeHealth => (HEALTH_RANK[b] > HEALTH_RANK[a] ? b : a);

export function namespacesOf(data: ObsServiceMap): Array<{ name: string; services: number }> {
  const counts = new Map<string, number>();
  for (const node of data.nodes) if (node.namespace) counts.set(node.namespace, (counts.get(node.namespace) ?? 0) + 1);
  return [...counts].map(([name, services]) => ({ name, services })).sort((a, b) => a.name.localeCompare(b.name));
}

const worst = (a: number | null, b: number | null) => (a === null ? b : b === null ? a : Math.max(a, b));
const add = (a: number | null, b: number | null) => (a === null && b === null ? null : (a ?? 0) + (b ?? 0));

function foldLinks(edges: ObsMapEdge[], name: (id: string, end: "source" | "target") => string): MapLink[] {
  const out = new Map<string, MapLink & { failed: number }>();
  for (const edge of edges) {
    const source = name(edge.source, "source"), target = name(edge.target, "target");
    if (source === target) continue;
    const key = `${source}\0${target}`;
    const rate = edge.rps ?? 0;
    const failed = (rate * (edge.error_pct ?? 0)) / 100;
    const via = edge.via ? rate : null;
    const seen = out.get(key);
    if (!seen) { out.set(key, { ...edge, source, target, calls: 1, failed, via_rps: via }); continue; }
    seen.calls += 1;
    seen.via_rps = add(seen.via_rps, via);
    if (edge.via) seen.via = edge.via;
    seen.failed += failed;
    seen.rps = add(seen.rps, edge.rps);
    seen.p95_ms = worst(seen.p95_ms, edge.p95_ms);
    const total = seen.rps ?? 0;
    seen.error_pct = total > 0 ? (100 * seen.failed) / total : seen.error_pct;
  }
  return [...out.values()].map(({ failed: _failed, ...link }) => link);
}

/** What the map draws for these filters; the numbers are never made up, only summed. */
/** A CronJob run reports as the job plus its scheduled minute; ten-minute jobs would add six boxes an hour. */
const CRON_RUN = /-\d{8,}$/;
const addRate = (a: number | null, b: number | null) => (a === null ? b : b === null ? a : a + b);
const mixError = (a: { rps: number | null; error_pct: number | null }, b: { rps: number | null; error_pct: number | null }) => {
  if (a.error_pct === null || b.error_pct === null) return a.error_pct ?? b.error_pct;
  const total = (a.rps ?? 0) + (b.rps ?? 0);
  return total > 0 ? (a.error_pct * (a.rps ?? 0) + b.error_pct * (b.rps ?? 0)) / total : Math.max(a.error_pct, b.error_pct);
};

/** One node per CronJob, its runs' traffic added up, and their calls merged. */
export function foldCronRuns(data: ObsServiceMap): ObsServiceMap {
  const rename = new Map<string, string>();
  for (const node of data.nodes) if (node.kind === "service" && CRON_RUN.test(node.id)) rename.set(node.id, node.id.replace(CRON_RUN, ""));
  if (!rename.size) return data;
  const to = (id: string) => rename.get(id) ?? id;
  const nodes = new Map<string, ObsMapNode>();
  for (const node of data.nodes) {
    const id = to(node.id);
    const seen = nodes.get(id);
    if (!seen) { nodes.set(id, { ...node, id, name: rename.has(node.id) ? id : node.name }); continue; }
    nodes.set(id, { ...seen, namespace: seen.namespace || node.namespace, rps: addRate(seen.rps, node.rps), error_pct: mixError(seen, node),
      p95_ms: worst(seen.p95_ms, node.p95_ms), health: worstHealth(seen.health, node.health) });
  }
  const edges = new Map<string, ObsMapEdge>();
  for (const edge of data.edges) {
    const next = { ...edge, source: to(edge.source), target: to(edge.target) };
    const key = `${next.source}\u0000${next.target}\u0000${next.via ?? ""}`;
    const seen = edges.get(key);
    edges.set(key, seen ? { ...seen, rps: addRate(seen.rps, next.rps), error_pct: mixError(seen, next), p95_ms: worst(seen.p95_ms, next.p95_ms) } : next);
  }
  return { ...data, nodes: [...nodes.values()], edges: [...edges.values()] };
}

export function buildMapView(data: ObsServiceMap, options: MapOptions): MapView {
  data = foldCronRuns(data);
  const needle = options.search.trim().toLowerCase();
  const picked = new Set(options.namespaces);
  const nodes = new Map(data.nodes.map((node) => [node.id, node]));
  const asked = (node: ObsMapNode) => {
    if (picked.size && !picked.has(node.namespace ?? "")) return false;
    if (needle && !node.id.toLowerCase().includes(needle) && !(node.name ?? "").toLowerCase().includes(needle) && !(node.namespace ?? "").toLowerCase().includes(needle)) return false;
    if (options.errorsOnly && !((node.error_pct ?? 0) > 0)) return false;
    return true;
  };
  const filtering = picked.size > 0 || needle !== "" || options.errorsOnly;
  // Untraced callers reach almost every service: drawn, they are a fan of lines that says
  // only "something outside the traces calls this". Folded, the rate stays on each box.
  const untracedTo = new Map<string, number>();
  // A gateway controller watching the Kubernetes API is the busiest line on most
  // maps and says nothing about how the application's requests flow.
  const platformFrom = new Set<string>();
  const all = data.edges.filter((edge) => {
    if (!options.platform && (isPlatform(nodes.get(edge.target)) || isPlatform(nodes.get(edge.source)))) {
      platformFrom.add(isPlatform(nodes.get(edge.target)) ? edge.source : edge.target);
      return false;
    }
    if (options.untraced || edge.source !== UNTRACED) return true;
    untracedTo.set(edge.target, (untracedTo.get(edge.target) ?? 0) + (edge.rps ?? 0));
    return false;
  });
  const wanted = new Set(data.nodes.filter(asked).map((node) => node.id));
  if (!options.untraced) wanted.delete(UNTRACED);
  if (!options.platform) for (const node of data.nodes) if (isPlatform(node)) wanted.delete(node.id);
  const near = new Set(wanted);
  if (filtering) {
    for (const edge of all) {
      if (wanted.has(edge.source)) near.add(edge.target);
      if (wanted.has(edge.target)) near.add(edge.source);
    }
  }
  const edges = all.filter((edge) => filtering ? wanted.has(edge.source) || wanted.has(edge.target) : true)
    .filter((edge) => !options.errorsOnly || (edge.error_pct ?? 0) > 0 || (wanted.has(edge.source) && wanted.has(edge.target)));
  const groupOf = (id: string, end: "source" | "target") => {
    const external = end === "source" ? EXTERNAL_IN : EXTERNAL_OUT;
    const node = nodes.get(id);
    if (!options.grouped) return node?.kind === "private" && !options.endpoints ? PRIVATE_GROUP : id;
    if (node?.namespace) return node.namespace;
    if (isPlatform(node)) return PLATFORM;
    if (node?.kind === "private") return PRIVATE_GROUP;
    if (node?.kind === "database" || node?.kind === "cache" || node?.kind === "queue") return DEPENDENCY_GROUP;
    // A service without a namespace is one the workspace's traces name but whose pods
    // it does not see (another project's, or one called through a public address).
    return node?.kind === "service" ? id : external;
  };
  const ends = new Map<string, Set<"source" | "target">>();
  for (const edge of edges) {
    for (const [id, end] of [[edge.source, "source"], [edge.target, "target"]] as const) {
      if (!ends.has(id)) ends.set(id, new Set());
      ends.get(id)!.add(end);
    }
  }
  const boxes = new Map<string, MapBox>();
  const untracedBox = new Map<string, number>();
  for (const [id, rate] of untracedTo) {
    if (!near.has(id)) continue;
    const key = groupOf(id, "target");
    untracedBox.set(key, (untracedBox.get(key) ?? 0) + rate);
  }
  for (const id of near) {
    const node = nodes.get(id);
    if (!node) continue;
    const context = !wanted.has(id);
    const keys = new Set([...(ends.get(id) ?? ["target" as const])].map((end) => groupOf(id, end)));
    for (const key of keys) {
      const seen = boxes.get(key);
      if (!seen) {
        boxes.set(key, { ...node, id: key, name: key === id ? node.name || node.id : key, namespace: key === id ? node.namespace ?? "" : key, members: 1, group: key !== id, context, untraced: untracedBox.get(key) ?? null, kind: key === id ? node.kind : key === EXTERNAL_IN || key === EXTERNAL_OUT ? "external" : key === DEPENDENCY_GROUP ? "database" : key === PRIVATE_GROUP ? "private" : key === PLATFORM ? "kubernetes" : "service" });
        continue;
      }
      seen.members += 1;
      // The share of the group's requests that failed, as the calls into it read; health still flags its worst member.
      seen.error_pct = mixError(seen, node);
      seen.rps = add(seen.rps, node.rps);
      seen.p95_ms = worst(seen.p95_ms, node.p95_ms);
      seen.health = worstHealth(seen.health, node.health);
      seen.context = seen.context && context;
    }
  }
  const links = foldLinks(edges, groupOf).filter((link) => boxes.has(link.source) && boxes.has(link.target));
  // A box nothing connects says nothing on a map, unless it is all there is, or
  // untraced callers reach it: a service called only from outside the traces is still one.
  const linked = new Set(links.flatMap((link) => [link.source, link.target]));
  const shown = [...boxes.values()].filter((box) => linked.has(box.id) || (filtering && !box.context) || untracedBox.has(box.id));
  return {
    boxes: shown.sort((a, b) => a.id.localeCompare(b.id)), links, total: data.nodes.length,
    folded: {
      untraced: [...untracedBox.keys()].filter((id) => boxes.has(id)).length,
      endpoints: options.grouped || options.endpoints ? 0 : boxes.get(PRIVATE_GROUP)?.members ?? 0,
      platform: [...platformFrom].filter((id) => near.has(id) || !filtering).length,
    },
  };
}

/** Pairs each link with its reverse, if any, so a two-way call is one line rather than a loop. */
export function pairLinks(links: MapLink[]): MapPair[] {
  const byKey = new Map(links.map((link) => [`${link.source}\0${link.target}`, link]));
  const done = new Set<MapLink>();
  const pairs: MapPair[] = [];
  for (const link of links) {
    if (done.has(link)) continue;
    const back = byKey.get(`${link.target}\0${link.source}`);
    done.add(link);
    if (!back) { pairs.push({ link }); continue; }
    done.add(back);
    pairs.push((back.rps ?? 0) > (link.rps ?? 0) ? { link: back, back: link } : { link, back });
  }
  return pairs;
}
