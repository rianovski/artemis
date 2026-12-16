// The live stream (GET /api/v1/observability/live, api/internal/observability/
// httpapi/observability_live.go): server-sent beats that tell an open page
// when to re-read. Parsing and back-off live here, apart from React, so they
// are tested with node --test.

export type LiveEvent = { event: string; data: string };

/**
 * Reads server-sent events from text that arrives in pieces. feed() takes the
 * next piece and returns the events it completed; a piece may end anywhere,
 * even inside a line. Comments (": ping") and fields other than event, data
 * and retry are skipped.
 */
export function createSseParser() {
  let buffer = "";
  let event = "";
  let data: string[] = [];
  let retry: number | null = null;
  const feed = (chunk: string): LiveEvent[] => {
    buffer += chunk;
    const done: LiveEvent[] = [];
    for (;;) {
      const end = buffer.search(/\r\n|\r|\n/);
      if (end < 0) break;
      // A lone \r at the end may be the first half of \r\n: wait for more.
      if (buffer[end] === "\r" && end === buffer.length - 1) break;
      const line = buffer.slice(0, end);
      buffer = buffer.slice(end + (buffer.startsWith("\r\n", end) ? 2 : 1));
      if (line === "") {
        if (data.length > 0 || event !== "") done.push({ event: event || "message", data: data.join("\n") });
        event = "";
        data = [];
        continue;
      }
      if (line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon < 0 ? line : line.slice(0, colon);
      let value = colon < 0 ? "" : line.slice(colon + 1);
      if (value.startsWith(" ")) value = value.slice(1);
      if (field === "event") event = value;
      else if (field === "data") data.push(value);
      else if (field === "retry" && /^\d+$/.test(value)) retry = Number(value);
    }
    return done;
  };
  return { feed, retry: () => retry };
}

/** The first wait before a lost stream is opened again, and the longest. */
export const STREAM_RETRY_MS = 2_000;
export const STREAM_RETRY_MAX_MS = 60_000;

/**
 * How long to wait before opening the stream again after failures in a row:
 * doubling from the server's retry hint, at most a minute, with up to a
 * fifth of jitter so tabs that lost the stream together do not return
 * together. random is injectable for tests.
 */
export function streamRetryDelay(failures: number, hintMs: number | null = null, random: () => number = Math.random) {
  const base = Math.max(STREAM_RETRY_MS, hintMs ?? 0);
  const delay = Math.min(STREAM_RETRY_MAX_MS, base * 2 ** Math.max(0, failures - 1));
  return Math.round(delay * (1 - 0.2 * random()));
}

/**
 * A stream answer the page should stop trying for this visit and poll on its
 * own timer instead: an API without the route (404), or one that refuses
 * the request as it stands. A 503 (too many streams) or a network failure is
 * worth trying again later.
 */
export function streamGivesUp(status: number) {
  return status === 400 || status === 401 || status === 403 || status === 404 || status === 405;
}
