import { test } from "node:test";
import assert from "node:assert/strict";
import { normalLevel, readLogLine } from "./observabilityLogLine.ts";

test("a JSON line reads as its message with its own level", () => {
  const v = readLogLine("unknown", '{"time":"2026-11-11T06:00:00Z","level":"warn","msg":"queue is slow","queue":"orders"}');
  assert.deepEqual(v, { level: "warn", inferred: true, message: "queue is slow", fields: 2 });
  assert.equal(readLogLine("", '{"@l":"Error","@mt":"Payment {Id} failed","Id":4}').level, "error");
  assert.equal(readLogLine("", '{"log":{"level":"info"},"message":"ok"}').level, "info");
  assert.equal(readLogLine("", '{"level":50,"msg":"pino"}').level, "error");
});

test("Loki's level wins when it knows one", () => {
  assert.deepEqual(readLogLine("error", '{"level":"info","msg":"x"}').level, "error");
  assert.equal(readLogLine("error", "boom").inferred, false);
});

test("a plain line's level comes from the text", () => {
  assert.equal(readLogLine("unknown", "2026-11-11 06:00:00 ERROR [main] failed to connect").level, "error");
  assert.equal(readLogLine("unknown", "info: Microsoft.Hosting.Lifetime[0] Now listening").level, "info");
  assert.equal(readLogLine("unknown", "fail: Microsoft.AspNetCore[1] Unhandled").level, "error");
  assert.equal(readLogLine("unknown", "E1111 06:29:05.123456 1 reflector.go:1] watch failed").level, "error");
  assert.equal(readLogLine("unknown", 'ts=1 level=warn msg="slow"').level, "warn");
  assert.equal(readLogLine("unknown", "GET /healthz 200").level, "");
  // A word inside a name is not a level.
  assert.equal(readLogLine("unknown", "ErrorBoundary rendered").level, "");
});

test("not-JSON braces stay as they are", () => {
  const v = readLogLine("", "{not json}");
  assert.equal(v.message, "{not json}");
  assert.equal(v.fields, 0);
});

test("levels are spelled one way", () => {
  assert.equal(normalLevel("WARNING"), "warn");
  assert.equal(normalLevel("Information"), "info");
  assert.equal(normalLevel("3"), "error");
  assert.equal(normalLevel("something"), "");
});

test("a JSON access log reads as its request", () => {
  const v = readLogLine("unknown", '{"time":"t","id":"","remote_ip":"10.0.0.1","host":"h:8080","method":"GET","uri":"/api/v1/namespaces?x=1","user_agent":"ua","status":200,"error":"","latency":1234567,"latency_human":"1.23ms","bytes_in":0,"bytes_out":12}');
  assert.equal(v.message, "GET /api/v1/namespaces → 200 · 1.23ms");
  assert.equal(v.level, "info");
  assert.equal(v.inferred, true);
  assert.equal(v.fields, 9);
  assert.equal(readLogLine("", '{"method":"post","path":"/x","status":503,"latency":25000000}').message, "POST /x → 503 · 25 ms");
  assert.equal(readLogLine("", '{"method":"post","path":"/x","status":503}').level, "error");
  assert.equal(readLogLine("", '{"method":"GET","path":"/x","status":404}').level, "warn");
  // Without a status it is not an access log.
  assert.equal(readLogLine("", '{"method":"GET","path":"/x"}').message, '{"method":"GET","path":"/x"}');
});
