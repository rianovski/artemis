import assert from "node:assert/strict";
import test from "node:test";
import { STREAM_RETRY_MAX_MS, createSseParser, streamGivesUp, streamRetryDelay } from "./liveStream.ts";

test("events are read whole, however the text is cut", () => {
  const text = "retry: 5000\nevent: hello\ndata: {\"every\":5000}\n\n: ping\n\nevent: beat\r\ndata: {\"seq\":1}\r\n\r\n";
  for (let cut = 1; cut < text.length; cut++) {
    const parser = createSseParser();
    const events = [...parser.feed(text.slice(0, cut)), ...parser.feed(text.slice(cut))];
    assert.deepEqual(events, [{ event: "hello", data: "{\"every\":5000}" }, { event: "beat", data: "{\"seq\":1}" }], `cut at ${cut}`);
    assert.equal(parser.retry(), 5000);
  }
});

test("an event waits for its blank line, and lines of data join", () => {
  const parser = createSseParser();
  assert.deepEqual(parser.feed("data: a\ndata: b\n"), []);
  assert.deepEqual(parser.feed("\n"), [{ event: "message", data: "a\nb" }]);
});

test("comments and unknown fields are skipped", () => {
  const parser = createSseParser();
  assert.deepEqual(parser.feed(": ping\n\nid: 4\nfoo\n\n"), []);
  assert.equal(parser.retry(), null);
});

test("a lost stream waits longer each time, at most a minute", () => {
  const none = () => 0;
  assert.equal(streamRetryDelay(1, null, none), 2_000);
  assert.equal(streamRetryDelay(2, null, none), 4_000);
  assert.equal(streamRetryDelay(1, 5_000, none), 5_000);
  assert.equal(streamRetryDelay(20, 5_000, none), STREAM_RETRY_MAX_MS);
  // Jitter only shortens, by at most a fifth.
  assert.equal(streamRetryDelay(1, null, () => 1), 1_600);
});

test("an API without the stream is not asked again; a busy one is", () => {
  assert.equal(streamGivesUp(404), true);
  assert.equal(streamGivesUp(403), true);
  assert.equal(streamGivesUp(503), false);
  assert.equal(streamGivesUp(502), false);
});
