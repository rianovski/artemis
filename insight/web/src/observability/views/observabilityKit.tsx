import { createContext, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { createPortal } from "react-dom";
import { Icon } from "../components/Icon.tsx";
import {
  RANGE_PRESETS, absoluteRange, applySuggestion, clampBounds, formatQuery, fromLocalInput, isAbsolute, parseQuery, rangeBounds, rangeLabel,
  selected as selectedValues, shiftRange, suggestions, toLocalInput, toggleTerm, type ParsedQuery,
} from "../domain/observabilityQuery.ts";

// Observability phase 10.0: the controls every Datadog page shares. A time
// picker, a search bar with key:value syntax, facets with counts, a side
// panel for any entity, and the ⌘K search.

// --- Time ---

/** The page's range; charts read it to zoom by dragging. */
export const ObsTimeContext = createContext<{ range: string; setRange: (range: string) => void } | null>(null);

export function useObsTime() {
  return useContext(ObsTimeContext);
}

export function TimePicker({ value, onChange, lastPreset, liveToggle = true }: { value: string; onChange: (range: string) => void; lastPreset: string; liveToggle?: boolean }) {
  const [open, setOpen] = useState(false);
  const bounds = rangeBounds(value) ?? rangeBounds("1h")!;
  const [from, setFrom] = useState(toLocalInput(bounds.from));
  const [to, setTo] = useState(toLocalInput(bounds.to));
  const [error, setError] = useState("");
  const box = useRef<HTMLDivElement>(null);
  const id = useId();
  useEffect(() => {
    if (!open) return;
    const b = rangeBounds(value);
    if (b) { setFrom(toLocalInput(b.from)); setTo(toLocalInput(b.to)); }
    setError("");
    const away = (event: MouseEvent) => { if (box.current && !box.current.contains(event.target as Node)) setOpen(false); };
    const esc = (event: KeyboardEvent) => { if (event.key === "Escape") setOpen(false); };
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => { document.removeEventListener("mousedown", away); document.removeEventListener("keydown", esc); };
  }, [open, value]);
  const live = !isAbsolute(value);
  const apply = () => {
    const start = fromLocalInput(from), end = fromLocalInput(to);
    const clamped = start !== null && end !== null && end > start ? clampBounds({ from: start, to: end }) : null;
    if (!clamped) { setError("A range must be 1 minute to 30 days long, within the past 30 days and not in the future."); return; }
    onChange(absoluteRange(clamped.from, clamped.to));
    setOpen(false);
  };
  const shift = (direction: -1 | 1) => { const next = shiftRange(value, direction); if (next) onChange(next); };
  return <div className="obs-time" ref={box}>
    <button type="button" className="btn btn-secondary obs-time-step" onClick={() => shift(-1)} aria-label="Previous range" title="Go back by this range">‹</button>
    <button type="button" className="btn btn-secondary obs-time-value" aria-expanded={open} aria-controls={`${id}-menu`} onClick={() => setOpen((v) => !v)}>
      {liveToggle && <span className={`obs-time-dot${live ? " is-live" : ""}`} aria-hidden="true" />}{rangeLabel(value)}
    </button>
    <button type="button" className="btn btn-secondary obs-time-step" onClick={() => shift(1)} disabled={live || shiftRange(value, 1) === null} aria-label="Next range" title="Go forward by this range">›</button>
    {liveToggle && <button type="button" className="btn btn-secondary" aria-pressed={live} onClick={() => {
      if (live) { const b = rangeBounds(value); if (b) onChange(absoluteRange(b.from, b.to)); } else onChange(lastPreset);
    }} title={live ? "Freeze this range (stop following the current time)" : "Follow the current time again"}>{live ? "Pause" : "Live"}</button>}
    {open && <div id={`${id}-menu`} className="obs-time-menu" role="dialog" aria-label="Choose a time range">
      <ul>{RANGE_PRESETS.map((p) => <li key={p.key}><button type="button" aria-pressed={value === p.key} onClick={() => { onChange(p.key); setOpen(false); }}>{p.label}</button></li>)}</ul>
      <form className="obs-time-custom" onSubmit={(e) => { e.preventDefault(); apply(); }}>
        <strong>Custom range</strong>
        <label><span>From</span><input type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} required /></label>
        <label><span>To</span><input type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} required /></label>
        {error && <small className="obs-time-error" role="alert">{error}</small>}
        <button type="submit" className="btn btn-primary">Apply</button>
        <small className="muted">Tip: drag on a graph to zoom into a range.</small>
      </form>
    </div>}
  </div>;
}

