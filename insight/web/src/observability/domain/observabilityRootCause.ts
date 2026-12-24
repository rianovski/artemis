// Home › root cause (2026-12-16): the issues core-api found, held against the
// workspace's other evidence on one clock and one map. Two pure answers:
//
// - correlate(): deploys, alerts, errors and error log lines bucketed onto one
//   time axis, with the release that most likely set it off (the last one
//   shipped shortly before the first alert or the error climb).
// - rootCauseGraph(): the failing part of the dependency map with one node
//   picked as the most likely start. As with a trace (rootCause in
//   observabilityDiagnose), a failing node that calls another failing node is
//   a symptom; the deepest failing node is the cause. A service whose own
//   errors say "a dependency" (diagnoseError) hands the blame to the callee
//   its calls fail against, even when that callee is not judged itself.

import { diagnoseError, type Diagnosis } from "./observabilityDiagnose.ts";

export interface PointLike { t: number; v: number }
export interface SeriesLike { name: string; points: PointLike[] }
export interface ChangeLike { time: string; kind: string; title: string; detail?: string }
export interface IssueLike {
  id: string; severity: "critical" | "warning" | "info"; title: string; since?: string;
  entity: { kind: string; namespace?: string; name: string };
  signals: Array<{ severity: string; title: string; since?: string }>;
  changes: ChangeLike[];
}
export interface ErrorGroupLike { service: string; message: string; http_status: string; count: number; points: PointLike[] }
export interface MapNodeLike { id: string; name: string; kind: string; health: "ok" | "warn" | "critical" | "unknown"; namespace?: string; rps: number | null; error_pct: number | null; p95_ms: number | null }
export interface MapEdgeLike { source: string; target: string; rps: number | null; error_pct: number | null }

const MIN = 60;
/** A release this close before the first alert is a suspect; older ones are background. */
export const SUSPECT_WINDOW = 60 * MIN;
const ERROR_LEVELS = /^(error|err|fatal|critical|crit|emerg|alert|panic)$/i;
const sec = (iso: string) => Math.floor(Date.parse(iso) / 1000);
const same = (a?: string, b?: string) => (a ?? "").toLowerCase() === (b ?? "").toLowerCase();

// ---------------------------------------------------------------- timeline

export interface TimelineEvent { t: number; title: string; detail?: string; severity?: "critical" | "warning" | "info"; who?: string }
export interface TimelineBucket { t: number; errors: number; logs: number }
export interface Correlation {
  from: number; to: number; step: number;
  buckets: TimelineBucket[];
  deploys: TimelineEvent[];
  alerts: TimelineEvent[];
  /** What the logs lane counts: error lines when the volume is split by level, else every line. */
  logsLabel: "error log lines" | "log lines";
  /** First alert of a critical or warning issue of the story, one that began in the window when there is one. */
  firstAlert: TimelineEvent | null;
  /** First bucket where errors climb clear of their own baseline. */
  errorOnset: number | null;
  /** When the trouble started: the first alert or the error climb, whichever came first. */
  began: number | null;
  /** The trouble was already there when the window opened, so `began` is only the window's start. */
  before: boolean;
  /** The release shipped last before the trouble started, within SUSPECT_WINDOW; one of the story's services goes first. */
  suspect: { deploy: TimelineEvent; lead: number; start: number } | null;
}

/** Buckets for a span: about 60 across, on whole minutes. */
export function bucketStep(from: number, to: number, across = 60): number {
  const raw = Math.max(MIN, (to - from) / across);
  const steps = [60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400];
  return steps.find((s) => s >= raw) ?? steps[steps.length - 1];
}

/** The first bucket whose errors stand clear of the ones before it (3× their median, and at least 3). */
export function onset(values: number[]): number | null {
  for (let i = 0; i < values.length; i++) {
    const before = values.slice(0, i).filter((v) => v >= 0).sort((a, b) => a - b);
    const median = before.length ? before[Math.floor(before.length / 2)] : 0;
    if (values[i] >= 3 && values[i] > median * 3) return i;
  }
  return null;
}

/** Whether an issue on `entity` or a release called `name` is about one of these services; a pod counts as its workload's. */
function about(names: ReadonlyArray<string> | undefined, name: string | undefined): boolean {
  const n = (name ?? "").toLowerCase();
  return Boolean(n) && (names ?? []).some((s) => { const own = s.toLowerCase(); return own !== "" && (n === own || n.startsWith(`${own}-`) || n.startsWith(`${own} `)); });
}

