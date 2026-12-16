// Row layout for the trace flame graph. Tree depth alone stacks parallel siblings (a gateway fanning
// out to several upstreams) on one row, drawn over each other. Placing each span in the first free row
// fixes that but scatters subtrees, so a sibling lands under someone else's child and reads as its
// grandchild. Here every subtree is one block — its time range (including children that skew past
// it) by its height — and overlapping sibling blocks stack below each other with an empty row between
// them. So a bar directly under another, overlapping it, is always its descendant.
export type FlameInput = { id: string; parent_id: string; start_ms: number; duration_ms: number };

type Block = { from: number; to: number; height: number; kids: Array<{ span: FlameInput; offset: number }> };

export function flameRows(spans: readonly FlameInput[]): { row: Map<string, number>; rows: number } {
  const ids = new Set(spans.map((s) => s.id));
  const children = new Map<string, FlameInput[]>();
  const roots: FlameInput[] = [];
  for (const span of spans) {
    if (span.parent_id && span.parent_id !== span.id && ids.has(span.parent_id)) {
      const list = children.get(span.parent_id) ?? [];
      list.push(span);
      children.set(span.parent_id, list);
    } else roots.push(span);
  }
  const byStart = (a: FlameInput, b: FlameInput) => a.start_ms - b.start_ms || b.duration_ms - a.duration_ms;
  roots.sort(byStart);
  for (const list of children.values()) list.sort(byStart);

  const blocks = new Map<string, Block>();
  const visiting = new Set<string>();
  // Stacks blocks from row `first` down: each takes the first offset where all its rows are free
  // over its time range. Returns the offsets and the total height used.
  const stack = (items: FlameInput[], first: number) => {
    const busy: Array<Array<[number, number]>> = [];
    const free = (r: number, from: number, to: number) => (busy[r] ?? []).every(([a, b]) => to <= a || from >= b);
    const placed: Array<{ span: FlameInput; offset: number }> = [];
    let height = first;
    for (const span of items) {
      const b = block(span);
      if (!b) continue;
      let off = first;
      while (!Array.from({ length: b.height }, (_, i) => off + i).every((r) => free(r, b.from, b.to))) off++;
      // One extra row stays empty under the block, so a later overlapping sibling starts after a gap
      // and never sits flush under this block's deepest bar (where it would read as its child).
      for (let i = 0; i <= b.height; i++) (busy[off + i] ??= []).push([b.from, b.to]);
      placed.push({ span, offset: off });
      height = Math.max(height, off + b.height);
    }
    return { placed, height };
  };
  const block = (span: FlameInput): Block | null => {
    const known = blocks.get(span.id);
    if (known) return known;
    if (visiting.has(span.id)) return null; // a cycle in bad data
    visiting.add(span.id);
    const { placed, height } = stack(children.get(span.id) ?? [], 1);
    let from = span.start_ms, to = span.start_ms + Math.max(span.duration_ms, 0);
    for (const k of placed) {
      const kb = blocks.get(k.span.id)!;
      from = Math.min(from, kb.from);
      to = Math.max(to, kb.to);
    }
    const b: Block = { from, to, height: Math.max(height, 1), kids: placed };
    blocks.set(span.id, b);
    return b;
  };

  const row = new Map<string, number>();
  const assign = (span: FlameInput, at: number) => {
    if (row.has(span.id)) return;
    row.set(span.id, at);
    for (const k of blocks.get(span.id)?.kids ?? []) assign(k.span, at + k.offset);
  };
  const top = stack(roots, 0);
  for (const r of top.placed) assign(r.span, r.offset);
  let rows = top.height;
  // Spans only reachable through a cycle: one row each at the bottom.
  for (const span of spans) if (!row.has(span.id)) row.set(span.id, rows++);
  return { row, rows: Math.max(rows, 1) };
}

/** What a bar this many pixels wide can show without chopping text into fragments. */
export function flameLabelFit(px: number): "none" | "name" | "full" {
  if (px < 40) return "none";
  if (px < 96) return "name";
  return "full";
}
