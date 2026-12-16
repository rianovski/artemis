import { useEffect, useState } from "react";

export const PAGE_SIZE = 25;

/**
 * One page of a long list and the pager for it. The list grows with the page
 * instead of scrolling in a box of its own. A change of `reset` (a new search,
 * filter or sort) goes back to the first page; a refresh of the same rows keeps it.
 */
export function usePaged<T>(rows: readonly T[], reset: unknown = null, size = PAGE_SIZE): { page: T[]; pager: JSX.Element | null } {
  const [index, setIndex] = useState(0);
  useEffect(() => setIndex(0), [reset]);
  const pages = Math.max(1, Math.ceil(rows.length / size));
  const at = Math.min(index, pages - 1);
  const page = rows.slice(at * size, at * size + size);
  if (rows.length <= size) return { page, pager: null };
  return { page, pager: <Pager index={at} pages={pages} size={size} total={rows.length} onPage={setIndex} /> };
}

function Pager({ index, pages, size, total, onPage }: { index: number; pages: number; size: number; total: number; onPage: (index: number) => void }) {
  const from = index * size + 1;
  const to = Math.min(total, from + size - 1);
  return <nav className="obs-pager" aria-label="Pages">
    <span className="muted">{from}–{to} of {total.toLocaleString("en-GB")}</span>
    <button type="button" className="btn btn-secondary" disabled={index === 0} onClick={() => onPage(index - 1)}>Previous</button>
    <span className="obs-pager-at" aria-live="polite">Page {index + 1} of {pages}</span>
    <button type="button" className="btn btn-secondary" disabled={index >= pages - 1} onClick={() => onPage(index + 1)}>Next</button>
  </nav>;
}

/**
 * `usePaged` as a component, for a list drawn after a view's early returns
 * (loading, error), where a hook cannot be called.
 */
export function Paged<T>({ rows, reset = null, size = PAGE_SIZE, children }: { rows: readonly T[]; reset?: unknown; size?: number; children: (page: T[], pager: JSX.Element | null) => JSX.Element }) {
  const { page, pager } = usePaged(rows, reset, size);
  return children(page, pager);
}
