import { useEffect, useMemo, useRef, useState } from "react";
import { isPending } from "../domain/staleAge.ts";
import { coverageText, mergePages, sampleText, type ListPageInfo, type TraceSampleInfo } from "../domain/listPages.ts";

export interface OlderPages<T> {
  /** The first page and every older page loaded, newest first, each item once. */
  rows: T[];
  /** The coverage line and the Load older button, for the list's footer. */
  footer: JSX.Element | null;
  /** Older pages are open: the first page is held as it was, not refreshed. */
  holding: boolean;
}

export interface MoreOptions<T, P> {
  /** What a page holds, and what names an item (both stable). */
  items: (page: P) => readonly T[];
  key: (item: T) => string;
  /** What asks for the next page after `page`, or null when there is none. */
  next: (page: P) => string | null;
  load: (next: string) => Promise<P>;
  /** The footer's line about what the pages loaded so far hold. */
  describe: (last: P) => string;
  label?: string;
  /** When later pages fall between earlier ones, the time that orders them newest first. */
  at?: (item: T) => string;
}

/**
 * A list that continues past its first page: the first page comes from the
 * view, the next from `load(next(last))` (an older part of the range, or a
 * denser sample of it). A change of `reset` (search, range, filter) drops the
 * pages loaded after the first. While they are open the first page is held as
 * it was, so a live refresh cannot open a gap between it and them; Back to
 * newest lets it refresh again.
 */
export function useMorePages<T, P>(first: P | null, o: MoreOptions<T, P>, reset: unknown): OlderPages<T> {
  const { items, key, next, load, describe, label = "Load older", at } = o;
  const [held, setHeld] = useState<P | null>(null);
  const [older, setOlder] = useState<P[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const generation = useRef(0);
  const drop = () => { generation.current++; setHeld(null); setOlder([]); setBusy(false); setError(""); };
  useEffect(drop, [reset]);
  const head = held ?? first;
  const last = older.length ? older[older.length - 1] : head;
  const rows = useMemo(() => {
    if (!head) return [];
    const merged = mergePages([items(head), ...older.map(items)], key);
    return at && older.length ? merged.sort((a, b) => Date.parse(at(b)) - Date.parse(at(a))) : merged;
  }, [head, older, items, key, at]);
  const cursor = last ? next(last) : null;
  const loadOlder = async () => {
    if (!cursor || busy) return;
    const run = generation.current;
    if (!held && first) setHeld(first);
    setBusy(true);
    setError("");
    try {
      const page = await load(cursor);
      if (run === generation.current) setOlder((pages) => [...pages, page]);
    } catch (e) {
      if (run === generation.current) setError(e instanceof Error ? e.message : "More entries could not be loaded");
    } finally {
      if (run === generation.current) setBusy(false);
    }
  };
  const footer = !head ? null : <div className="obs-older" role="status">
    {last && <span className="muted">{describe(last)}</span>}
    {cursor && <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => void loadOlder()}>{busy ? "Loading…" : label}</button>}
    {held && <button type="button" className="obs-link" onClick={drop} title="Live refresh is held while older pages are open">Back to newest</button>}
    {error && <small className="notice error">{error}</small>}
  </div>;
  return { rows, footer, holding: Boolean(held) };
}

/** Logs: each page continues back from the last one's oldest line. */
export function logPages<T, P extends ListPageInfo>(items: (page: P) => readonly T[], key: (item: T) => string, load: (before: string) => Promise<P>): MoreOptions<T, P> {
  return { items, key, load, next: (p) => (p.older && p.from ? p.from : null), describe: (p) => coverageText(p) };
}

const STILL_READING = "Reading the rest of the range…";

/** Traces and spans: each page is a denser sample spread over the range. The first comes in parts, and offers no more until it is whole. */
export function samplePages<T extends { start: string }, P extends TraceSampleInfo>(items: (page: P) => readonly T[], key: (item: T) => string, load: (round: number) => Promise<P>): MoreOptions<T, P> {
  return { items, key, load: (n) => load(Number(n)), next: (p) => (p.finer && !isPending(p) ? String((p.round ?? 0) + 1) : null), describe: (p) => (isPending(p) ? STILL_READING : sampleText(p)), label: "Load more", at: startOf };
}

const startOf = (item: { start: string }) => item.start;
