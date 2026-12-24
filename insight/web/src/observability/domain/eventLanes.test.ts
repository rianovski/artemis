import assert from "node:assert/strict";
import type { ObsEvent } from "../api/observability.ts";
import { eventLanes, firstTrouble, subjectOf } from "./eventLanes.ts";

const event = (at: number, e: Partial<ObsEvent>): ObsEvent => ({ time: new Date(at * 1000).toISOString(), kind: "anomaly", severity: "warn", title: "", detail: "", service: "", ...e });

assert.equal(subjectOf(event(0, { service: "payments", pod: "x-1" })), "payments");
assert.equal(subjectOf(event(0, { pod: "orders-api-6c8d97b5f4-x2kfp" })), "orders-api");
assert.equal(subjectOf(event(0, { kind: "k8s", title: "Deployment payments ScalingReplicaSet" })), "payments");
assert.equal(subjectOf(event(0, { kind: "k8s", title: "ReplicaSet payments-6c8d97b5f4 FailedCreate" })), "payments");
assert.equal(subjectOf(event(0, { kind: "synthetic_down", title: "checkout-api failed" })), "checkout-api");
assert.equal(subjectOf(event(0, { kind: "restart", namespace: "orders" })), "orders");

const deploy = event(100, { kind: "deploy", severity: "info", service: "payments" });
const list = [event(900, { service: "orders" }), event(905, { service: "orders", severity: "bad" }), event(400, { kind: "restart", service: "payments" }), deploy, event(50, { kind: "k8s", severity: "info", title: "Node n1 Ready" })];
const { lanes, left } = eventLanes(list, 0, 1000);
assert.deepEqual(lanes.map((l) => [l.name, l.events, l.marks.length]), [["n1", 1, 1], ["payments", 2, 2], ["orders", 2, 1]], "first mover on top");
assert.equal(lanes[2].marks[0].lead.severity, "bad");
assert.equal(left, 0);
const cut = eventLanes(list, 0, 1000, 2);
assert.deepEqual(cut.lanes.map((l) => l.name), ["payments", "orders"], "the lane without trouble goes first");
assert.equal(cut.left, 1);
assert.deepEqual(eventLanes(list, 5000, 6000).lanes, []);

assert.deepEqual(firstTrouble(list), { trouble: list[2], release: deploy, seconds: 300 });
assert.equal(firstTrouble(list, 60)!.release, undefined, "too long before");
assert.equal(firstTrouble([deploy, event(200, {})]), null, "an anomaly has no start");
