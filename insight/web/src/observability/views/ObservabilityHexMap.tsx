import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";

// The Host Map and Container Map honeycomb: one tessellated grid per group,
// each hexagon coloured by a metric on a green-to-red ramp, with the name and
// value inside when there is room and a tooltip on hover or focus.

export interface HexCell {
  id: string;
  label: string;
  group: string;
  /** 0..1 on the colour ramp; null when the metric is unknown for this cell. */
  value: number | null;
  /** The value as the reader should see it ("42%", "3 restarts", "Pending"). */
  valueText: string;
  /** Other figures the tooltip lists under the value. */
  facts: Array<[string, string]>;
  onOpen: () => void;
}

// Ramp stops from the theme's palette: healthy, attention, busy, saturated.
const STOPS: Array<[number, string]> = [[0, "var(--green-500)"], [0.5, "var(--amber-400)"], [0.75, "var(--orange-500)"], [1, "var(--red-600)"]];

export function hexFill(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "var(--neutral-300)";
  const v = Math.max(0, Math.min(1, value));
  for (let i = 0; i < STOPS.length - 1; i++) {
    const [a, from] = STOPS[i], [b, to] = STOPS[i + 1];
    if (v <= b) return `color-mix(in oklab, ${to} ${Math.round(((v - a) / (b - a)) * 100)}%, ${from})`;
  }
  return STOPS[STOPS.length - 1][1];
}

/** The ramp's bands, for the distribution bars and the rail. */
const BANDS: Array<{ name: string; lo: number; hi: number }> = [
  { name: "Low", lo: 0, hi: 0.5 }, { name: "Moderate", lo: 0.5, hi: 0.75 }, { name: "High", lo: 0.75, hi: 0.9 }, { name: "Critical", lo: 0.9, hi: Infinity },
];
const bandOf = (v: number) => BANDS.findIndex((b) => v < b.hi);

function bandCounts(cells: HexCell[]) {
  const counts = BANDS.map(() => 0);
  let none = 0;
  for (const c of cells) if (c.value === null) none++; else counts[bandOf(c.value)]++;
  return { counts, none };
}

/** A thin stacked bar of how a group's cells spread over the bands. */
function SpreadBar({ cells }: { cells: HexCell[] }) {
  const { counts, none } = bandCounts(cells);
  return <span className="obs-hexspread" aria-hidden="true">
    {counts.map((n, i) => n > 0 && <i key={i} style={{ flexGrow: n, background: hexFill((BANDS[i].lo + Math.min(1, BANDS[i].hi)) / 2) }} />)}
    {none > 0 && <i style={{ flexGrow: none, background: hexFill(null) }} />}
  </span>;
}

/** Node and pod names differ at the end (vmss00000n, -7d9f4), so a long one keeps its tail. */
const tail = (label: string, room: number) => (label.length > room ? `…${label.slice(-(room - 1))}` : label);

/**
 * The part every name starts with, cut back to its last separator: AKS nodes are all
 * "aks-<pool>-<id>-vmss00000x", so the tiles say "vmss00000x" and the legend names the rest once.
 */
export function sharedPrefix(labels: string[]): string {
  if (labels.length < 2) return "";
  let prefix = labels[0];
  for (const l of labels) while (!l.startsWith(prefix)) prefix = prefix.slice(0, -1);
  const cut = Math.max(prefix.lastIndexOf("-"), prefix.lastIndexOf("_"), prefix.lastIndexOf("."));
  prefix = cut >= 0 ? prefix.slice(0, cut + 1) : "";
  return prefix.length >= 4 && labels.every((l) => l.length > prefix.length) ? prefix : "";
}

/** Hexagons fill the space: a handful of hosts get big tiles with their name inside, hundreds get small ones. */
function radiusFor(count: number, narrow: boolean) {
  const r = count <= 4 ? 72 : count <= 8 ? 60 : count <= 16 ? 46 : count <= 60 ? 30 : count <= 200 ? 21 : 15;
  return narrow ? Math.min(Math.max(r, 22), 52) : r;
}