export function correlate(input: {
  from: number; to: number;
  releases: ChangeLike[]; issues: IssueLike[];
  errors?: ErrorGroupLike[] | null; logVolume?: SeriesLike[] | null;
  /** Only this service's errors and alerts (a node picked on the map). */
  focus?: { name: string; namespace?: string } | null;
  /** The services the trouble runs through (storyOf). An alert or release elsewhere starts the story only when none of these has one. */
  story?: ReadonlyArray<string>;
}): Correlation {
  const { from, to, focus } = input;
  const step = bucketStep(from, to);
  const start = Math.floor(from / step) * step;
  const count = Math.max(1, Math.ceil((to - start) / step));
  const buckets: TimelineBucket[] = Array.from({ length: count }, (_, i) => ({ t: start + i * step, errors: 0, logs: 0 }));
  const slot = (t: number) => { const i = Math.floor((t - start) / step); return i >= 0 && i < count ? buckets[i] : null; };

  for (const g of input.errors ?? []) {
    if (focus && !same(g.service, focus.name)) continue;
    for (const p of g.points) { const b = slot(p.t); if (b && Number.isFinite(p.v)) b.errors += p.v; }
  }
  const volume = input.logVolume ?? [];
  const byLevel = volume.filter((s) => ERROR_LEVELS.test(s.name));
  const counted = byLevel.length ? byLevel : volume.filter((s) => s.name === "total" || volume.length === 1);
  for (const s of counted) for (const p of s.points) { const b = slot(p.t); if (b && Number.isFinite(p.v)) b.logs += p.v; }

  const inRange = (t: number) => t >= from && t <= to;
  const deploys = new Map<string, TimelineEvent>();
  const addDeploy = (c: ChangeLike, who?: string) => {
    const t = sec(c.time);
    if (!Number.isFinite(t) || !inRange(t)) return;
    const key = `${t}\0${c.title}`;
    if (!deploys.has(key)) deploys.set(key, { t, title: c.title, detail: c.detail || undefined, who });
  };
  for (const r of input.releases) addDeploy(r);
  const issues = input.issues.filter((i) => !focus || (same(i.entity.name, focus.name) && (!focus.namespace || !i.entity.namespace || same(i.entity.namespace, focus.namespace))));
  for (const i of issues) for (const c of i.changes) if (c.kind === "deploy") addDeploy(c, i.entity.name);

  const alerts: TimelineEvent[] = [];
  const old = new Set<TimelineEvent>();
  for (const i of issues) {
    const t = i.since ? sec(i.since) : NaN;
    if (!Number.isFinite(t)) continue;
    const alert = { t: Math.max(t, from), title: i.title, severity: i.severity, who: i.entity.name };
    if (t < from) old.add(alert);
    alerts.push(alert);
  }
  alerts.sort((a, b) => a.t - b.t);
  const deployList = [...deploys.values()].sort((a, b) => a.t - b.t);

  const rank = { critical: 0, warning: 1, info: 2 };
  const at = onset(buckets.map((b) => b.errors));
  const errorOnset = at === null || at === 0 ? null : buckets[at].t;
  // A pod that has been restarting for days is on every page. It is not when
  // today's errors began, unless nothing else says when they did.
  const real = alerts.filter((a) => a.severity !== "info").sort((a, b) => a.t - b.t || rank[a.severity!] - rank[b.severity!]);
  const ours = real.filter((a) => about(input.story, a.who));
  const pool = ours.length ? ours : real;
  const firstAlert = pool.find((a) => !old.has(a)) ?? (errorOnset === null ? pool[0] : undefined) ?? null;
  const before = firstAlert !== null && old.has(firstAlert);
  const trouble = [firstAlert?.t, errorOnset].filter((t): t is number => t != null);
  const begin = trouble.length ? Math.min(...trouble) : null;
  let suspect: Correlation["suspect"] = null;
  if (begin !== null) {
    // The error bucket that marks the onset can start just before the release inside it.
    const near = [...deployList].reverse().filter((d) => d.t <= begin + step && begin - d.t <= SUSPECT_WINDOW);
    const deploy = near.find((d) => about(input.story, d.who) || about(input.story, d.title)) ?? near[0];
    if (deploy) suspect = { deploy, lead: Math.max(0, begin - deploy.t), start: begin };
  }
  return { from, to, step, buckets, deploys: deployList, alerts, logsLabel: byLevel.length ? "error log lines" : "log lines", firstAlert, errorOnset, began: begin, before, suspect };
}

