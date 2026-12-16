import assert from "node:assert/strict";
import test from "node:test";
import { ago, isPending, markPending, markStaleAge, staleAgeOf } from "./staleAge.ts";

test("an answer sent with an age is that old; one without is fresh", () => {
  const older = { issues: [] };
  markStaleAge(older, "10800");
  assert.equal(staleAgeOf(older), 10_800);
  assert.equal(staleAgeOf({ issues: [] }), 0);
  assert.equal(staleAgeOf(null), 0);
  assert.equal(staleAgeOf("text"), 0);
});

test("a page that combines answers is as old as its oldest one", () => {
  const hour = { lines: [] };
  const day = { series: [] };
  markStaleAge(hour, 3_600);
  markStaleAge(day, "86400");
  assert.equal(staleAgeOf([hour, { fresh: true }, day]), 86_400);
  assert.equal(staleAgeOf({ logs: hour, facets: { fresh: true } }), 3_600);
});

test("a page that keeps one part of an answer still knows its age", () => {
  const answer = { items: [{ id: 1 }], total: 1, window: { from: 0 } };
  markStaleAge(answer, "600");
  assert.equal(staleAgeOf(answer.items), 600);
  assert.equal(staleAgeOf(answer.window), 600);
  const rows = [{ id: 1 }];
  markStaleAge(rows, "600");
  assert.equal(staleAgeOf(rows), 600);
  assert.equal(staleAgeOf(rows[0]), 0);
});

test("a missing or broken age header leaves the answer fresh", () => {
  for (const header of [undefined, null, "", "soon", "-5", "0"]) {
    const answer = {};
    markStaleAge(answer, header);
    assert.equal(staleAgeOf(answer), 0, String(header));
  }
});

test("ages read as a reader says them", () => {
  assert.equal(ago(2), "just now");
  assert.equal(ago(40), "40s ago");
  assert.equal(ago(12 * 60), "12m ago");
  assert.equal(ago(3 * 3600 + 5), "3h ago");
  assert.equal(ago(50 * 3600), "2d ago");
});

test("an answer sent as a part of one still being read is pending, and so is a page combining it", () => {
  const soFar = { sources: [{ key: "hosts" }] };
  markPending(soFar, "1");
  assert.equal(isPending(soFar), true);
  assert.equal(isPending(soFar.sources), true);
  assert.equal(isPending([{ whole: true }, soFar]), true);
  assert.equal(isPending({ health: soFar }), true);
  const whole = { sources: [] };
  markPending(whole, undefined);
  markPending({ other: true }, "0");
  assert.equal(isPending(whole), false);
  assert.equal(isPending(null), false);
  assert.equal(isPending("text"), false);
});

