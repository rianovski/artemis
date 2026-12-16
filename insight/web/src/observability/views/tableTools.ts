// Every table on the Observability pages sorts by a click on its heading and,
// once it has a few rows, filters by what is typed above it. Tables that sort
// themselves (a heading with aria-sort) keep their own sorting; a table marked
// data-table-tools="off" is left alone. The rows stay React's: this only moves
// and hides them, and re-applies after every render.
import { useEffect, useRef, type RefObject } from "react";
import { cellNumber, compareCells, parseFilter, rowMatches } from "../domain/tableTools.ts";

const FILTER_FROM_ROWS = 8;

interface TableState { col: number; dir: 0 | 1 | -1; query: string }

const states = new WeakMap<HTMLTableElement, TableState>();
const text = (cell: Element | undefined) => (cell instanceof HTMLElement ? cell.dataset.sort ?? cell.innerText ?? cell.textContent ?? "" : "");

function headingRow(table: HTMLTableElement): HTMLTableRowElement | null {
  const rows = table.tHead?.rows;
  return rows && rows.length ? rows[rows.length - 1] : null;
}

function bodyRows(table: HTMLTableElement): HTMLTableRowElement[] {
  return table.tBodies.length === 1 ? [...table.tBodies[0].rows] : [];
}

/** Rows that line up one cell per heading; a table with spans or detail rows does not sort. */
function sortable(table: HTMLTableElement, head: HTMLTableRowElement, rows: HTMLTableRowElement[]): boolean {
  if (rows.length < 2 || [...head.cells].some((c) => (c.hasAttribute("aria-sort") && !c.classList.contains("obs-th-auto")) || c.querySelector(".obs-th-sort"))) return false;
  return rows.every((r) => r.cells.length === head.cells.length && ![...r.cells].some((c) => c.colSpan > 1 || c.rowSpan > 1));
}

function apply(table: HTMLTableElement, state: TableState) {
  const head = headingRow(table);
  const body = table.tBodies[0];
  if (!head || !body) return;
  const rows = bodyRows(table);
  for (const [i, th] of [...head.cells].entries()) {
    if (th.classList.contains("obs-th-auto")) th.setAttribute("aria-sort", i === state.col && state.dir ? (state.dir > 0 ? "ascending" : "descending") : "none");
  }
  // Sorting: keep where React put each row the first time we move it, to put it back.
  let order = rows;
  if (state.dir && state.col >= 0) {
    rows.forEach((r, i) => { if (r.dataset.ord === undefined) r.dataset.ord = String(i); });
    order = [...rows].sort((a, b) => compareCells(text(a.cells[state.col]), text(b.cells[state.col]), state.dir as 1 | -1));
  } else if (rows.some((r) => r.dataset.ord !== undefined)) {
    order = [...rows].sort((a, b) => Number(a.dataset.ord ?? 1e9) - Number(b.dataset.ord ?? 1e9));
    rows.forEach((r) => delete r.dataset.ord);
  }
  if (order.some((r, i) => r !== rows[i])) for (const r of order) body.appendChild(r);
  // Filtering.
  const terms = parseFilter(state.query);
  const headings = [...head.cells].map((c) => c.textContent ?? "");
  let shown = 0;
  for (const r of rows) {
    const hide = terms.length > 0 && !rowMatches([...r.cells].map((c) => text(c)), headings, terms);
    if (r.hidden !== hide) r.hidden = hide;
    if (!hide) shown++;
  }
  const count = table.querySelector<HTMLElement>(":scope > caption .obs-table-count");
  if (count) {
    count.textContent = terms.length ? `${shown.toLocaleString("en-GB")} of ${rows.length.toLocaleString("en-GB")}` : `${rows.length.toLocaleString("en-GB")} rows`;
    count.classList.toggle("is-narrowed", terms.length > 0);
  }
}