// ------------------------------------------------------------------- graph

export type NodeRole = "root" | "symptom" | "failing" | "neighbor";
export interface CauseNode extends MapNodeLike {
  role: NodeRole;
  /** The worst health issue on this node, when core-api raised one. */
  issue?: IssueLike;
  /** Why its errors happen, from its most frequent error group. */
  diagnosis?: Diagnosis & { message: string; count: number };
  /** For a dependency picked because a failing caller's errors point at it: that caller and how its calls fail. */
  blamedBy?: { name: string; error_pct: number | null; diagnosis?: Diagnosis & { message: string; count: number } };
}
export interface CauseEdge extends MapEdgeLike { failing: boolean }
export interface CauseGraph {
  nodes: CauseNode[];
  edges: CauseEdge[];
  root: CauseNode | null;
  /** One sentence on why that node was picked. */
  reason: string;
  /** Failing nodes left out to keep the graph small. */
  hidden: number;
}

const FAILING_EDGE = 5; // % of calls, the map's own "failing" line
const isBad = (h: string) => h === "critical" || h === "warn";
const SEV: Record<string, number> = { critical: 0, warning: 1, info: 2 };

/** The health issue raised on a map node, matched by name (and namespace when both have one). */
function issueFor(node: MapNodeLike, issues: IssueLike[]): IssueLike | undefined {
  return issues
    .filter((i) => i.severity !== "info" && ["service", "workload", "pod", "database"].includes(i.entity.kind))
    .filter((i) => same(i.entity.name, node.name) || (i.entity.kind === "pod" && node.name && i.entity.name.toLowerCase().startsWith(`${node.name.toLowerCase()}-`)))
    .filter((i) => !node.namespace || !i.entity.namespace || same(node.namespace, i.entity.namespace))
    .sort((a, b) => SEV[a.severity] - SEV[b.severity])[0];
}

function diagnose(node: MapNodeLike, errors: ErrorGroupLike[]): CauseNode["diagnosis"] {
  const top = errors.filter((g) => same(g.service, node.name)).sort((a, b) => b.count - a.count)[0];
  if (!top) return undefined;
  const d = diagnoseError("", top.message, top.http_status);
  return d ? { ...d, message: top.message, count: top.count } : undefined;
}

