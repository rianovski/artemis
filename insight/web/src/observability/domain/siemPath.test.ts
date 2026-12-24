import assert from "node:assert/strict";
import test from "node:test";
import type { ObsSiemPath, ObsSiemSignal } from "../api/observability.ts";
import { moveText, pathLinks, pathSteps, pathTitle, span } from "./siemPath.ts";

const time = (min: number) => new Date(Date.UTC(2026, 11, 24, 10, min)).toISOString();
const signal = (id: number, min: number) => ({ id, first_seen: time(min), last_seen: time(min + 1) }) as ObsSiemSignal;
const target = (key: string, name: string, min: number, signals: number[]) => ({ key, kind: "host" as const, namespace: "", name, severity: "high", from: time(min), to: time(min + 5), signals });
const path: ObsSiemPath = {
  severity: "high", from: time(0), to: time(40), sources: [],
  targets: [target("shop/web", "web", 0, [1, 2, 5]), target("/vm", "vm", 20, [3, 4])],
  moves: [{ from: "shop/web", to: "/vm", evidence: "node", detail: "10.20.4.17", at: time(25) }],
};
const signals = [signal(1, 0), signal(2, 6), signal(3, 20), signal(4, 25), signal(5, 23)];

test("a path's signals are numbered in the order they first fired, whatever target they are on", () => {
  const steps = pathSteps(path, signals);
  assert.deepEqual(steps.map((s) => [s.n, s.signal.id, s.lane, s.after]), [[1, 1, 0, 0], [2, 2, 0, 360], [3, 3, 1, 840], [4, 5, 0, 180], [5, 4, 1, 120]]);
});

test("a move leaves from the last signal before it and lands on the one that shows it", () => {
  const [link] = pathLinks(path, pathSteps(path, signals));
  assert.deepEqual([link.from.signal.id, link.to.signal.id], [5, 4]);
  // Signals the answer left out draw no line to nowhere.
  assert.deepEqual(pathLinks(path, pathSteps(path, signals.slice(0, 2))), []);
});

test("the title and the reason read as sentences", () => {
  assert.equal(pathTitle(path, pathSteps(path, signals)), "web to vm in 20 min");
  const erp = { ...path, targets: [{ ...target("azure.shop/erp", "erp", 0, [1]), kind: "cloud" as const }, target("/erp", "erp", 4, [2])] };
  assert.equal(pathTitle(erp, pathSteps(erp, signals)), "Azure to erp in 4 min");
  assert.equal(moveText(path.moves[0], path.targets), "Came from 10.20.4.17, the node web runs on. Other pods on that node share the address.");
  const db = { ...target("db:/erp-db", "erp-db", 9, [3]), kind: "database" as const }, move = (from: string, to: string, evidence: string) => ({ from, to, evidence, detail: "10.20.4.30", at: time(9) });
  assert.equal(moveText(move("/vm", db.key, "login"), [path.targets[1], db]), "Came from 10.20.4.30, the address of vm.");
  assert.equal(moveText(move(db.key, "/vm", "machine"), [path.targets[1], db]), "Is the server under the database erp-db.");
  assert.equal(moveText(move("/vm", db.key, "machine"), [path.targets[1], db]), "Is the database on vm.");
  assert.deepEqual([45, 360, 7800, 7200, 97200].map(span), ["45 s", "6 min", "2 h 10 min", "2 h", "1 d 3 h"]);
});