// --- Search bar ---

/** Datadog-style search: key:value terms, -key:value to exclude, free text. */
export function QueryBar({ value, onSubmit, facets, placeholder }: { value: string; onSubmit: (query: string) => void; facets: Record<string, string[]>; placeholder?: string }) {
  const [draft, setDraft] = useState(value);
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const id = useId();
  useEffect(() => setDraft(value), [value]);
  const options = useMemo(() => suggestions(draft, facets), [draft, facets]);
  const pick = (insert: string) => { setDraft(applySuggestion(draft, insert)); setActive(0); };
  return <form className="obs-querybar" role="search" onSubmit={(e) => { e.preventDefault(); setOpen(false); onSubmit(formatQuery(parseQuery(draft))); }}>
    <span className="obs-querybar-icon" aria-hidden="true">⌕</span>
    <input role="combobox" aria-label="Search" aria-expanded={open && options.length > 0} aria-controls={`${id}-options`} aria-autocomplete="list" autoComplete="off" spellCheck={false}
      value={draft} placeholder={placeholder ?? "Search, e.g. service:orders status:error -env:dev timeout"}
      onFocus={() => setOpen(true)} onBlur={() => window.setTimeout(() => setOpen(false), 150)}
      onChange={(e) => { setDraft(e.target.value); setOpen(true); setActive(0); }}
      onKeyDown={(e) => {
        if (!open || !options.length) return;
        if (e.key === "ArrowDown") { e.preventDefault(); setActive((i) => Math.min(i + 1, options.length - 1)); }
        else if (e.key === "ArrowUp") { e.preventDefault(); setActive((i) => Math.max(i - 1, 0)); }
        else if (e.key === "Tab") { e.preventDefault(); pick(options[active].insert); }
        else if (e.key === "Escape") setOpen(false);
      }} />
    {draft && <button type="button" className="obs-querybar-clear" aria-label="Clear search" onClick={() => { setDraft(""); onSubmit(""); }}>×</button>}
    <button type="submit" className="btn btn-primary">Search</button>
    {open && options.length > 0 && <ul id={`${id}-options`} role="listbox" className="obs-querybar-options">
      {options.map((o, i) => <li key={o.insert} role="option" aria-selected={i === active} className={i === active ? "is-active" : ""}
        onMouseDown={(e) => { e.preventDefault(); pick(o.insert); }} onMouseEnter={() => setActive(i)}>
        <code>{o.label}</code><span className="muted">{o.kind === "key" ? "attribute" : "value"}</span>
      </li>)}
      <li className="obs-querybar-hint muted" aria-hidden="true">Tab to pick · Enter to search</li>
    </ul>}
  </form>;
}

// --- Facets ---

/** A facet; labels optionally names values for display while search keeps the raw value. */
export interface Facet {
  key: string; label: string; values: Array<{ value: string; count: number }>; labels?: Record<string, string>;
  /** A small mark before each value, such as a service's language. */
  mark?: (value: string) => ReactNode;
}

/** Facet list with counts; a click adds or removes key:value in the search. */
const FACETS_HIDDEN = "obs.facets.hidden";

function readFacetsHidden(): boolean {
  let saved: string | null = null;
  try { saved = localStorage.getItem(FACETS_HIDDEN); } catch { /* a convenience only */ }
  if (saved !== null) return saved === "1";
  // On a phone the open panel sits above the results and pushes them off the
  // screen: it starts folded there until the viewer opens it.
  try { return window.matchMedia("(max-width: 899px)").matches; } catch { return false; }
}

