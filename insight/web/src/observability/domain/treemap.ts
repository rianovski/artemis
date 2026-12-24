export interface TreeItem { key: string; value: number }
export interface TreeRect<T extends TreeItem> { item: T; x: number; y: number; w: number; h: number }

/**
 * Squarified treemap: every item's area is its share of the box, in tiles as
 * close to square as their order allows. Items without a value are left out.
 */
export function treemap<T extends TreeItem>(items: ReadonlyArray<T>, width: number, height: number, x0 = 0, y0 = 0): TreeRect<T>[] {
  const list = items.filter((i) => i.value > 0).sort((a, b) => b.value - a.value || a.key.localeCompare(b.key));
  const total = list.reduce((sum, i) => sum + i.value, 0);
  if (!(total > 0) || !(width > 0) || !(height > 0)) return [];
  const scale = (width * height) / total;
  const out: TreeRect<T>[] = [];
  let x = x0, y = y0, w = width, h = height;
  let row: T[] = [];
  const worst = (r: T[], side: number) => {
    const sum = r.reduce((s, i) => s + i.value * scale, 0);
    return Math.max((side * side * r[0].value * scale) / (sum * sum), (sum * sum) / (side * side * r[r.length - 1].value * scale));
  };
  const place = () => {
    const sum = row.reduce((s, i) => s + i.value * scale, 0);
    const upright = w >= h;
    const thick = sum / (upright ? h : w);
    let at = upright ? y : x;
    for (const item of row) {
      const long = (item.value * scale) / thick;
      out.push(upright ? { item, x, y: at, w: thick, h: long } : { item, x: at, y, w: long, h: thick });
      at += long;
    }
    if (upright) { x += thick; w -= thick; } else { y += thick; h -= thick; }
    row = [];
  };
  for (const item of list) {
    const side = Math.min(w, h);
    if (row.length && worst([...row, item], side) > worst(row, side)) place();
    row.push(item);
  }
  if (row.length) place();
  return out;
}

/** The largest items, and one for the rest when there are more: tiles too small to see help nobody. */
export function withRest<T extends TreeItem>(items: ReadonlyArray<T>, most: number, rest: (left: T[], value: number) => T): T[] {
  const list = [...items].filter((i) => i.value > 0).sort((a, b) => b.value - a.value);
  if (list.length <= most) return list;
  const left = list.slice(most - 1);
  return [...list.slice(0, most - 1), rest(left, left.reduce((s, i) => s + i.value, 0))];
}
