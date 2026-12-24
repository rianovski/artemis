import type { ObsSloBudget } from "../api/observability.ts";

export type BudgetKind = "availability" | "latency";
export interface BudgetStep { from: number; to: number; /** Requests that broke the objective. */ bad: number; requests: number; /** Share of the whole budget this step used. */ spent: number; /** Share left after it. */ left: number }
export interface BudgetBurn { steps: BudgetStep[]; spent: number; /** When nothing was left any more. */ outAt: number | null; /** The stretch that stands out: steps far above the usual one that together took a good part of what was spent. */ event: { from: number; to: number; share: number; bad: number } | null }

/** The window's budget, step by step: it starts whole and every bad request takes its share. */
export function budgetBurn(data: ObsSloBudget, kind: BudgetKind): BudgetBurn {
  const badOf = (s: ObsSloBudget["steps"][number]) => (kind === "availability" ? s.bad : s.slow);
  const target = kind === "availability" ? data.target.availability_target : data.target.latency_target;
  const allowed = (1 - target) * data.steps.reduce((sum, s) => sum + s.requests, 0);
  let spent = 0;
  let outAt: number | null = null;
  const steps = data.steps.map((s) => {
    const bad = badOf(s), share = allowed > 0 ? bad / allowed : 0;
    spent += share;
    if (outAt === null && spent >= 1) outAt = s.t;
    return { from: s.t - data.step_seconds, to: s.t, bad, requests: s.requests, spent: share, left: 1 - spent };
  });
  return { steps, spent, outAt, event: eventOf(steps, spent) };
}

/** A step stands out from this many times the middle one. */
const STANDS_OUT = 3;
/** A stretch is an event when it took this share, in no more than this part of the window. */
const EVENT_SHARE = 0.25, EVENT_LENGTH = 0.25;

function eventOf(steps: BudgetStep[], total: number): BudgetBurn["event"] {
  if (!(total > 0)) return null;
  const usual = [...steps].sort((a, b) => a.spent - b.spent)[Math.floor((steps.length - 1) / 2)].spent;
  let best: BudgetBurn["event"] = null;
  let run: BudgetBurn["event"] = null;
  for (const s of steps) {
    if (s.spent <= 0 || s.spent < usual * STANDS_OUT) { run = null; continue; }
    // A step without requests leaves a gap: what follows it is a stretch of its own.
    run = run && run.to === s.from ? { from: run.from, to: s.to, share: run.share + s.spent / total, bad: run.bad + s.bad } : { from: s.from, to: s.to, share: s.spent / total, bad: s.bad };
    if (!best || run.share > best.share) best = run;
  }
  const span = steps[steps.length - 1].to - steps[0].from;
  return best && best.share >= EVENT_SHARE && best.to - best.from <= span * EVENT_LENGTH ? best : null;
}

/** What the picture says, in one sentence. */
export function budgetSentence(burn: BudgetBurn, when: (from: number, to: number) => string): string {
  if (!burn.steps.length) return "No requests in this window.";
  if (burn.spent <= 0) return "Nothing was spent in this window.";
  if (!burn.event) return "It was spent all through the window, so look for a steady cause, not for one event.";
  return `${Math.round(burn.event.share * 100)}% of what was spent went ${when(burn.event.from, burn.event.to)}.`;
}