export function FacetPanel({ facets, query, onChange, children, loading = false }: { facets: Facet[]; query: ParsedQuery; onChange: (next: ParsedQuery) => void; children?: ReactNode; loading?: boolean }) {
  const [closed, setClosed] = useState<Record<string, boolean>>({});
  const [filter, setFilter] = useState<Record<string, string>>({});
  // Hidden or shown for every explorer at once, like a layout preference.
  const [hidden, setHidden] = useState(readFacetsHidden);
  const toggle = () => {
    setHidden(!hidden);
    try { localStorage.setItem(FACETS_HIDDEN, hidden ? "0" : "1"); } catch { /* a convenience only */ }
  };
  const active = query.terms.length;
  if (hidden) return <aside className="obs-facets is-hidden" aria-label="Facet">
    <button type="button" className="obs-facets-toggle" onClick={toggle} title="Show facets" aria-label={`Show facets${active ? `, ${active} in use` : ""}`} aria-expanded={false}>
      <span aria-hidden="true">»</span><span className="obs-facets-rail">Facets</span>{active > 0 && <span className="obs-facet-count">{active}</span>}
    </button>
  </aside>;
  return <aside className="obs-facets" aria-label="Facet" aria-busy={loading && !facets.length || undefined}>
    <button type="button" className="obs-facets-toggle is-open" onClick={toggle} title="Hide facets" aria-expanded={true}><span aria-hidden="true">«</span> Hide facets</button>
    {children}
    {loading && !facets.length && <Skeleton lines={10} label="Loading filters" />}
    {facets.map((facet) => {
      const chosen = selectedValues(query, facet.key);
      const needle = (filter[facet.key] ?? "").toLowerCase();
      // Spans without the attribute say nothing about it: listed last, and not the scale the others' bars are drawn to.
      const values = facet.values.filter((v) => !needle || v.value.toLowerCase().includes(needle)).sort((a, b) => Number(a.value === "") - Number(b.value === ""));
      const max = Math.max(1, ...facet.values.filter((v) => v.value !== "").map((v) => v.count));
      return <section key={facet.key} className="obs-facet">
        <button type="button" className="obs-facet-head" aria-expanded={!closed[facet.key]} onClick={() => setClosed({ ...closed, [facet.key]: !closed[facet.key] })}>
          <span>{facet.label}</span>{chosen.length > 0 && <span className="obs-facet-count">{chosen.length}</span>}
        </button>
        {!closed[facet.key] && <>
          {facet.values.length > 8 && <input className="obs-facet-filter" type="search" aria-label={`Filter ${facet.label}`} placeholder={`Filter ${facet.label.toLowerCase()}`}
            value={filter[facet.key] ?? ""} onChange={(e) => setFilter({ ...filter, [facet.key]: e.target.value })} />}
          {!values.length ? <p className="muted obs-facet-empty">No values.</p> : <ul>{values.slice(0, 50).map((v) => {
            const on = chosen.includes(v.value);
            return <li key={v.value}>
              <label title={v.value}><input type="checkbox" checked={on} onChange={() => onChange(toggleTerm(query, facet.key, v.value))} />
                <span className={`obs-facet-name${v.value === "" ? " muted" : ""}`}>{facet.mark?.(v.value)}{facet.labels?.[v.value] ?? (v.value || "not set")}</span>
                <span className="obs-facet-bar" aria-hidden="true">{v.value !== "" && <span style={{ width: `${Math.min(1, v.count / max) * 100}%` }} />}</span>
                <span className="obs-facet-num">{v.count.toLocaleString("en-GB")}</span></label>
              <button type="button" className="obs-facet-only" aria-label={`Only ${facet.label}: ${v.value}`} title={`Show only ${v.value}`} onClick={() => onChange({ ...query, terms: [...query.terms.filter((t) => t.key !== facet.key), { key: facet.key, value: v.value, negate: false }] })}>only</button>
            </li>;
          })}</ul>}
        </>}
      </section>;
    })}
  </aside>;
}

// --- Side panel ---

/**
 * A panel over the right of the page, as Datadog opens a trace, log or host:
 * the list stays behind it. Esc or the close button returns focus to where
 * it was opened from.
 */
/** Moving through the list a panel was opened from: ↑ / ↓ (or k / j) step to the previous and next row. */
export interface PanelSteps { onPrev?: () => void; onNext?: () => void; position?: string }

// The row a pointer last pressed: a clickable table row is not focusable, so
// when a panel opened from one closes, focus went to the page title and a
// keyboard user lost their place in the list.
let lastPressedRow: HTMLElement | null = null;
if (typeof document !== "undefined") {
  document.addEventListener("pointerdown", (event) => {
    lastPressedRow = (event.target as HTMLElement | null)?.closest?.<HTMLElement>(".obs-row-open, tr[class*='obs-row'], tr[tabindex]") ?? null;
  }, true);
}

