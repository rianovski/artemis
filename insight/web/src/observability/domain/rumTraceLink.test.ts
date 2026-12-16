import assert from "node:assert/strict";
import type { ObsSpan } from "../api/observability.ts";
import { browserSessionOf, sessionRangeFor } from "./rumTraceLink.ts";

const span = (over: Partial<ObsSpan>): ObsSpan => ({
  id: "a", parent_id: "", service: "svc", name: "GET", kind: "client", start_ms: 0, duration_ms: 1, error: false,
  status_message: "", attributes: {}, events: [], depth: 0, ...over,
});
const start = "2026-11-18T04:00:00.000Z";
const t0 = Date.parse(start);

// The browser's earliest request names the session; server spans with a session attribute do not count.
assert.deepEqual(browserSessionOf({ start, spans: [
  span({ service: "gateway", attributes: { "session.id": "server-side" }, resource: { "telemetry.sdk.language": "go" } }),
  span({ service: "fe-web", start_ms: 40, attributes: { "session.id": "later" }, resource: { "telemetry.sdk.language": "webjs" } }),
  span({ service: "fe-web", start_ms: 5, attributes: { "session.id": "r4FeuELmbs" }, resource: { "telemetry.sdk.language": "webjs" } }),
] }), { session: "r4FeuELmbs", app: "fe-web", at: t0 + 5 });

// A trace no browser took part in leads nowhere.
assert.equal(browserSessionOf({ start, spans: [span({ resource: { "telemetry.sdk.language": "webjs" } }), span({ attributes: { "session.id": "x" } })] }), null);

// A request inside the current range keeps it; an older one opens a window around itself.
const now = t0 / 1000 + 600;
assert.equal(sessionRangeFor("1h", t0, now), "1h");
const back = t0 - 6 * 3600 * 1000;
assert.equal(sessionRangeFor("1h", back, now), `abs:${back / 1000 - 3600}-${back / 1000 + 900}`);
// The window never reaches past now.
assert.equal(sessionRangeFor("abs:1-2", t0, now), `abs:${t0 / 1000 - 3600}-${now}`);
