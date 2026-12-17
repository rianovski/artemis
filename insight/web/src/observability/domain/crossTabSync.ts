/**
 * Cross-tab data sync. A view loads its data when it opens, so a change saved
 * in one tab was invisible in the other tabs of the same browser until they
 * were reloaded by hand. Every successful write now announces itself on a
 * BroadcastChannel; the other tabs mark their data stale and re-load the open
 * page the next time the user looks at them (see App's data epoch).
 */

export const DATA_CHANNEL_NAME = "artemis-data";

export type DataChangeMessage = { type: "data-changed"; method: string; path: string; at: number };

// Writes that change only the caller's own session, not shared data.
const SESSION_PATHS = ["/api/login", "/api/logout", "/api/auth/", "/api/session"];
// POSTs that only read (queries, chats, previews) or record telemetry: they
// change nothing another tab shows, so they must not make it re-load.
const READ_ONLY_POST = /\/(chat|query|search|preview|explain|parse|validate|estimate|suggestions?|rca-suggestions|metrics-query|db-query|cost-preview|proposal-preview|lookups|ping|heartbeat|telemetry|track|ingest|v1)(\/|$)/;

/** Whether a finished request changed shared data other tabs may be showing. */
export function isDataMutation(method: string | undefined, url: string, status: number): boolean {
  const verb = (method ?? "GET").toUpperCase();
  if (verb === "GET" || verb === "HEAD" || verb === "OPTIONS") return false;
  if (status < 200 || status >= 300) return false;
  const path = pathOf(url);
  if (!path.startsWith("/api/")) return false;
  if (SESSION_PATHS.some((prefix) => path === prefix || path.startsWith(prefix.endsWith("/") ? prefix : `${prefix}/`))) return false;
  return !(verb === "POST" && READ_ONLY_POST.test(path));
}

function pathOf(url: string): string {
  try { return new URL(url, "http://local").pathname; } catch { return url.split("?")[0] ?? url; }
}

type ChannelLike = { postMessage(message: unknown): void; close(): void; onmessage: ((event: { data: unknown }) => void) | null };
type ChannelFactory = (name: string) => ChannelLike | null;

const browserChannel: ChannelFactory = (name) => typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(name) as unknown as ChannelLike;

let sender: ChannelLike | null | undefined;

/** Fired on this window when this tab itself saved a change. */
export const LOCAL_WRITE_EVENT = "artemis:local-write";

/** Tells the other tabs that a write succeeded. Never throws. */
export function announceDataChange(method: string | undefined, url: string, factory: ChannelFactory = browserChannel): void {
  try {
    if (sender === undefined) sender = factory(DATA_CHANNEL_NAME);
    sender?.postMessage({ type: "data-changed", method: (method ?? "POST").toUpperCase(), path: pathOf(url), at: Date.now() } satisfies DataChangeMessage);
    if (typeof window !== "undefined") window.dispatchEvent(new Event(LOCAL_WRITE_EVENT));
  } catch { /* sync is a convenience; the write itself already succeeded */ }
}

/** Calls onChange for every write another tab announces. Returns the unsubscribe. */
export function subscribeToDataChanges(onChange: (message: DataChangeMessage) => void, factory: ChannelFactory = browserChannel): () => void {
  let channel: ChannelLike | null = null;
  try { channel = factory(DATA_CHANNEL_NAME); } catch { channel = null; }
  if (!channel) return () => undefined;
  channel.onmessage = (event) => {
    const data = event.data as Partial<DataChangeMessage> | null;
    if (data?.type === "data-changed") onChange(data as DataChangeMessage);
  };
  return () => { if (channel) { channel.onmessage = null; channel.close(); } };
}

/**
 * Whether a stale tab can re-load now without losing what the user is doing:
 * it must be visible (the window's active tab), with no dialog open and no field being typed in.
 */
export function canRefreshNow(doc: Pick<Document, "visibilityState" | "querySelector" | "activeElement">): boolean {
  if (doc.visibilityState !== "visible") return false;
  if (doc.querySelector('[role="dialog"]:not(.obs-sidepanel), dialog[open], .modal-overlay, .modal-backdrop')) return false;
  const active = doc.activeElement as (Element & { isContentEditable?: boolean }) | null;
  if (active && (["INPUT", "TEXTAREA", "SELECT"].includes(active.tagName) || active.isContentEditable)) return false;
  return true;
}
