import assert from "node:assert/strict";
import { isUnnamedOperation, longPollNote, operationLabel } from "./observabilityOperations.ts";

assert.equal(operationLabel("POST", "POST (path not captured)"), "POST (path not captured)");
assert.equal(operationLabel("GET /a", undefined), "GET /a");
assert.equal(operationLabel("GET /a", ""), "GET /a");
assert.equal(isUnnamedOperation("POST", "POST (path not captured)"), true);
assert.equal(isUnnamedOperation("GET /a", "GET /a"), false);
assert.equal(longPollNote({ long_poll: false }), null);
assert.match(longPollNote({ long_poll: true, long_poll_reason: "shape" })!.title, /fixed wait/);
assert.match(longPollNote({ long_poll: true, long_poll_reason: "name" })!.title, /by design/);
