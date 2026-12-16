// Home issue card (2026-11-30 redesign): one sentence on what is broken, the
// figures that prove it, which likely causes the signals confirm or rule out,
// and the change timeline with repeated Kubernetes events folded into one row.
// Pure functions over the health issue core-api sends; no second rule set:
// the causes come from the explanation observabilityHealth already picked.

import type { HealthIssueLike, HealthSignalLike } from "./observabilityHealth.ts";
import type { Explanation } from "./observabilityExplain.ts";

export interface ChangeLike { time: string; kind: string; title: string; detail: string; reason?: string }

export interface StoryFact { label: string; value: string; tone?: "bad" }

export interface IssueStory {
  /** What is broken, in one sentence; null when the signals do not name a container failure. */
  headline: string | null;
  /** Figures that back the headline, as label and value: replicas, back-offs, image. */
  facts: StoryFact[];
  /** The pod and container the failure is in, when a container signal names them. */
  pod?: string;
  container?: string;
}

const num = (n: number) => n.toLocaleString("en-GB");
const containerOf = (detail: string) => /container (\S+) of pod (\S+)/.exec(detail);
const COUNT = /\((\d[\d,]*)×\)/;
const countOf = (text: string) => { const m = COUNT.exec(text); return m ? Number(m[1].replace(/,/g, "")) : 0; };
const IMAGE = /image "([^"]+)"/;
/** "registry.example/team/lms-api:432513" → "lms-api:432513"; the host adds nothing a reader acts on. */
export const shortImage = (ref: string) => ref.split("/").pop() ?? ref;

/** Pod names carry a ReplicaSet hash and a suffix; the suffix alone tells pods apart. */
export const shortPod = (pod: string) => { const parts = pod.split("-"); return parts.length > 2 ? `…${parts[parts.length - 1]}` : pod; };

export function issueStory(issue: HealthIssueLike & { changes?: ChangeLike[] }): IssueStory {
  const signals = issue.signals;
  const waiting = signals.find((s) => s.source === "container" && /^(init-)?waiting:/.test(s.reason ?? ""));
  const ended = signals.find((s) => s.source === "container" && (s.reason ?? "").startsWith("terminated:"));
  const replicas = signals.find((s) => s.reason === "replicas" || s.source === "workload" && /replica/i.test(s.title));
  const named = containerOf(waiting?.detail ?? "") ?? containerOf(ended?.detail ?? "");
  const container = named?.[1];
  const pod = waiting?.ref ?? ended?.ref ?? named?.[2];
  const exit = typeof ended?.value === "number" ? ended.value : (/exit code (\d+)/.exec(ended?.detail ?? "")?.[1] ?? null);
  const why = (waiting?.reason ?? "").split(":")[1] ?? "";
  const ended_reason = (ended?.reason ?? "").split(":")[1] ?? "";
  const who = container ? `Container ${container}` : "The container";

  let headline: string | null = null;
  if (/ImagePullBackOff|ErrImagePull|InvalidImageName/.test(why)) headline = `${who} cannot start: its image cannot be pulled`;
  else if (ended_reason === "OOMKilled") headline = `${who} runs out of memory and is killed`;
  else if (why === "CrashLoopBackOff" || ended) headline = `${who} crashes at start-up${exit !== null ? ` (exit code ${exit})` : ""}`;
  else if (why === "CreateContainerConfigError") headline = `${who} cannot start: a secret or config map it needs is missing`;

  const facts: StoryFact[] = [];
  const ready = /(\d+) of (\d+)/.exec(replicas?.detail ?? "");
  if (ready) facts.push({ label: "Ready", value: `${ready[1]} / ${ready[2]}`, tone: ready[1] === "0" ? "bad" : undefined });
  if (exit !== null) facts.push({ label: "Exit code", value: String(exit), tone: "bad" });
  const changes = issue.changes ?? [];
  const backoffs = Math.max(0, ...changes.filter((c) => /back-?off/i.test(`${c.title} ${c.detail}`)).map((c) => countOf(c.detail) || countOf(c.title)));
  if (backoffs > 1) facts.push({ label: "Back-offs", value: num(backoffs) });
  const image = changes.map((c) => IMAGE.exec(c.detail) ?? IMAGE.exec(c.title)).find(Boolean)?.[1];
  if (image) facts.push({ label: "Image", value: shortImage(image) });
  return { headline, facts, pod, container };
}

/** Signals that explain the issue now, and ones on the same entity that most likely do not. */
const BACKGROUND = new Set(["security"]);
export function splitSignals<T extends HealthSignalLike>(signals: T[]): { direct: T[]; background: T[] } {
  const direct = signals.filter((s) => !BACKGROUND.has(s.source));
  // Only split when something is left to lead with; a security-only issue keeps its signal in front.
  return direct.length ? { direct, background: signals.filter((s) => BACKGROUND.has(s.source)) } : { direct: signals, background: [] };
}

export type CauseVerdict = "match" | "ruled_out" | "open";
export interface CheckedCause { text: string; verdict: CauseVerdict; why?: string }

const MIN = 60_000;
/**
 * The explanation's likely causes, each held against the issue's own signals:
 * confirmed, ruled out, or still open. Only the replica explanation has checks
 * today; every other explanation's causes come back open, in their order.
 */