/**
 * Where focus goes back to: the element itself, or when a live refresh replaced
 * it, the row with the same data-row-id, else the row now at its place in the
 * same table body (Traces once sent focus to the page title).
 */
function returnPoint(el: HTMLElement | null): () => HTMLElement | null {
  if (!el) return () => null;
  const id = el.getAttribute("data-row-id");
  const body = el.closest("tbody");
  const index = el instanceof HTMLTableRowElement ? el.sectionRowIndex : -1;
  return () => {
    if (el.isConnected) return el;
    if (id) {
      const same = document.querySelector<HTMLElement>(`[data-row-id="${CSS.escape(id)}"]`);
      if (same) return same;
    }
    if (body?.isConnected && index >= 0) return (body.rows[Math.min(index, body.rows.length - 1)] as HTMLElement | undefined) ?? null;
    return null;
  };
}

export function SidePanel({ label, onClose, header, actions, children, wide = true, xwide = false, steps }: { label: string; onClose: () => void; header: ReactNode; actions?: ReactNode; children: ReactNode; wide?: boolean; xwide?: boolean; steps?: PanelSteps }) {
  const panel = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  const step = useRef(steps);
  step.current = steps;
  useEffect(() => {
    const active = document.activeElement as HTMLElement | null;
    const findReturn = returnPoint(active && active !== document.body ? active : lastPressedRow);
    panel.current?.focus();
    const keys = (event: KeyboardEvent) => {
      // Only the topmost panel answers: a trace opened from a session closes
      // back to that session.
      const layers = document.querySelectorAll(".obs-sidepanel-layer");
      if (document.querySelector("[role=dialog][aria-modal=true]:not(.obs-sidepanel)") || !layers[layers.length - 1]?.contains(panel.current)) return;
      if (event.key === "Escape") { event.preventDefault(); close.current(); return; }
      const target = event.target as HTMLElement | null;
      if (event.metaKey || event.ctrlKey || event.altKey || target?.closest("input, textarea, select, [contenteditable=true]")) return;
      const move = event.key === "ArrowUp" || event.key === "k" ? step.current?.onPrev : event.key === "ArrowDown" || event.key === "j" ? step.current?.onNext : undefined;
      if (move) { event.preventDefault(); move(); }
    };
    document.addEventListener("keydown", keys);
    return () => {
      document.removeEventListener("keydown", keys);
      // The element that opened the panel may be gone (a refreshed row): land on the page title, never on the skip link.
      const returnTo = findReturn();
      if (returnTo && returnTo !== document.body && returnTo.isConnected) {
        if (returnTo.tabIndex < 0 && !returnTo.hasAttribute("tabindex")) returnTo.setAttribute("tabindex", "-1");
        returnTo.focus?.({ preventScroll: true });
      }
      else document.getElementById("observability-title")?.focus({ preventScroll: true });
    };
  }, []);
  return createPortal(<div className="obs-sidepanel-layer observability">
    <button type="button" className="obs-sidepanel-backdrop" aria-label="Close panel" tabIndex={-1} onClick={onClose} />
    <div ref={panel} className={`obs-sidepanel${wide ? " is-wide" : ""}${xwide ? " is-xwide" : ""}`} role="dialog" aria-modal="true" aria-label={label} tabIndex={-1}>
      <header className="obs-sidepanel-head">
        <div className="obs-sidepanel-title">{header}</div>
        <div className="obs-sidepanel-actions">{actions}
          {steps && (steps.onPrev || steps.onNext) && <span className="obs-panel-steps" role="group" aria-label="Move through the list">
            <button type="button" className="btn btn-secondary obs-icon-btn" onClick={steps.onPrev} disabled={!steps.onPrev} aria-label="Previous row" title="Previous row (↑)"><Icon name="chevron" className="is-up" /></button>
            {steps.position && <small className="muted">{steps.position}</small>}
            <button type="button" className="btn btn-secondary obs-icon-btn" onClick={steps.onNext} disabled={!steps.onNext} aria-label="Next row" title="Next row (↓)"><Icon name="chevron" className="is-down" /></button>
          </span>}
          <button type="button" className="btn btn-secondary obs-icon-btn" onClick={onClose} aria-label="Close" title="Close (Esc)"><Icon name="close" /></button></div>
      </header>
      <div className="obs-sidepanel-body aira-native observability">{children}</div>
    </div>
  </div>, document.body);
}

