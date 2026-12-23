/** The fewest and most rows one page of a list beside its facets holds. */
export const FILL_MIN = 25;
export const FILL_MAX = 200;

/**
 * How many rows reach from the first row's top to where the column beside the
 * list ends, leaving room for what sits under the rows (the footer).
 */
export function rowsToFill(rowsTop: number, columnBottom: number, below: number, rowHeight: number): number {
  if (!(rowHeight > 0)) return FILL_MIN;
  return Math.min(FILL_MAX, Math.max(FILL_MIN, Math.floor((columnBottom - rowsTop - below) / rowHeight)));
}
