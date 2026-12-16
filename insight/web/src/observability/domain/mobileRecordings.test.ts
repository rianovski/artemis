import assert from "node:assert/strict";
import type { ObsMobileEvent, ObsMobileSession } from "../api/observability.ts";
import { eventLine, filterRecordings, flagOf, groupEvents, identicon, osName, platformOf, roughly, sessionStory, spent, type TimedEvent } from "./mobileRecordings.ts";

assert.equal(platformOf("iOS 17.2"), "ios");
assert.equal(platformOf("iPadOS 18"), "ios");
assert.equal(platformOf("Android 14"), "android");
assert.equal(platformOf(""), "other");
assert.equal(osName("iOS 17.2"), "iOS");
assert.equal(flagOf("ID"), "🇮🇩");
assert.equal(flagOf("Unknown"), "", "only two-letter codes have a flag");
assert.equal(spent(259_000), "04:19");
assert.equal(spent(3_725_000), "1:02:05");
assert.equal(roughly(259_000), "4m");
assert.equal(roughly(40_000), "40s");

{
  const a = identicon("YOSEPG036158"), b = identicon("YOSEPG036158");
  assert.deepEqual(a, b, "the same user always gets the same avatar");
  assert.equal(a.cells.length, 25);
  for (let row = 0; row < 5; row++) assert.equal(a.cells[row * 5], a.cells[row * 5 + 4], "mirrored left to right");
}

const session = (over: Partial<ObsMobileSession>): ObsMobileSession => ({ id: "s", app: "sam", version: "1", os: "iOS 17", device: "iPhone", first_seen: "", last_seen: "", events: 0, crashes: 0, errors: 0,
  failed_requests: 0, anrs: 0, replay: true, screens: 1, actions: 0, frustrations: 0, duration_ms: 60_000, ...over });

{
  const list = [
    session({ id: "a", user: "YOSEPG036158", actions: 7, duration_ms: 259_000, initial_screen: "ApplicationLaunch", last_screen: "Sales" }),
    session({ id: "b", user: "budi", os: "Android 14", actions: 2, duration_ms: 30_000, replay: false }),
  ];
  assert.deepEqual(filterRecordings(list, { user: "yosep" }).map((s) => s.id), ["a"], "by user, any case");
  assert.deepEqual(filterRecordings(list, { platform: "android" }).map((s) => s.id), ["b"]);
  assert.deepEqual(filterRecordings(list, { minSeconds: 45, minActions: 4 }).map((s) => s.id), ["a"], "time spent and action count are minimums");
  assert.deepEqual(filterRecordings(list, { replay: "no" }).map((s) => s.id), ["b"]);
  assert.deepEqual(filterRecordings(list, { screen: "Sales" }).map((s) => s.id), ["a"], "a screen matches the first or last one");
  assert.equal(filterRecordings(list, {}).length, 2);
  assert.deepEqual(filterRecordings([...list, session({ id: "c", crashes: 1 }), session({ id: "d", failed_requests: 2 })], { trouble: "crashes" }).map((s) => s.id), ["c"], "crash or ANR only");
  assert.deepEqual(filterRecordings([...list, session({ id: "d", failed_requests: 2 })], { trouble: "failed" }).map((s) => s.id), ["d"]);
}

const ev = (kind: string, over: Partial<ObsMobileEvent> = {}): ObsMobileEvent => ({ time: "", app: "sam", kind, session: "s", screen: "Sales", message: "", trace_id: "", ...over });

assert.deepEqual(eventLine(ev("action", { fields: { action_target: "Sales, tab, 4 of 5" } })), { icon: "tap", verb: "Tap on", subject: "Sales, tab, 4 of 5", tone: "ok", times: 1 });
assert.equal(eventLine(ev("action", { fields: { action_target: "RCTView", frustration: "rage_tap" } })).icon, "frustration");
assert.deepEqual(eventLine(ev("error", { message: "cancelled" })).subject, "cancelled");
assert.equal(eventLine(ev("request", { status: 503, detail: "GET /orders" })).tone, "bad");
assert.equal(eventLine(ev("request", { status: 200, detail: "query GetOrders", fields: { graphql_outcome: "error", graphql_error_code: "TIMEOUT" } })).verb, "GraphQL TIMEOUT on", "an error behind HTTP 200 says so");
assert.equal(eventLine(ev("request", { status: 0, detail: "POST /orders", fields: { error_type: "UnknownHostException" } })).verb, "No response from");
assert.equal(eventLine(ev("screen", { screen: "ApplicationLaunch" })).verb, "Load screen");

{
  const timed: TimedEvent[] = [
    { ...ev("screen", { screen: "Sales" }), ms: 1 },
    { ...ev("action", { fields: { action_target: "RCTView" } }), ms: 2 },
    { ...ev("action", { fields: { action_target: "RCTView" } }), ms: 3 },
    { ...ev("error", { message: "cancelled" }), ms: 4 },
    { ...ev("screen", { screen: "ApplicationLaunch" }), ms: 5 },
    { ...ev("error", { screen: "", message: "The network connection was lost." }), ms: 6 },
  ];
  const groups = groupEvents(timed);
  assert.deepEqual(groups.map((g) => g.screen), ["Sales", "ApplicationLaunch"], "a new group each time the screen changes; no screen stays in the group");
  assert.equal(groups[0].rows[1].line.times, 2, "the same tap twice reads x2");
  assert.equal(groups[0].rows[2].index, 3, "a row keeps its event's place for seeking");
  assert.deepEqual(groupEvents(timed, "network").flatMap((g) => g.rows.map((r) => r.line.subject)), ["The network connection was lost."], "search narrows the rows");
  const story = sessionStory(session({ user: "YOSEPG036158" }), timed);
  assert.ok(story.startsWith("YOSEPG036158 went through 2 screens (Sales → ApplicationLaunch) and tapped 2 times."), story);
  assert.ok(story.includes("2 errors happened, the first: cancelled."), story);
}
