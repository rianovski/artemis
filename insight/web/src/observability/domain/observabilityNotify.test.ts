import assert from "node:assert/strict";
import { test } from "node:test";
import type { ObsMonitorChannel } from "../api/observability.ts";
import { CHANNEL_KIND_LIST, channelProblem, channelTarget, emptyChannel, monitorDestination } from "./observabilityNotify.ts";

test("a channel says what is still missing", () => {
  for (const kind of CHANNEL_KIND_LIST) {
    const c = { ...emptyChannel(kind), name: "Ops", teams: ["lab"], target: kind === "pagerduty" ? "us" : "x", secret: "x" };
    assert.equal(channelProblem(c, true), "", kind);
    assert.match(channelProblem({ ...c, teams: [] }, true), /team/);
    if (kind !== "email") {
      assert.match(channelProblem({ ...c, secret: "" }, true), /required/);
      assert.equal(channelProblem({ ...c, secret: "" }, false), "", "a stored secret may be left out");
    }
  }
});

test("a saved channel shows where it sends", () => {
  assert.equal(channelTarget({ kind: "pagerduty", target: "eu", signed: false }), "EU service region");
  assert.equal(channelTarget({ kind: "webhook", target: "example.com", signed: true }), "example.com, signed");
});

test("a monitor's destination: chosen channels, else the usual ones", () => {
  const channels: ObsMonitorChannel[] = [
    { id: 0, name: "Teams chat", kind: "group", all_alerts: true, enabled: true },
    { id: 1, name: "On-call", kind: "pagerduty", all_alerts: false, enabled: true },
    { id: 2, name: "Mail", kind: "email", all_alerts: false, enabled: false },
  ];
  assert.equal(monitorDestination([], channels), "Teams chat");
  assert.equal(monitorDestination([1, 2], channels), "On-call, Mail (off)");
  assert.equal(monitorDestination([9], channels), "Teams chat");
  assert.match(monitorDestination(undefined, []), /Nowhere/);
});