/** Name and value sizes for a tile, and how many characters of the name fit across it. */
function labelFit(r: number) {
  const name = Math.max(10, Math.min(15, r / 4.4));
  const value = Math.max(13, Math.min(28, r / 2.6));
  // The text line sits near the middle, where the hexagon is √3·r wide; keep a margin and assume ~0.6em per character.
  return { name, value, chars: Math.max(4, Math.floor((Math.sqrt(3) * r * 0.84) / (name * 0.58))) };
}

const PAD = 12;

function hexPoints(x: number, y: number, r: number) {
  return Array.from({ length: 6 }, (_, i) => {
    const a = (Math.PI / 180) * (60 * i - 30);
    return `${(x + r * Math.cos(a)).toFixed(1)},${(y + r * Math.sin(a)).toFixed(1)}`;
  }).join(" ");
}

function HexGroup({ name, cells, r, room, single, scale, legend, prefix }: { name: string; cells: HexCell[]; r: number; room: number; single: boolean; scale: (v: number | null) => string; legend: string; prefix: string }) {
  const [hover, setHover] = useState<{ cell: HexCell; x: number; y: number } | null>(null);
  const tip = useRef<HTMLDivElement>(null);
  const [nudge, setNudge] = useState({ dx: 0, below: false });
  // Keep the tooltip inside the map: slide it sideways at the edges and drop
  // it under the hexagon when there is no room above.
  useLayoutEffect(() => {
    const el = tip.current;
    const wrap = el?.parentElement;
    if (!el || !wrap || !hover) return;
    const at = wrap.getBoundingClientRect();
    const bound = (el.closest(".obs-hexmap") ?? document.body).getBoundingClientRect();
    const view = (el.closest(".obs-content") ?? document.body).getBoundingClientRect();
    const half = el.offsetWidth / 2;
    const cx = at.left + hover.x;
    const dx = cx - half < bound.left + 4 ? bound.left + 4 - (cx - half) : cx + half > bound.right - 4 ? bound.right - 4 - (cx + half) : 0;
    const below = at.top + hover.y - r - 6 - el.offsetHeight < Math.max(view.top, 0) + 4;
    setNudge((n) => (n.dx === dx && n.below === below ? n : { dx, below }));
  }, [hover, r]);
  const w = Math.sqrt(3) * r;
  const across = Math.max(1, Math.floor((room - PAD * 2 - w / 2) / w));
  const cols = Math.min(cells.length, across);
  const rows = Math.ceil(cells.length / cols);
  const width = cols * w + (rows > 1 ? w / 2 : 0);
  const height = 2 * r + (rows - 1) * 1.5 * r;
  const gap = r >= 28 ? 2.5 : 1.5;
  const known = cells.map((c) => c.value).filter((v): v is number => v !== null);
  const worst = known.length ? Math.max(...known) : null;
  const avg = known.length ? known.reduce((a, b) => a + b, 0) / known.length : null;
  const labelled = r >= 34;
  const fit = labelFit(r);
  const key = (cell: HexCell) => (e: KeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") { e.preventDefault(); cell.onOpen(); }
  };
  return <section className={`obs-hexgroup${single ? " is-single" : ""}`} aria-label={name || "All"}>
    {!single && <header>
      <i style={{ background: hexFill(worst) }} aria-hidden="true" />
      <strong title={name}><span dir="ltr">{name || "(none)"}</span></strong>
      <small className="muted">{cells.length} · avg {scale(avg)} · max {scale(worst)}</small>
      <SpreadBar cells={cells} />
    </header>}
    <div className="obs-hexgrid-wrap">
      <svg className="obs-hexgrid" width={width} height={height} viewBox={`0 0 ${width} ${height}`} role="list" onMouseLeave={() => setHover(null)}>
        {cells.map((c, i) => {
          const row = Math.floor(i / cols), col = i % cols;
          const x = w / 2 + col * w + (row % 2 ? w / 2 : 0), y = r + row * 1.5 * r;
          const fill = hexFill(c.value);
          return <g key={c.id} className="obs-hexcell" role="listitem" tabIndex={0} aria-label={`${c.label}: ${legend} ${c.valueText}, ${c.facts.map(([k, v]) => `${k} ${v}`).join(", ")}`}
            onClick={c.onOpen} onKeyDown={key(c)} onMouseEnter={() => setHover({ cell: c, x, y })} onFocus={() => setHover({ cell: c, x, y })} onBlur={() => setHover(null)}>
            <polygon points={hexPoints(x, y, r - gap - 1)} style={{ fill, stroke: fill }} strokeWidth={2} strokeLinejoin="round" />
            {labelled && <text x={x} y={y} textAnchor="middle">
              <tspan x={x} dy={-fit.value * 0.2} style={{ fontSize: fit.name }} className="is-name">{tail(c.label.slice(prefix.length), fit.chars)}</tspan>
              <tspan x={x} dy={fit.value * 1.05} style={{ fontSize: fit.value }} className="is-value">{c.valueText}</tspan>
            </text>}
          </g>;
        })}
      </svg>
      {hover && <div ref={tip} className={`obs-hextip${nudge.below ? " is-below" : ""}`} role="tooltip"
        style={{ left: hover.x, top: nudge.below ? hover.y + r : hover.y - r, ["--tip-dx" as string]: `${nudge.dx}px` }}>
        <strong>{hover.cell.label}</strong>
        <span className="obs-hextip-value"><i style={{ background: hexFill(hover.cell.value) }} />{legend}<b>{hover.cell.valueText}</b></span>
        {hover.cell.facts.length > 0 && <dl>{hover.cell.facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>}
      </div>}
    </div>
  </section>;
}

export function HexMap({ cells, legend, ends = ["0%", "100%"], scale, noun = "items" }: { cells: HexCell[]; legend: string; ends?: [string, string]; scale: (v: number | null) => string; noun?: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [room, setRoom] = useState(0);
  useEffect(() => {
    const element = box.current;
    if (!element) return;
    setRoom(element.clientWidth);
    if (typeof ResizeObserver === "undefined") return;
    const watcher = new ResizeObserver(() => setRoom(element.clientWidth));
    watcher.observe(element);
    return () => watcher.disconnect();
  }, []);
  const groups = useMemo(() => {
    const map = new Map<string, HexCell[]>();
    for (const c of cells) map.set(c.group, [...(map.get(c.group) ?? []), c]);
    // Names, not values, set the order, so a live refresh recolours cells without moving them.
    for (const list of map.values()) list.sort((a, b) => a.label.localeCompare(b.label));
    return [...map.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }, [cells]);
  const narrow = room > 0 && room < 600;
  const r = radiusFor(cells.length, narrow);
  // Groups are equal cards in a grid, each at least wide enough for the largest group to sit a little wider than tall;
  // the columns then share the row, and each card's honeycomb fills its card.
  const w = Math.sqrt(3) * r;
  const largest = Math.max(...groups.map(([, list]) => list.length));
  const GAP = 10;
  const least = Math.min(room, Math.max(200, Math.max(3, Math.ceil(Math.sqrt(largest * 1.8))) * w + w / 2 + PAD * 2 + 2));
  const columns = groups.length === 1 ? 1 : Math.max(1, Math.min(groups.length, Math.floor((room + GAP) / (least + GAP))));
  const card = (room - GAP * (columns - 1)) / columns;
  const { counts, none } = bandCounts(cells);
  const hot = counts[2] + counts[3];
  const top = cells.filter((c) => c.value !== null).sort((a, b) => (b.value ?? 0) - (a.value ?? 0) || a.label.localeCompare(b.label)).slice(0, 8);
  const ranged = ends[0] === "0%";
  const prefix = useMemo(() => sharedPrefix(cells.map((c) => c.label)), [cells]);
  const known = cells.map((c) => c.value).filter((v): v is number => v !== null);
  const avg = known.length ? known.reduce((a, b) => a + b, 0) / known.length : null;
  const peak = known.length ? Math.max(...known) : null;
  // Tick marks where the ramp changes colour, so a tile's shade can be read back as a number.
  const ticks: Array<[number, string]> = ranged ? STOPS.map(([at]) => [at, scale(at)]) : [[0, ends[0]], [1, ends[1]]];
  return <div className="obs-hexmap">
    <div className="obs-hexmap-legend">
      <div className="obs-hexmap-key">
        <span className="obs-hexmap-label">Color by</span>
        <strong>{legend}</strong>
        <div className="obs-hexmap-ramp" aria-hidden="true">
          <span className="obs-hexmap-scale" />
          <span className="obs-hexmap-ticks">{ticks.map(([at, text]) => <span key={at} style={{ left: `${at * 100}%` }}>{text}</span>)}</span>
        </div>
      </div>
      <dl className="obs-hexmap-stats">
        <div><dt>{noun}</dt><dd>{cells.length}</dd></div>
        {ranged && <div><dt>Average</dt><dd>{scale(avg)}</dd></div>}
        {ranged && <div><dt>Max</dt><dd><i style={{ background: hexFill(peak) }} aria-hidden="true" />{scale(peak)}</dd></div>}
        <div className={hot ? "is-hot" : undefined}><dt>High</dt><dd>{hot}</dd></div>
        {none > 0 && <div><dt>No data</dt><dd><i style={{ background: hexFill(null) }} aria-hidden="true" />{none}</dd></div>}
      </dl>
      {prefix && <p className="obs-hexmap-prefix muted" title={prefix}>Names shown without <code>{prefix}</code></p>}
    </div>
    <div className="obs-hexmap-body">
      <div className="obs-hexmap-main" ref={box}>
        {room > 0 && <div className="obs-hexgroups" style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}>
          {groups.map(([name, list]) => <HexGroup key={name} name={name} cells={list} r={r} room={card} single={groups.length === 1} scale={scale} legend={legend} prefix={prefix} />)}
        </div>}
      </div>
      <aside className="obs-hexmap-rail" aria-label={`${legend} summary`}>
        <section>
          <h4>Highest {legend}</h4>
          {!top.length ? <p className="muted">No values yet.</p> : <ol className="obs-hexrank">{top.map((c) => <li key={c.id}>
            <button type="button" onClick={c.onOpen} title={c.label}>
              <span className="obs-hexrank-name"><i style={{ background: hexFill(c.value) }} /><span><span dir="ltr">{c.label.slice(prefix.length)}</span></span></span>
              <b>{c.valueText}</b>
              <span className="obs-hexrank-bar" aria-hidden="true"><span style={{ width: `${Math.round(Math.min(1, c.value ?? 0) * 100)}%`, background: hexFill(c.value) }} /></span>
            </button>
          </li>)}</ol>}
        </section>
        <section>
          <h4>Distribution</h4>
          <ul className="obs-hexbands">{BANDS.map((b, i) => <li key={b.name}>
            <span><i style={{ background: hexFill((b.lo + Math.min(1, b.hi)) / 2) }} />{b.name}{ranged && <small className="muted"> {b.hi === Infinity ? `≥ ${scale(b.lo)}` : `${scale(b.lo)}–${scale(b.hi)}`}</small>}</span>
            <b>{counts[i]}</b>
            <span className="obs-hexrank-bar" aria-hidden="true"><span style={{ width: `${cells.length ? (counts[i] / cells.length) * 100 : 0}%`, background: hexFill((b.lo + Math.min(1, b.hi)) / 2) }} /></span>
          </li>)}
          {none > 0 && <li><span><i style={{ background: hexFill(null) }} />No data</span><b>{none}</b><span className="obs-hexrank-bar" aria-hidden="true"><span style={{ width: `${(none / cells.length) * 100}%`, background: hexFill(null) }} /></span></li>}</ul>
        </section>
      </aside>
    </div>
  </div>;
}