export function checkCauses(x: Explanation, issue: HealthIssueLike, now: number): CheckedCause[] {
  const open = (text: string): CheckedCause => ({ text, verdict: "open" });
  if (x.title !== "Fewer replicas running than wanted") return x.causes.map(open);
  const reasons = issue.signals.map((s) => s.reason ?? "");
  const crash = issue.signals.find((s) => s.source === "container");
  const pending = reasons.includes("phase_Pending");
  const node = issue.signals.some((s) => s.source === "node");
  const lasted = issue.since ? now - Date.parse(issue.since) : 0;
  const crashWhy = crash ? [crash.title, typeof crash.value === "number" ? `exit code ${crash.value}` : ""].filter(Boolean).join(", ") : "";
  const exited = issue.signals.find((s) => (s.reason ?? "").startsWith("terminated:"));
  const evidence = [crash?.title, exited && typeof exited.value === "number" ? `exit code ${exited.value}` : ""].filter(Boolean).join(" and ") || crashWhy;
  const checks: Array<(text: string) => CheckedCause> = [
    (text) => crash ? { text, verdict: "match", why: evidence } : open(text),
    (text) => pending ? { text, verdict: "match", why: "a pod is Pending" } : crash ? { text, verdict: "ruled_out", why: "the pod was placed on a node: its container ran" } : open(text),
    (text) => lasted > 30 * MIN ? { text, verdict: "ruled_out", why: "it has lasted too long for a rollout" } : open(text),
    (text) => node ? { text, verdict: "match", why: "a node signal is on the same issue" } : open(text),
  ];
  const checked = x.causes.map((c, i) => (checks[i] ?? open)(c));
  const rank: Record<CauseVerdict, number> = { match: 0, open: 1, ruled_out: 2 };
  return checked.map((c, i) => ({ c, i })).sort((a, b) => rank[a.c.verdict] - rank[b.c.verdict] || a.i - b.i).map(({ c }) => c);
}

export interface TimelineRow { time: string; kind: "crash" | "image" | "other"; label: string; title: string; detail: string; count: number; first?: boolean }

/**
 * Change rows for the card: the crash loop's back-off, termination and restart
 * events become one row, image pulls one row, the rest stay as they are with
 * long pod names shortened. Newest first; the issue's start closes the list.
 */
export function foldTimeline(changes: ChangeLike[], since?: string): TimelineRow[] {
  const crash = changes.filter((c) => c.kind === "restart" || c.kind === "terminated" || /back-?off/i.test(`${c.title} ${c.detail}`));
  const image = changes.filter((c) => !crash.includes(c) && /pull(ing|ed)? image|Pulling|Pulled/i.test(`${c.title} ${c.detail}`));
  const rest = changes.filter((c) => !crash.includes(c) && !image.includes(c));
  const latest = (list: ChangeLike[]) => list.reduce((a, b) => (Date.parse(b.time) > Date.parse(a.time) ? b : a)).time;
  const strip = (text: string) => text.replace(/[a-z0-9]+(?:-[a-z0-9]+){2,}/gi, (m) => (/\d/.test(m.split("-").pop() ?? "") || m.split("-").length > 3 ? shortPod(m) : m)).replace(COUNT, "").replace(/\s+/g, " ").trim();
  const rows: TimelineRow[] = [];
  if (crash.length) {
    const exit = crash.map((c) => /exit code (\d+)/.exec(c.detail)?.[1]).find(Boolean);
    const pod = crash.map((c) => /([a-z0-9]+(?:-[a-z0-9]+){2,})/i.exec(c.title)?.[1]).find(Boolean);
    rows.push({ time: latest(crash), kind: "crash", label: "Crash loop", title: `Exits${exit ? ` with code ${exit}` : ""}, restarts, backs off`,
      detail: pod ? `pod ${shortPod(pod)}` : "", count: Math.max(crash.length, ...crash.map((c) => countOf(c.detail) || countOf(c.title))) });
  }
  if (image.length) {
    const ref = image.map((c) => IMAGE.exec(c.detail)?.[1]).find(Boolean);
    const bytes = Number(/Image size: (\d+) bytes/.exec(image.map((c) => c.detail).join(" "))?.[1] ?? 0);
    rows.push({ time: latest(image), kind: "image", label: "Image", title: ref ? `Pulls ${shortImage(ref)}` : "Pulls its image",
      detail: bytes ? `${Math.round(bytes / 1e6)} MB` : "", count: Math.max(image.length, ...image.map((c) => countOf(c.detail) || countOf(c.title))) });
  }
  const seen = new Set<string>();
  for (const c of rest) {
    const title = strip(c.title);
    const key = `${c.kind}|${title}`;
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push({ time: c.time, kind: "other", label: c.kind, title, detail: strip(c.detail), count: countOf(c.detail) || countOf(c.title) || 1 });
  }
  rows.sort((a, b) => Date.parse(b.time) - Date.parse(a.time));
  if (since && !rows.some((r) => r.time === since)) rows.push({ time: since, kind: "other", label: "Started", title: "First seen failing", detail: "", count: 1, first: true });
  return rows;
}