/** Datadog's tab strip: underlined, with optional counts. */
/**
 * Datadog's tab strip: underlined, with optional counts. It never wraps: past
 * `max` tabs the rest sit under "More" (the open one stays in the row), and on
 * phones the row scrolls sideways.
 */
/** issues: critical and warning issue counts per tab, in the issue colours (a category badge split over its views). */
export function Tabs<T extends string>({ value, onChange, tabs, label, max = 7, issues }: { value: T; onChange: (tab: NoInfer<T>) => void; tabs: ReadonlyArray<readonly [NoInfer<T>, string, number?]>; label: string; max?: number; issues?: ReadonlyMap<string, { count: number; tone: "bad" | "warn" }> }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const menuId = useId();
  useEffect(() => {
    if (!open) return;
    const away = (event: MouseEvent) => { if (box.current && !box.current.contains(event.target as Node)) setOpen(false); };
    const esc = (event: KeyboardEvent) => { if (event.key === "Escape") setOpen(false); };
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => { document.removeEventListener("mousedown", away); document.removeEventListener("keydown", esc); };
  }, [open]);
  // One underline slides from the tab that was open to the one chosen
  // (styles: .obs-tabs-ink); it is placed without moving the first time.
  const ink = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const row = box.current, mark = ink.current;
    if (!row || !mark) return;
    const place = () => {
      const active = row.querySelector<HTMLElement>(':scope > button[aria-selected="true"]');
      row.classList.toggle("has-ink", active !== null);
      if (!active) return;
      mark.style.width = `${active.offsetWidth}px`;
      mark.style.transform = `translateX(${active.offsetLeft}px)`;
    };
    place();
    const ready = requestAnimationFrame(() => { mark.dataset.ready = "1"; });
    const watch = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(place);
    watch?.observe(row);
    return () => { cancelAnimationFrame(ready); watch?.disconnect(); };
  }, [value, tabs]);
  const split = tabs.length > max;
  const first = split ? tabs.slice(0, max - 1) : tabs;
  const current = tabs.find(([id]) => id === value);
  // The open tab always shows in the row: when it lives under More it takes the last place.
  const shown = split && current && !first.includes(current) ? [...first.slice(0, -1), current] : first;
  const rest = split ? tabs.filter((t) => !shown.includes(t)) : [];
  const tab = ([id, text, count]: readonly [T, string, number?]) => <button key={id} type="button" role="tab" aria-selected={value === id} className={value === id ? "active" : ""} onClick={() => onChange(id)}>
    {text}{count !== undefined && <span className="obs-tab-count">{count}</span>}{issueCount(id)}
  </button>;
  function issueCount(id: T) {
    const badge = issues?.get(id);
    return badge ? <span className={`obs-tab-count is-${badge.tone}`} role="img" aria-label={`${badge.count} ${badge.count === 1 ? "issue" : "issues"}`}>{badge.count}</span> : null;
  }
  return <div className="obs-tabs" role="tablist" aria-label={label} ref={box}>
    <span className="obs-tabs-ink" ref={ink} aria-hidden="true" />
    {shown.map(tab)}
    {rest.length > 0 && <div className="obs-tabs-more">
      <button type="button" aria-haspopup="menu" aria-expanded={open} aria-controls={menuId} onClick={() => setOpen((v) => !v)}>More<Icon name="chevron" className="is-down" /></button>
      {open && <ul id={menuId} role="menu" className="obs-tabs-menu">
        {rest.map(([id, text, count]) => <li key={id} role="none"><button type="button" role="menuitem" onClick={() => { onChange(id); setOpen(false); }}>{text}{count !== undefined && <span className="obs-tab-count">{count}</span>}{issueCount(id)}</button></li>)}
      </ul>}
    </div>}
  </div>;
}

export type BadgeTone = "neutral" | "info" | "good" | "warn" | "bad";