export function rootCauseGraph(map: { nodes: MapNodeLike[]; edges: MapEdgeLike[] } | null | undefined, issues: IssueLike[], errors: ErrorGroupLike[] = [], limit = 12): CauseGraph | null {
  if (!map?.nodes.length) return null;
  const byId = new Map(map.nodes.map((n) => [n.id, n]));
  const edges = map.edges.filter((e) => e.source !== e.target && byId.has(e.source) && byId.has(e.target));
  const info = new Map<string, { issue?: IssueLike; diagnosis?: CauseNode["diagnosis"] }>();
  for (const n of map.nodes) info.set(n.id, { issue: issueFor(n, issues), diagnosis: diagnose(n, errors) });
  const failing = new Set(map.nodes.filter((n) => isBad(n.health) || info.get(n.id)!.issue).map((n) => n.id));
  if (!failing.size) return null;

  const callees = (id: string) => edges.filter((e) => e.source === id);
  // A failing service blaming a dependency hands it to the callee its calls fail against.
  const blamed = new Map<string, string>();
  for (const id of failing) {
    const d = info.get(id)!.diagnosis;
    if (d?.side !== "a dependency") continue;
    const worst = callees(id).filter((e) => (e.error_pct ?? 0) >= FAILING_EDGE).sort((a, b) => (b.error_pct ?? 0) - (a.error_pct ?? 0))[0];
    if (worst && !failing.has(worst.target)) blamed.set(worst.target, id);
  }
  const suspects = new Set([...failing, ...blamed.keys()]);
  // Deepest first: a suspect none of whose callees is also a suspect.
  const leaves = [...suspects].filter((id) => !callees(id).some((e) => suspects.has(e.target) && e.target !== id));
  const since = (id: string) => { const s = info.get(id)?.issue?.since; return s ? Date.parse(s) : Infinity; };
  const weight = (id: string) => {
    const n = byId.get(id)!;
    const sev = info.get(id)?.issue?.severity;
    return n.health === "critical" || sev === "critical" ? 0 : blamed.has(id) ? 1 : 2;
  };
  const pick = (ids: string[]) => [...ids].sort((a, b) => weight(a) - weight(b) || since(a) - since(b) || (byId.get(b)!.error_pct ?? 0) - (byId.get(a)!.error_pct ?? 0))[0];
  // A cycle of failing services has no leaf: the earliest of them stands in.
  const rootId = pick(leaves.length ? leaves : [...suspects]);

  // Who is a symptom: everything upstream of the root along failing nodes.
  const symptoms = new Set<string>();
  const queue = [rootId];
  while (queue.length) {
    const id = queue.shift()!;
    for (const e of edges) if (e.target === id && suspects.has(e.source) && !symptoms.has(e.source) && e.source !== rootId) { symptoms.add(e.source); queue.push(e.source); }
  }

  // Keep it small: the root, the suspects nearest it, then their neighbours by traffic.
  const keep: string[] = [rootId, ...[...symptoms], ...[...suspects].filter((id) => id !== rootId && !symptoms.has(id))];
  const shownSuspects = keep.slice(0, limit);
  const hidden = keep.length - shownSuspects.length;
  const chosen = new Set(shownSuspects);
  const neighbours = edges.filter((e) => chosen.has(e.source) !== chosen.has(e.target)).map((e) => (chosen.has(e.source) ? e.target : e.source));
  const busy = [...new Set(neighbours)].sort((a, b) => (byId.get(b)!.rps ?? 0) - (byId.get(a)!.rps ?? 0));
  for (const id of busy) { if (chosen.size >= limit + 2) break; chosen.add(id); }

  const role = (id: string): NodeRole => id === rootId ? "root" : symptoms.has(id) ? "symptom" : suspects.has(id) ? "failing" : "neighbor";
  // A failing dependency has no error group of its own either: what its
  // failing callers log about it is the evidence, the worst of them first.
  const callerOf = (id: string) => edges.filter((e) => e.target === id && failing.has(e.source) && (e.error_pct ?? 0) >= FAILING_EDGE && info.get(e.source)!.diagnosis?.side === "a dependency")
    .sort((a, b) => (b.error_pct ?? 0) - (a.error_pct ?? 0))[0]?.source;
  const blame = (id: string): CauseNode["blamedBy"] => {
    const by = blamed.get(id) ?? (id === rootId && !info.get(id)!.diagnosis ? callerOf(id) : undefined);
    if (!by) return undefined;
    const e = edges.find((x) => x.source === by && x.target === id);
    return { name: byId.get(by)!.name, error_pct: e?.error_pct ?? null, diagnosis: info.get(by)?.diagnosis };
  };
  const nodes: CauseNode[] = [...chosen].map((id) => ({ ...byId.get(id)!, role: role(id), ...info.get(id), blamedBy: blame(id) }));
  const nodeEdges: CauseEdge[] = edges.filter((e) => chosen.has(e.source) && chosen.has(e.target))
    .map((e) => ({ ...e, failing: (e.error_pct ?? 0) >= FAILING_EDGE || (suspects.has(e.source) && suspects.has(e.target)) }));
  const root = nodes.find((n) => n.role === "root") ?? null;
  return { nodes, edges: nodeEdges, root, reason: root ? reasonFor(root, blamed.get(rootId) ? byId.get(blamed.get(rootId)!) : undefined, symptoms.size, nodeEdges) : "", hidden };
}

/** The services the trouble runs through: where it most likely starts, who reacts to it, and who points at it. */
export function storyOf(graph: CauseGraph | null): string[] {
  if (!graph?.root) return [];
  const names = graph.nodes.filter((n) => n.role === "root" || n.role === "symptom").map((n) => n.name);
  return [...new Set([...names, ...(graph.root.blamedBy ? [graph.root.blamedBy.name] : [])])];
}

