import assert from "node:assert/strict";
import { timeTicks } from "./timeTicks.ts";

{
  const to = Date.UTC(2026, 10, 18, 4, 11) / 1000, from = to - 86400;
  const ticks = timeTicks(from, to);
  assert.ok(ticks.length >= 4 && ticks.length <= 6, `24h gets 4-6 ticks, got ${ticks.length}`);
  assert.ok(ticks[0] - from < 6 * 3600, "the first tick is near the start, not bunched at the end");
  assert.ok(ticks.every((t, i) => i === 0 || t - ticks[i - 1] === ticks[1] - ticks[0]), "evenly spaced");
}
assert.deepEqual(timeTicks(10, 5), []);
