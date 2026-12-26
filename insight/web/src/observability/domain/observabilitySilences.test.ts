import assert from "node:assert/strict";
import { test } from "node:test";
import { emptySilence, fromLocalField, monitorSilence, silenceProblem, silenceSchedule, silenceScope, silenceTarget, silenceToSave, toLocalField } from "./observabilitySilences.ts";

const now = Date.parse("2026-12-26T03:00:20Z");
const nights = { ...emptySilence(true, now), name: "Nights", timezone: "Asia/Jakarta" };

test("a new silence is the next hour, or every night", () => {
  const once = emptySilence(false, now);
  assert.equal(once.starts_at, "2026-12-26T03:00:00.000Z");
  assert.equal(once.ends_at, "2026-12-26T04:00:00.000Z");
  assert.equal(silenceSchedule(nights), "Every day, 22:00 to 07:00 the next day (Asia/Jakarta)");
  assert.equal(silenceSchedule({ ...nights, days: [5, 1, 2, 3, 4], from: "12:00", to: "13:00" }), "Weekdays, 12:00 to 13:00 (Asia/Jakarta)");
  assert.equal(silenceSchedule({ ...nights, days: [0, 2] }), "Tue, Sun, 22:00 to 07:00 the next day (Asia/Jakarta)");
});

test("it says what is missing", () => {
  assert.equal(silenceProblem(nights, "everything", now), "");
  assert.match(silenceProblem({ ...nights, name: " " }, "everything", now), /what it is for/);
  assert.match(silenceProblem(nights, "service", now), /service/);
  assert.match(silenceProblem(nights, "monitor", now), /monitor/);
  assert.match(silenceProblem({ ...nights, days: [] }, "everything", now), /day/);
  const once = { ...emptySilence(false, now), name: "x" };
  assert.match(silenceProblem({ ...once, ends_at: once.starts_at }, "everything", now), /after the start/);
  assert.match(silenceProblem(once, "everything", now + 7200000), /past/);
});

test("only the chosen target is saved", () => {
  const s = { ...nights, service: "orders ", host: "node-1", monitor_id: 4, labels: { namespace: "a" } };
  const saved = silenceToSave(s, "service");
  assert.deepEqual([saved.service, saved.host, saved.monitor_id, saved.labels], ["orders", "", 0, {}]);
  assert.equal(silenceTarget(saved), "service");
  assert.equal(silenceScope(saved, []), "Service orders");
  assert.equal(silenceScope(silenceToSave(s, "monitor"), [{ id: 4, name: "Errors" }]), "Monitor Errors");
  assert.equal(silenceScope(silenceToSave(s, "everything"), []), "Everything in this workspace");
});

test("editing keeps the other conditions while the target stays", () => {
  const before = { ...nights, service: "orders", host: "node-1" };
  assert.equal(silenceToSave({ ...before, service: "billing" }, "service", before).host, "node-1");
  assert.equal(silenceToSave(before, "host", before).service, "");
});

test("a monitor counts as silenced when all that is wrong with it is", () => {
  const g = (status: "ok" | "critical", silenced_by?: string) => ({ group: "g", status, value: 1, since: "", silenced_by });
  assert.equal(monitorSilence({ groups: [g("critical", "deploy"), g("ok")] }), "deploy");
  assert.equal(monitorSilence({ groups: [g("critical", "deploy"), g("critical")] }), "");
  assert.equal(monitorSilence({ groups: [g("ok", "deploy")] }), "");
});

test("a date field keeps the instant", () => {
  assert.equal(fromLocalField(toLocalField("2026-12-26T03:00:00.000Z")), "2026-12-26T03:00:00.000Z");
  assert.equal(fromLocalField(""), null);
});
