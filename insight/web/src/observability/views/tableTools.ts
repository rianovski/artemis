// Every table on the Observability pages sorts by a click on its heading and,
// once it has a few rows, filters by what is typed above it. Tables that sort
// themselves (a heading with aria-sort) keep their own sorting; a table marked
// data-table-tools="off" is left alone. The rows stay React's: this only moves
// and hides them, and re-applies after every render. On a phone, a table too wide
// for the screen turns into cards; data-phone="scroll" keeps it a table.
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

/**
 * Numbers start biggest first, as people look for the worst; text starts A–Z.
 * A column is numeric when most of its filled cells read as numbers, so a first
 * row of "not burning" does not make a time column sort as text.
 */
function firstDirection(table: HTMLTableElement, col: number): 1 | -1 {
  const values = bodyRows(table).map((r) => cellNumber(text(r.cells[col]))).filter((v) => v !== undefined);
  const numeric = values.filter((v) => typeof v === "number").length;
  return numeric > 0 && numeric >= values.length / 2 ? -1 : 1;
}

const cards = new WeakSet<HTMLTableElement>();

/** On a phone, a table that does not fit shows each row as a card of labelled values (obs-phone-cards). */
function phoneCards(table: HTMLTableElement, head: HTMLTableRowElement) {
  if (!cards.has(table)) {
    const wrap = table.closest<HTMLElement>(".table-wrap");
    if (!wrap || table.dataset.phone === "scroll" || table.classList.contains("obs-phone-cards") || !window.matchMedia("(max-width: 640px)").matches) return;
    if (table.tHead?.rows.length !== 1 || head.cells.length < 3 || [...head.cells].some((c) => c.colSpan > 1) || table.querySelector("table") || table.parentElement?.closest("table")) return;
    if (wrap.scrollWidth <= wrap.clientWidth + 4) return;
    cards.add(table);
  }
  // Classes and labels are set again every time: React may have made the rows, or the class name, anew.
  table.classList.add("obs-phone-cards", "is-auto");
  table.closest(".table-wrap")?.classList.add("obs-phone-cards-wrap");
  const labels = [...head.cells].map((c) => (c.textContent ?? "").replace(/[▲▼↑↓↕]/g, "").trim());
  // A leading "#" column only counts the rows: the next cell is the card's title.
  table.classList.toggle("is-numbered", labels[0] === "#");
  for (const row of bodyRows(table)) {
    if (row.cells.length !== labels.length) continue;
    // The first cell is the card's title and needs no label.
    [...row.cells].forEach((cell, i) => { if (i > 0 && labels[i] && cell.dataset.label === undefined) cell.dataset.label = labels[i]; });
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
        const firstDir = firstDirection(table, i);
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
  // A table its page marks (data-own-filter, on it or around it) has its own search too; on a phone it still gets the sort list.
  // Beside an explorer's query bar a second box would only search the page of rows on screen.
  const ownFilter = table.closest("[data-own-filter]") !== null || table.closest(".obs-explorer-main")?.querySelector(".obs-querybar") != null;
  if (!ownList && !(ownFilter && !window.matchMedia("(max-width: 640px)").matches) && rows.length >= FILTER_FROM_ROWS && !table.querySelector(":scope > caption")) {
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
    if (ownFilter) bar.append(count); else bar.append(box, count);
    // Cards have no headings to click: a list of the columns sorts them instead.
    if ([...head.cells].some((c) => c.classList.contains("obs-th-auto"))) {
      const sort = document.createElement("select");
      sort.className = "obs-table-sort";
      sort.setAttribute("aria-label", "Sort the rows");
      sort.append(new Option("Sort by…", "-1"), ...[...head.cells].flatMap((c, i) => (c.classList.contains("obs-th-auto") ? [new Option((c.textContent ?? "").replace(/[▲▼↑↓↕]/g, "").trim(), String(i))] : [])));
      sort.addEventListener("change", () => {
        const i = Number(sort.value);
        s.col = i;
        s.dir = i < 0 ? 0 : firstDirection(table, i);
        refresh();
      });
      bar.append(sort);
    }
    caption.append(bar);
    table.insertBefore(caption, table.firstChild);
  }
  phoneCards(table, head);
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
