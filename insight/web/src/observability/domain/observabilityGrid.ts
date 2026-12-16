// The dashboard grid's placement rule: 12 columns, rows of fixed height.

export interface GridBox { x?: number; y?: number; w?: number; h?: number }

const overlaps = (a: GridBox, b: GridBox) =>
  (a.x ?? 0) < (b.x ?? 0) + (b.w ?? 0) && (b.x ?? 0) < (a.x ?? 0) + (a.w ?? 0) && (a.y ?? 0) < (b.y ?? 0) + (b.h ?? 0) && (b.y ?? 0) < (a.y ?? 0) + (a.h ?? 0);

/** Puts the moved box in place and pushes whatever it now covers down, as Datadog's grid does. */
export function settle<T extends GridBox>(boxes: T[], index: number, moved: T): T[] {
  const out = boxes.map((w, i) => (i === index ? moved : { ...w }));
  const queue = [index];
  for (let guard = 0; queue.length && guard < 200; guard++) {
    const fixed = out[queue.shift()!];
    out.forEach((w, i) => {
      if (w === fixed || !overlaps(w, fixed)) return;
      out[i] = { ...w, y: (fixed.y ?? 0) + (fixed.h ?? 0) };
      queue.push(i);
    });
  }
  return out;
}

export function anyOverlap(boxes: GridBox[]): boolean {
  return boxes.some((a, i) => boxes.some((b, j) => i < j && overlaps(a, b)));
}