function reasonFor(root: CauseNode, blamer: MapNodeLike | undefined, symptoms: number, edges: CauseEdge[]): string {
  const upstream = symptoms ? ` ${symptoms === 1 ? "The one failing service that calls it" : `The ${symptoms} failing services upstream`} ${symptoms === 1 ? "is" : "are"} most likely only reacting to it.` : "";
  if (blamer) {
    const e = edges.find((x) => x.source === blamer.id && x.target === root.id);
    return `${blamer.name} fails with errors that point at a dependency, and ${e?.error_pct != null ? `${Math.round(e.error_pct)}% of` : "its"} calls to ${root.name} fail.${upstream}`;
  }
  const own = root.diagnosis ? ` Its errors read as “${root.diagnosis.title.toLowerCase()}”.` : root.issue ? ` ${root.issue.title}.` : "";
  return `${root.name} is failing and calls nothing else that is failing, so the trouble most likely starts there.${own}${upstream}`;
}

// ----------------------------------------------------------------- verdict

const ago = (seconds: number) => seconds < 90 ? `${Math.max(1, Math.round(seconds / 60))} min` : seconds < 5400 ? `${Math.round(seconds / 60)} min` : `${Math.round(seconds / 3600)} h`;

/** The panel's one-line answer: where it most likely starts, and what changed just before. */
export function rootCauseVerdict(graph: CauseGraph | null, timeline: Correlation | null, fallback?: IssueLike): string {
  const parts: string[] = [];
  const root = graph?.root;
  if (root) parts.push(`Most likely starts at ${root.name}${root.diagnosis ? `: ${root.diagnosis.title.toLowerCase()}` : root.issue ? `: ${root.issue.title.charAt(0).toLowerCase()}${root.issue.title.slice(1)}` : ""}.`);
  else if (fallback) parts.push(`Worst right now: ${fallback.entity.name}, ${fallback.title.charAt(0).toLowerCase()}${fallback.title.slice(1)}.`);
  const s = timeline?.suspect;
  if (s) parts.push(`It began ${s.lead < 60 ? "right after" : `${ago(s.lead)} after`} release “${s.deploy.title}”${s.deploy.who && s.deploy.who !== root?.name ? ` on ${s.deploy.who}` : ""}.`);
  else if (timeline && (timeline.firstAlert || timeline.errorOnset) && timeline.deploys.length === 0) parts.push("No release in this window, so look at load, a dependency or the platform first.");
  return parts.join(" ");
}

// ------------------------------------------------------------------ spread

export interface SpreadStep { kind: "release" | "root" | "symptom" | "alert"; t: number | null; title: string; detail?: string; names?: string[] }

/**
 * How it spread, in order: the suspect release, the most likely start, what
 * reacted to it, and the first alert. A step with nothing to show is left out;
 * times come from the timeline (error onset) and the issues' own start.
 */
export function spreadChain(graph: CauseGraph | null, c: Correlation | null): SpreadStep[] {
  const steps: SpreadStep[] = [];
  const since = (n: CauseNode) => (n.issue?.since ? Math.floor(Date.parse(n.issue.since) / 1000) : null);
  if (c?.suspect) steps.push({ kind: "release", t: c.suspect.deploy.t, title: c.suspect.deploy.title, detail: c.suspect.deploy.who });
  const root = graph?.root;
  if (root) {
    const t = [c?.errorOnset ?? null, since(root)].filter((x): x is number => x !== null);
    steps.push({ kind: "root", t: t.length ? Math.min(...t) : null, title: root.name, detail: root.diagnosis?.title ?? root.blamedBy?.diagnosis?.title ?? root.issue?.title });
  }
  const symptoms = (graph?.nodes ?? []).filter((n) => n.role === "symptom")
    .sort((a, b) => (since(a) ?? Infinity) - (since(b) ?? Infinity));
  if (symptoms.length) {
    const ts = symptoms.map(since).filter((x): x is number => x !== null);
    steps.push({ kind: "symptom", t: ts.length ? Math.min(...ts) : null, title: symptoms.length === 1 ? symptoms[0].name : `${symptoms.length} services`, names: symptoms.map((n) => n.name), detail: "reacting to it" });
  }
  if (c?.firstAlert) steps.push({ kind: "alert", t: c.firstAlert.t, title: "First alert", detail: c.firstAlert.who });
  return steps;
}
