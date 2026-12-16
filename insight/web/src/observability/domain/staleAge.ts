// The API says how old an answer is when it served an older one while it
// reads a newer one (header X-Observability-Stale-Age, in seconds): a page
// opened after a quiet while shows the last answer at once, says how old it
// is, and asks again within seconds instead of making the reader wait for a
// cold read (2026-12-11: Home 8.2 s on DemoShop after a few idle hours).

/** The header, as the browser's HTTP client names it. */
export const STALE_AGE_HEADER = "x-observability-stale-age";

/** How soon a page that got an older answer asks again. */
export const STALE_REREAD_MS = 3_000;

/** How many times in a row it does, before the live beat takes over. */
export const STALE_REREADS = 20;

const ages = new WeakMap<object, number>();

/** Notes the age the API sent with an answer. */
export function markStaleAge(answer: unknown, header: unknown): void {
  const seconds = Number(header);
  if (answer === null || typeof answer !== "object" || !Number.isFinite(seconds) || seconds <= 0) return;
  ages.set(answer, seconds);
  // A page that keeps one part of the answer (`.then((d) => d.items)`) still
  // knows its age; an array's rows are not marked one by one.
  if (Array.isArray(answer)) return;
  for (const part of Object.values(answer)) {
    if (part !== null && typeof part === "object") ages.set(part, seconds);
  }
}

/**
 * How old, in seconds, the oldest part of an answer is; 0 when all of it is
 * fresh. A page that combines answers (an array or an object of them) is as
 * old as its oldest one.
 */
export function staleAgeOf(value: unknown): number {
  if (value === null || typeof value !== "object") return 0;
  let age = ages.get(value) ?? 0;
  for (const part of Array.isArray(value) ? value : Object.values(value)) {
    if (part !== null && typeof part === "object") age = Math.max(age, ages.get(part) ?? 0);
  }
  return age;
}

/** "just now", "40s ago", "12m ago", "3h ago", "2d ago". */
export function ago(seconds: number): string {
  if (seconds < 5) return "just now";
  if (seconds < 60) return `${seconds}s ago`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  return hours < 48 ? `${hours}h ago` : `${Math.floor(hours / 24)}d ago`;
}

// The API says an answer is a part of one still being read (header
// X-Observability-Pending): Home answers with the sources read so far after
// about a second instead of nothing until all are, and the page asks again
// at once until the whole answer is there.

/** The header, as the browser's HTTP client names it. */
export const PENDING_HEADER = "x-observability-pending";

/** How soon a page that got a part of an answer asks again. */
export const PENDING_REREAD_MS = 250;

/** How many times in a row it does (the server gives up on a part after 25 s). */
export const PENDING_REREADS = 60;

const pendingAnswers = new WeakSet<object>();

/** Notes that the API sent a part of an answer still being read. */
export function markPending(answer: unknown, header: unknown): void {
  if (answer === null || typeof answer !== "object" || String(header ?? "") !== "1") return;
  pendingAnswers.add(answer);
  if (Array.isArray(answer)) return;
  for (const part of Object.values(answer)) {
    if (part !== null && typeof part === "object") pendingAnswers.add(part);
  }
}

/** Whether an answer, or any answer a page combines, is still being read. */
export function isPending(value: unknown): boolean {
  if (value === null || typeof value !== "object") return false;
  if (pendingAnswers.has(value)) return true;
  for (const part of Array.isArray(value) ? value : Object.values(value)) {
    if (part !== null && typeof part === "object" && pendingAnswers.has(part)) return true;
  }
  return false;
}

