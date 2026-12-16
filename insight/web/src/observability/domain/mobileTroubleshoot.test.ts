import assert from "node:assert/strict";
import type { ObsMobileEvent } from "../api/observability.ts";
import { callSummary, deviceAt, endingOf, eventFacts, exitReason, firstFailure, isFailedCall, offlineRanges } from "./mobileTroubleshoot.ts";

const ev = (ms: number, kind: string, over: Partial<ObsMobileEvent> = {}): ObsMobileEvent & { ms: number } =>
  ({ time: new Date(ms).toISOString(), app: "sam", kind, session: "s", screen: "Sales", message: "", trace_id: "", ms, ...over });

{
  const facts = Object.fromEntries(eventFacts(ev(1, "request", { detail: "query GetOrders", status: 200, duration_ms: 4200, trace_id: "0af7651916cd43dd8448eb211c80319c",
    fields: { graphql_outcome: "error", graphql_error_code: "FORBIDDEN", network_type: "cellular", response_size: "2048", first_party: "true" } })));
  assert.equal(facts.Took, "4.2 s");
  assert.equal(facts.GraphQL, "error FORBIDDEN", "a GraphQL error behind HTTP 200 is named");
  assert.equal(facts.Response, "2 KB");
  assert.equal(facts.Network, "Cellular");
  assert.equal(facts["Backend trace"], "0af7651916cd43dd", "a call with a trace links to the backend");
  assert.ok(!("Failure" in facts), "empty facts are left out");
}

assert.equal(exitReason("low_memory"), "Killed by the system for memory (out of memory)");
assert.equal(exitReason("something_new"), "something new", "an unknown reason still reads");
assert.ok(isFailedCall(ev(1, "request", { status: 503 })));
assert.ok(isFailedCall(ev(1, "request", { status: 200, fields: { graphql_outcome: "error" } })));
assert.ok(!isFailedCall(ev(1, "request", { status: 200 })));

{
  const events = [
    ev(1000, "vitals", { fields: { battery_level: "12", battery_charging: "false", thermal: "severe", memory_available_mb: "180", memory_low: "true" } }),
    ev(2000, "screen"), ev(3000, "action", { fields: { action_target: "Submit" } }),
    ev(4000, "network", { fields: { network_online: "false" } }),
    ev(5000, "request", { detail: "POST /orders", status: 0, fields: { error_type: "UnknownHostException" } }),
    ev(9000, "network", { fields: { network_online: "true", network_type: "wifi", offline_ms: "5000" } }),
    ev(9500, "error", { message: "The network connection was lost." }),
    ev(9800, "exit", { fields: { exit_reason: "low_memory" } }),
  ];
  const device = deviceAt(events, 5000);
  assert.equal(device.battery, "12%");
  assert.equal(device.heat, "severe");
  assert.equal(device.memoryFree, "180 MB");
  assert.equal(device.lowMemory, true);
  assert.equal(device.network, "Offline", "the newest network event wins");
  assert.equal(deviceAt(events, 9000).network, "Wi-Fi");

  assert.deepEqual(offlineRanges(events, 10_000), [[4000, 9000]], "offline from the drop to the return");
  assert.deepEqual(offlineRanges([ev(9000, "network", { fields: { network_online: "true", offline_ms: "3000" } })], 10_000), [[6000, 9000]], "a return alone says how long it was off");
  assert.deepEqual(offlineRanges([ev(4000, "network", { fields: { network_online: "false" } })], 10_000), [[4000, 10_000]], "still offline at the end");

  const first = firstFailure(events)!;
  assert.equal(first.event.ms, 5000, "a failed call with no response is the first failure");
  assert.deepEqual(first.before.map((e) => e.kind), ["screen", "action"], "what the user did just before it");
  assert.equal(first.device.network, "Offline");
  assert.equal(firstFailure([ev(1, "screen")]), null);

  assert.deepEqual(endingOf(events), { text: "Killed by the system for memory (out of memory)", tone: "bad" });
  assert.deepEqual(endingOf([ev(1, "crash", { detail: "NullPointerException" })]), { text: "Crashed: NullPointerException", tone: "bad" });
  assert.equal(endingOf([ev(1, "screen")]), null);
}

{
  const s = callSummary([ev(1, "request", { duration_ms: 100 }), ev(2, "request", { duration_ms: 3500, status: 500, detail: "GET /slow" }), ev(3, "request", { duration_ms: 300 }), ev(4, "screen")]);
  assert.deepEqual({ calls: s.calls, failed: s.failed, slow: s.slow, p50: s.p50, worst: s.worst?.detail }, { calls: 3, failed: 1, slow: 1, p50: 300, worst: "GET /slow" });
}
