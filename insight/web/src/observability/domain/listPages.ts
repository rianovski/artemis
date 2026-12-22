/** Which part of the range a newest-first list page covers (ListPage in the API). */
export interface ListPageInfo { range_start?: string; from?: string; older?: boolean }

/** The first page and the older ones in order, each item once. */
export function mergePages<T>(pages: ReadonlyArray<readonly T[]>, key: (item: T) => string): T[] {
  const seen = new Set<string>();
  const out: T[] = [];
  for (const page of pages) for (const item of page) {
    const k = key(item);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(item);
  }
  return out;
}

const DAY = 86400_000;

/** A time short enough for one line: the clock alone within a day of the range's start. */
export function pageTime(at: string, rangeStart?: string, now = Date.now()): string {
  const t = new Date(at);
  const span = now - (rangeStart ? Date.parse(rangeStart) : now);
  return span > DAY
    ? t.toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" })
    : t.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

/** How far back the loaded pages reach, said plainly. */
export function coverageText(last: ListPageInfo | null | undefined, now = Date.now()): string {
  if (!last) return "";
  if (!last.older || !last.from) return "Covers the whole range.";
  return `Covers back to ${pageTime(last.from, last.range_start, now)}; older entries remain.`;
}

/** How a trace or span list was read (TraceSample in the API). */
export interface TraceSampleInfo { sampled?: boolean; round?: number; slices?: number; finer?: boolean; /** Parts that could not be read. */ failed?: number }

/** What a trace or span list holds, said plainly. */
export function sampleText(last: TraceSampleInfo | null | undefined): string {
  if (!last) return "";
  if (last.failed) return `${last.failed} of ${last.slices ?? 20} parts of the range could not be read; they are asked for again shortly.`;
  if (!last.sampled) return "Every match in the range.";
  return `A sample spread over the whole range: up to 10 from each of ${last.slices ?? 20} equal parts.${last.finer ? "" : " Narrow the range to see every match."}`;
}
