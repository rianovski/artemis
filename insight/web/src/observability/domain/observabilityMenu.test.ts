import assert from "node:assert/strict";
import { test } from "node:test";
import { OBSERVABILITY_CATEGORIES, handleObservabilityViews, observabilityCategoryHref, observabilityMenuState, publishObservabilityMenu, requestObservabilityView, subscribeObservabilityMenu } from "./observabilityMenu.ts";

test("a category opens its first view, keeping workspace and range only", () => {
  const search = "?ws=k3s%7Cdemo&range=24h&view=traces&service=api&f.traces=%7B%7D&panel=pod:x";
  assert.equal(observabilityCategoryHref(search, "overview"), "/observability?ws=k3s%7Cdemo&range=24h&view=overview");
  assert.equal(observabilityCategoryHref(search, "home"), "/observability?ws=k3s%7Cdemo&range=24h");
  assert.equal(observabilityCategoryHref("", "home"), "/observability");
});

test("the sidebar lists every category on its first view", () => {
  assert.deepEqual(OBSERVABILITY_CATEGORIES.slice(0, 3), [{ label: "Home", view: "home" }, { label: "APM", view: "overview" }, { label: "Infrastructure", view: "hosts" }]);
  assert.equal(OBSERVABILITY_CATEGORIES.length, 10);
});

test("the menu state notifies only on a change and resets when the page closes", () => {
  let calls = 0;
  const stop = subscribeObservabilityMenu(() => { calls += 1; });
  publishObservabilityMenu({ group: "APM", badges: new Map([["Home", { count: 2, tone: "warn" }]]) });
  publishObservabilityMenu({ group: "APM", badges: new Map([["Home", { count: 2, tone: "warn" }]]) });
  assert.equal(calls, 1);
  assert.equal(observabilityMenuState().group, "APM");
  publishObservabilityMenu(null);
  assert.equal(calls, 2);
  assert.equal(observabilityMenuState().group, null);
  assert.equal(observabilityMenuState().badges.size, 0);
  stop();
});

test("the sidebar's view requests reach the open page only while it is open", () => {
  const seen: string[] = [];
  assert.equal(requestObservabilityView("traces"), false);
  const stop = handleObservabilityViews((view) => seen.push(view));
  assert.equal(requestObservabilityView("traces"), true);
  stop();
  assert.equal(requestObservabilityView("logs"), false);
  assert.deepEqual(seen, ["traces"]);
});

test("a change of open view alone tells the sidebar", () => {
  let calls = 0;
  const stop = subscribeObservabilityMenu(() => { calls += 1; });
  publishObservabilityMenu({ group: "APM", badges: new Map(), views: [["overview", "Service Directory"], ["traces", "Traces"]], current: "overview" });
  publishObservabilityMenu({ group: "APM", badges: new Map(), views: [["overview", "Service Directory"], ["traces", "Traces"]], current: "traces" });
  assert.equal(calls, 2);
  assert.equal(observabilityMenuState().current, "traces");
  publishObservabilityMenu(null);
  stop();
});