/** The one status and kind label: a tone, soft (tinted) or outline. */
export function Badge({ tone = "neutral", variant = "soft", children, title }: { tone?: BadgeTone; variant?: "soft" | "outline"; children: ReactNode; title?: string }) {
  const cls = tone === "good" ? "is-ok" : tone === "neutral" ? "is-quiet" : `is-${tone}`;
  return <span className={`obs-chip ${cls}${variant === "outline" ? " is-outline" : ""}`} title={title}>{children}</span>;
}

/** A choice among a few options, each optionally with a count. */
export function Segmented<T extends string>({ value, onChange, options, label }: { value: T; onChange: (value: NoInfer<T>) => void; options: ReadonlyArray<readonly [NoInfer<T>, string, number?]>; label: string }) {
  return <div className="obs-segmented" role="group" aria-label={label}>
    {options.map(([id, text, count]) => <button key={id} type="button" aria-pressed={value === id} onClick={() => onChange(id)}>{text}{count !== undefined && <span className="obs-tab-count">{count}</span>}</button>)}
  </div>;
}

// --- ⌘K ---

export interface SearchItem { group: string; label: string; detail?: string; go: () => void }

/** Finds services, pods, hosts, dashboards, notebooks and views; ⌘K or Ctrl+K opens it. */
export function GlobalSearch({ load }: { load: (text: string) => Promise<SearchItem[]> }) {
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [items, setItems] = useState<SearchItem[]>([]);
  const [active, setActive] = useState(0);
  const [loading, setLoading] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") { event.preventDefault(); setOpen(true); }
    };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, []);
  useEffect(() => {
    if (!open) return;
    window.setTimeout(() => input.current?.focus(), 0);
    let alive = true;
    setLoading(true);
    load(text).then((found) => { if (alive) { setItems(found); setActive(0); } }).catch(() => { if (alive) setItems([]); }).finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [open, text, load]);
  const choose = (item: SearchItem | undefined) => { if (!item) return; setOpen(false); setText(""); item.go(); };
  return <>
    <button type="button" className="btn btn-secondary obs-search-open" onClick={() => setOpen(true)} title="Search Observability (⌘K / Ctrl+K)" aria-label="Search Observability">
      <Icon name="search" /> <span className="obs-search-label">Search</span> <kbd>⌘K</kbd>
    </button>
    {open && createPortal(<div className="obs-search-layer observability" onMouseDown={(e) => { if (e.target === e.currentTarget) setOpen(false); }}>
      <div className="obs-search" role="dialog" aria-modal="true" aria-label="Search Observability">
        <input ref={input} value={text} placeholder="Search services, endpoints, pods, hosts, dashboards, notebooks, trace ids…" aria-label="Search Observability"
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") setOpen(false);
            else if (e.key === "ArrowDown") { e.preventDefault(); setActive((i) => Math.min(i + 1, items.length - 1)); }
            else if (e.key === "ArrowUp") { e.preventDefault(); setActive((i) => Math.max(i - 1, 0)); }
            else if (e.key === "Enter") { e.preventDefault(); choose(items[active]); }
          }} />
        <ul role="listbox" aria-label="Results">
          {loading && !items.length && <li className="muted obs-search-note">Searching…</li>}
          {!loading && !items.length && <li className="muted obs-search-note">No matches.</li>}
          {items.map((item, i) => <li key={`${item.group}/${item.label}/${i}`} role="option" aria-selected={i === active} className={i === active ? "is-active" : ""}
            onMouseDown={(e) => { e.preventDefault(); choose(item); }} onMouseEnter={() => setActive(i)}>
            <span className="obs-search-group">{item.group}</span><strong>{item.label}</strong>{item.detail && <small className="muted">{item.detail}</small>}
          </li>)}
        </ul>
        <p className="muted obs-search-foot">↑↓ choose · Enter open · Esc close</p>
      </div>
    </div>, document.body)}
  </>;
}

/** How a number is counted, where data comes from: kept beside what it explains, shown on hover, focus or tap. */
export function InfoTip({ text, label = "How this is counted" }: { text: ReactNode; label?: string }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  return <span className={`obs-infotip${open ? " is-open" : ""}`} onMouseLeave={() => setOpen(false)}>
    <button type="button" className="obs-infotip-mark" aria-label={label} aria-describedby={id} aria-expanded={open} onClick={() => setOpen((v) => !v)} onBlur={() => setOpen(false)}>i</button>
    <span role="tooltip" id={id} className="obs-infotip-body">{text}</span>
  </span>;
}
