import assert from "node:assert/strict";
import type { ObsRumEvent } from "../api/observability.ts";
import { dropRequestEchoes, foldTimeline, sessionTimeline } from "./rumTimeline.ts";

const ev = (over: Partial<ObsRumEvent>): ObsRumEvent => ({ time: "2026-11-18T00:00:00Z", app: "a", kind: "event", message: "", page: "/", trace_id: "", session: "s", ...over });

{
  const req = ev({ message: "faro.tracing.xml-http-request", detail: "GET /webchat/info", duration_ms: 60010, status: 200 });
  const res = ev({ message: "faro.performance.resource", detail: "xmlhttprequest /webchat/info", duration_ms: 59990, time: "2026-11-18T00:00:01Z" });
  const img = ev({ message: "faro.performance.resource", detail: "img /logo.png" });
  assert.deepEqual(dropRequestEchoes([req, res, img]), [req, img], "the resource entry of a traced XHR is dropped");
  const late = { ...res, time: "2026-11-18T00:01:00Z" };
  assert.equal(dropRequestEchoes([req, late]).length, 2, "far apart they are two calls");
}

{
  const err = (m: string) => ev({ kind: "exception", message: m });
  const cycle = [];
  for (let i = 0; i < 20; i++) for (const m of ["//bajai", "//commercial", "//x"]) cycle.push(err(m));
  const folded = foldTimeline([ev({ message: "view_changed" }), ...cycle, ev({ message: "click" })]);
  assert.deepEqual(folded.map((x) => [x.event.message, x.times]), [["view_changed", 1], ["//bajai", 20], ["//commercial", 20], ["//x", 20], ["click", 1]]);
}

{
  const r = (d: number) => ev({ message: "faro.performance.resource", detail: "script /a.js", duration_ms: d });
  const [one] = foldTimeline([r(10), r(30), r(20)]);
  assert.deepEqual([one.times, one.minMs, one.maxMs], [3, 10, 30], "folded durations keep their spread");
}

import { activityKind, foldResourceRuns } from "./rumTimeline.ts";
{
  assert.equal(activityKind(ev({ kind: "exception" })), "error");
  assert.equal(activityKind(ev({ message: "faro.tracing.fetch", status: 502 })), "error", "a failed request is an error");
  assert.equal(activityKind(ev({ message: "faro.tracing.fetch", status: 200 })), "request");
  assert.equal(activityKind(ev({ message: "view_changed" })), "page");
  const item = (message: string, detail = "") => ({ event: ev({ message, detail }), times: 1 });
  const res = (d: string) => item("faro.performance.resource", d);
  const rows = foldResourceRuns([res("a"), res("b"), item("faro.tracing.fetch"), res("c"), res("d"), res("e"), item("view_changed")]);
  assert.deepEqual(rows.map((r) => r.type === "item" ? "item" : `res${r.items.length}`), ["item", "item", "item", "res3", "item"], "only runs of 3+ fold");
}

// The RUM intake's own requests (Faro batches, replay segments) are not the visitor's activity.
{
  const base = { app: "fe", kind: "event", page: "/", trace_id: "", session: "s" };
  const items = sessionTimeline([
    { ...base, time: "2026-11-19T01:00:02Z", message: "Request", detail: "POST /artemis/rum/v1/collect?replay=1", status: 413 },
    { ...base, time: "2026-11-19T01:00:01Z", message: "Request", detail: "POST /artemis/rum/v1/collect", status: 202 },
    { ...base, time: "2026-11-19T01:00:00Z", message: "Request", detail: "GET /api/cart", status: 200 },
  ]);
  assert.equal(items.length, 1);
}
