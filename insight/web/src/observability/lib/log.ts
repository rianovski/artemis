/**
 * Browser-side logging.
 *
 * The app had none, so a failed request was a message in a panel and nothing
 * else: no route, no status, and nothing at all when the failure happened
 * outside a view. What is written here goes to the browser console, which is
 * what somebody sitting with the user actually has.
 *
 * The same rule as the server applies. A bearer token travels on every request
 * this app makes, so nothing here ever records a header, a request body, or a
 * query string — a path names a route, a query string is whatever was put in
 * it.
 */

export interface WebLogSink {
  warn(message: string, detail: Record<string, unknown>): void;
  error(message: string, detail: Record<string, unknown>): void;
}

const prefix = "[console]";

const consoleSink: WebLogSink = {
  warn: (message, detail) => console.warn(prefix, message, detail),
  error: (message, detail) => console.error(prefix, message, detail),
};

let sink: WebLogSink = consoleSink;

/** Redirects logging, for tests. Returns the sink it replaced. */
export function setLogSink(next: WebLogSink): WebLogSink {
  const previous = sink;
  sink = next;
  return previous;
}

/**
 * The path a URL names, without its query string.
 *
 * A relative URL is the normal case here — every call is to `/api/...` — and a
 * URL that cannot be parsed at all is cut at the first `?` rather than being
 * passed through whole, so an unparseable one cannot smuggle a query string in.
 */
export function pathOf(url: string): string {
  try {
    return new URL(url, "http://placeholder.invalid").pathname;
  } catch {
    return url.split("?")[0];
  }
}

/** A response the app could not use. */
export function logRequestFailure(method: string, url: string, status: number): void {
  const detail = { method, path: pathOf(url), status };
  if (status >= 500) sink.error("request failed", detail);
  else sink.warn("request refused", detail);
}

/**
 * Whether the page is being left (reload, close, a link to another page). The
 * browser then cancels every request still running, and each would otherwise
 * be reported as "could not be sent" though nothing failed: the person left.
 */
let leaving = false;
let leavingReset: ReturnType<typeof setTimeout> | undefined;

/** A request that never got a response: offline, DNS, TLS, a cancelled fetch. */
export function logRequestError(method: string, url: string, reason: unknown): void {
  if (leaving) return;
  sink.error("request could not be sent", {
    method, path: pathOf(url),
    reason: reason instanceof Error ? `${reason.name}: ${reason.message}` : String(reason),
  });
}

/** Something nobody caught. This is the white-screen case. */
export function logUncaught(kind: string, reason: unknown): void {
  sink.error("uncaught", {
    kind,
    reason: reason instanceof Error ? `${reason.name}: ${reason.message}` : String(reason),
  });
}

/**
 * Installs handlers for what no view will catch. Returns a function that
 * removes them again, which is what a test needs and what a hot reload wants.
 */
export function installGlobalErrorLogging(target: EventTarget = window): () => void {
  const onError = (event: Event) => {
    const detail = event as ErrorEvent;
    logUncaught("error", detail.error ?? detail.message ?? "unknown");
  };
  const onRejection = (event: Event) => {
    logUncaught("unhandledrejection", (event as PromiseRejectionEvent).reason);
  };
  // beforeunload comes before the browser cancels the page's requests. A leave
  // that is called off (a "leave this page?" answered no) clears itself, since
  // a page that really goes never runs the timer; pageshow covers the back cache.
  const onLeave = () => {
    leaving = true;
    clearTimeout(leavingReset);
    leavingReset = setTimeout(() => { leaving = false; }, 3000);
  };
  const onShow = () => { leaving = false; clearTimeout(leavingReset); };
  target.addEventListener("error", onError);
  target.addEventListener("unhandledrejection", onRejection);
  target.addEventListener("beforeunload", onLeave);
  target.addEventListener("pagehide", onLeave);
  target.addEventListener("pageshow", onShow);
  return () => {
    target.removeEventListener("error", onError);
    target.removeEventListener("unhandledrejection", onRejection);
    target.removeEventListener("beforeunload", onLeave);
    target.removeEventListener("pagehide", onLeave);
    target.removeEventListener("pageshow", onShow);
    onShow();
  };
}
