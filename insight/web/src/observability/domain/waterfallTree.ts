// Waterfall tree: the server sends spans depth-first by start time, each with
// its depth, so a span's subtree is the run of rows after it that sit deeper.
// Folding, guides and "keep the path to a match" all work on that order alone.

export interface TreeSpan { id: string; depth: number; duration_ms: number; self_ms?: number; error?: boolean }

export interface WaterfallRow<T extends TreeSpan> {
  span: T;
  /** Direct children, counted on the whole trace (a filter does not change it). */
  children: number;
  /** Every span below it. */
  descendants: number;
  /** For each level above this row: does that ancestor have a later child, so its guide line keeps going down. */
  guides: boolean[];
  /** Is this the last child of its parent (the guide stops here: └ rather than ├). */
  last: boolean;
}

/** Children, subtree size and last-sibling per row, from depth order. */
function shape<T extends TreeSpan>(spans: readonly T[]) {
  const children = new Array<number>(spans.length).fill(0);
  const descendants = new Array<number>(spans.length).fill(0);
  const stack: number[] = [];
  spans.forEach((span, i) => {
    while (stack.length && spans[stack[stack.length - 1]].depth >= span.depth) stack.pop();
    for (const a of stack) descendants[a] += 1;
    const parent = stack[stack.length - 1];
    if (parent !== undefined && spans[parent].depth === span.depth - 1) children[parent] += 1;
    stack.push(i);
  });
  // Backwards: a row is last when no later sibling shows up before a shallower row ends the group.
  const last = new Array<boolean>(spans.length).fill(true);
  const later: boolean[] = [];
  for (let i = spans.length - 1; i >= 0; i--) {
    const d = spans[i].depth;
    last[i] = !later[d];
    later.length = d;
    later[d] = true;
  }
  return { children, descendants, last };
}

/**
 * The rows to draw. `collapsed` hides a span's subtree; `keep`, when given,
 * hides every span that neither matches nor leads to a match, so a filter
 * still shows where the match sits in the request.
 */
export function waterfallRows<T extends TreeSpan>(spans: readonly T[], collapsed: ReadonlySet<string>, keep?: (span: T) => boolean): Array<WaterfallRow<T>> {
  const { children, descendants, last } = shape(spans);
  let shown: boolean[] = spans.map(() => true);
  if (keep) {
    shown = spans.map(() => false);
    for (let i = 0; i < spans.length; i++) {
      if (!keep(spans[i])) continue;
      shown[i] = true;
      // Mark its ancestors: walk back taking each shallower span.
      let depth = spans[i].depth;
      for (let k = i - 1; k >= 0 && depth > 0; k--) if (spans[k].depth < depth) { shown[k] = true; depth = spans[k].depth; }
    }
  }
  const rows: Array<WaterfallRow<T>> = [];
  const open: boolean[] = [];
  for (let i = 0; i < spans.length; i++) {
    const span = spans[i];
    open.length = span.depth;
    if (shown[i]) rows.push({ span, children: children[i], descendants: descendants[i], guides: open.slice(0, span.depth).map(Boolean), last: last[i] });
    open[span.depth] = !last[i];
    if (collapsed.has(span.id)) {
      let k = i + 1;
      while (k < spans.length && spans[k].depth > span.depth) k++;
      i = k - 1;
    }
  }
  return rows;
}

/**
 * Spans slow on their own: own time (less children) in the top tenth of the
 * trace and at least 1 ms, so a fast trace does not flag everything.
 */
export function slowSpans<T extends TreeSpan>(spans: readonly T[]): Set<string> {
  const own = spans.map((s) => s.self_ms ?? s.duration_ms).sort((a, b) => a - b);
  if (!own.length) return new Set();
  const p90 = own[Math.min(own.length - 1, Math.floor(own.length * 0.9))];
  const floor = Math.max(p90, 1);
  return new Set(spans.filter((s) => (s.self_ms ?? s.duration_ms) >= floor).map((s) => s.id));
}

/** Ids whose subtree is larger than `limit`: folded on open so a 1 000-span trace starts readable. */
export function initiallyCollapsed<T extends TreeSpan>(spans: readonly T[], limit = 400): Set<string> {
  if (spans.length <= limit) return new Set();
  const { children } = shape(spans);
  // Fold every span at depth ≥ 2 that has children: the request's top two levels stay open.
  return new Set(spans.filter((s, i) => s.depth >= 2 && children[i] > 0).map((s) => s.id));
}

/** A zoom window as fractions of the trace; snapped so it never collapses to nothing. */
export function zoomWindow(a: number, b: number, min = 0.005): { from: number; to: number } | null {
  const from = Math.max(0, Math.min(a, b));
  const to = Math.min(1, Math.max(a, b));
  return to - from < min ? null : { from, to };
}

export interface TimedSpan extends TreeSpan { start_ms: number }

/**
 * Where each span waits on its direct children: their time ranges, merged and
 * clipped to the span. The rest of the bar is the span's own work, so the
 * waterfall can draw own time solid and child time faded.
 */
export function childCover<T extends TimedSpan>(spans: readonly T[]): Map<string, Array<[number, number]>> {
  const raw = new Map<string, Array<[number, number]>>();
  const stack: number[] = [];
  spans.forEach((span, i) => {
    while (stack.length && spans[stack[stack.length - 1]].depth >= span.depth) stack.pop();
    const p = stack[stack.length - 1];
    if (p !== undefined && spans[p].depth === span.depth - 1) {
      const parent = spans[p];
      const from = Math.max(span.start_ms, parent.start_ms);
      const to = Math.min(span.start_ms + span.duration_ms, parent.start_ms + parent.duration_ms);
      if (to > from) {
        const list = raw.get(parent.id) ?? [];
        list.push([from, to]);
        raw.set(parent.id, list);
      }
    }
    stack.push(i);
  });
  const merged = new Map<string, Array<[number, number]>>();
  for (const [id, list] of raw) {
    list.sort((a, b) => a[0] - b[0]);
    const out: Array<[number, number]> = [];
    for (const [a, b] of list) {
      const prev = out[out.length - 1];
      if (prev && a <= prev[1]) prev[1] = Math.max(prev[1], b);
      else out.push([a, b]);
    }
    merged.set(id, out);
  }
  return merged;
}
