import assert from "node:assert/strict";
import { onlyRefreshChanged } from "./observabilityRefresh.ts";

const api = {};
// The beat moved: keep the last answer.
assert.equal(onlyRefreshChanged([api, "k3s", "1h", 3, ""], [api, "k3s", "1h", 4, ""]), true);
assert.equal(onlyRefreshChanged([api, "k3s", "1h", 3, 0], [api, "k3s", "1h", 4, 1]), true, "beat and reload counter");
// Nothing answered yet, or the question changed: show the failure.
assert.equal(onlyRefreshChanged(null, [api, "k3s", "1h", 4]), false);
assert.equal(onlyRefreshChanged([api, "k3s", "1h", 3], [api, "k3s", "24h", 4]), false, "range changed");
assert.equal(onlyRefreshChanged([api, "k3s", "1h", 3, ""], [api, "k3s", "1h", 3, "service:a"]), false, "search changed");
assert.equal(onlyRefreshChanged([api, "a", 1], [{}, "a", 1]), false, "another api client");
assert.equal(onlyRefreshChanged([1, 2], [1, 2, 3]), false);

{
  const { restAfter } = await import("./observabilityRefresh.ts");
  assert.equal(restAfter(800), 0, "quick reads follow the beat");
  assert.equal(restAfter(22_000), 66_000, "a 22 s read rests 66 s");
  assert.equal(restAfter(600_000), 300_000, "rest is capped at 5 min");
}
