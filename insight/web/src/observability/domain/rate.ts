/**
 * Something per second, with the digits its size deserves: 1,850 not 1850.00,
 * 64 not 64.000, 2.1, 0.034. A trickle that would round to nothing reads
 * "< 0.001", so it is not taken for none.
 */
export function rate(value: number | null | undefined): string {
  if (value === null || value === undefined) return "-";
  const abs = Math.abs(value);
  if (abs > 0 && abs < 0.001) return "< 0.001";
  const digits = abs >= 100 ? 0 : abs >= 10 ? 1 : abs >= 1 ? 2 : 3;
  return value.toLocaleString("en-GB", { maximumFractionDigits: digits });
}