function enhance(table: HTMLTableElement, refresh: () => void) {
  if (table.dataset.tableTools === "off" || table.closest("[data-table-tools='off']")) return;
  const head = headingRow(table);
  if (!head) return;
  const rows = bodyRows(table);
  let state = states.get(table);
  if (!state) { state = { col: -1, dir: 0, query: "" }; states.set(table, state); }
  const s = state;
  if (sortable(table, head, rows)) {
    for (const [i, th] of [...head.cells].entries()) {
      if (th.classList.contains("obs-th-auto") || !(th.textContent ?? "").trim() || th.querySelector("button, input, a")) continue;
      th.classList.add("obs-th-auto");
      th.tabIndex = 0;
      th.title = "Sort by this column";
      const arrow = document.createElement("span");
      arrow.className = "obs-th-auto-arrow";
      arrow.setAttribute("aria-hidden", "true");
      // A right-aligned (numeric) heading keeps its text on the column's edge, over the numbers.
      if (th.classList.contains("num")) { arrow.classList.add("is-lead"); th.prepend(arrow); } else th.appendChild(arrow);
      const toggle = () => {
        // Numbers start biggest first, as people look for the worst; text starts A–Z.
        // A column is numeric when most of its filled cells read as numbers, so a
        // first row of "not burning" does not make a time column sort as text.
        const values = bodyRows(table).map((r) => cellNumber(text(r.cells[i]))).filter((v) => v !== undefined);
        const numeric = values.filter((v) => typeof v === "number").length;
        const firstDir: 1 | -1 = numeric > 0 && numeric >= values.length / 2 ? -1 : 1;
        if (s.col !== i) { s.col = i; s.dir = firstDir; }
        else if (s.dir === firstDir) s.dir = (-firstDir) as 1 | -1;
        else { s.col = -1; s.dir = 0; }
        refresh();
      };
      th.addEventListener("click", toggle);
      th.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); toggle(); } });
    }
  }
  // A table that sorts itself was built as a list with its own search above it.
  const ownList = [...head.cells].some((c) => (c.hasAttribute("aria-sort") && !c.classList.contains("obs-th-auto")) || c.querySelector(".obs-th-sort"));
  if (!ownList && rows.length >= FILTER_FROM_ROWS && !table.querySelector(":scope > caption")) {
    const caption = document.createElement("caption");
    caption.className = "obs-table-tools";
    const bar = document.createElement("div");
    bar.className = "obs-table-bar";
    const box = document.createElement("label");
    box.className = "obs-table-search";
    box.title = "Words match anywhere in a row. column:value looks in one column; -word hides rows that have it.";
    box.innerHTML = '<svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="m10.4 10.4 3.1 3.1" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>';
    const input = document.createElement("input");
    input.type = "text";
    input.className = "obs-table-filter";
    input.placeholder = "Filter rows";
    input.spellcheck = false;
    input.autocomplete = "off";
    input.setAttribute("aria-label", "Filter the rows of this table");
    input.value = s.query;
    const clear = document.createElement("button");
    clear.type = "button";
    clear.className = "obs-table-clear";
    clear.setAttribute("aria-label", "Clear the filter");
    clear.textContent = "×";
    clear.hidden = !s.query;
    const set = (q: string) => { s.query = q; input.value = q; clear.hidden = !q; refresh(); };
    input.addEventListener("input", () => set(input.value));
    input.addEventListener("keydown", (e) => { if (e.key === "Escape" && input.value) { e.preventDefault(); set(""); } });
    clear.addEventListener("click", () => { set(""); input.focus(); });
    box.append(input, clear);
    const count = document.createElement("span");
    count.className = "obs-table-count";
    count.setAttribute("aria-live", "polite");
    bar.append(box, count);
    caption.append(bar);
    table.insertBefore(caption, table.firstChild);
  }
  apply(table, s);
}

/**
 * Gives every table under root sortable headings and a row filter, kept up
 * across renders. The page may render its root later than its first render
 * (while the workspace loads), so this checks after every render and attaches
 * once the element is there, or again when it changes.
 */
export function useTableTools(root: RefObject<HTMLElement | null>): void {
  const attached = useRef<{ el: HTMLElement; stop: () => void } | null>(null);
  useEffect(() => {
    const el = root.current;
    if (attached.current?.el === el) return;
    attached.current?.stop();
    attached.current = el && typeof MutationObserver !== "undefined" ? { el, stop: watch(el) } : null;
  });
  useEffect(() => () => { attached.current?.stop(); attached.current = null; }, []);
}

function watch(el: HTMLElement): () => void {
  let frame = 0;
  const scan = () => {
    frame = 0;
    observer.disconnect();
    try {
      for (const table of el.querySelectorAll("table")) {
        // One odd table must not take the tools off every other one.
        try { enhance(table, scan); } catch (e) { console.warn("table tools skipped a table", e); }
      }
    } finally {
      observer.observe(el, { childList: true, subtree: true, characterData: true });
    }
  };
  const observer = new MutationObserver(() => { if (!frame) frame = requestAnimationFrame(scan); });
  scan();
  return () => { observer.disconnect(); if (frame) cancelAnimationFrame(frame); };
}
