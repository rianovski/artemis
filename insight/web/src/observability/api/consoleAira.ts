import api from "../../utils/api";
import { PENDING_HEADER, STALE_AGE_HEADER, markPending, markStaleAge } from "../domain/staleAge.ts";

// The module's one way to the Artemis Insight API: the app's own axios client, so a
// request carries the session's access token and an expired token is
// refreshed (or the user sent to /login) the same way as every other page.
// Paths are written in full ("/api/v1/observability/..."); the client adds
// "/api" itself.
export async function apiRequest<T>(url: string, init?: RequestInit): Promise<T> {
  const path = url.startsWith("/api/") ? url.slice(4) : url;
  const body = init?.body;
  let data: unknown = undefined;
  if (typeof body === "string" && body !== "") {
    try { data = JSON.parse(body); } catch { data = body; }
  }
  const headers: Record<string, string> = {};
  if (init?.headers && !(init.headers instanceof Headers) && !Array.isArray(init.headers)) Object.assign(headers, init.headers);
  try {
    const response = await api.request({ url: path, method: (init?.method ?? "GET") as string, data, headers, signal: init?.signal ?? undefined });
    // An older answer served while the server reads a newer one carries its
    // age; a part of an answer still being read says so.
    markStaleAge(response.data, response.headers?.[STALE_AGE_HEADER]);
    markPending(response.data, response.headers?.[PENDING_HEADER]);
    return response.data as T;
  } catch (reason) {
    const answer = (reason as { response?: { data?: unknown } }).response?.data;
    const message = answer && typeof answer === "object" && "error" in answer && typeof (answer as { error: unknown }).error === "string"
      ? (answer as { error: string }).error : "API request failed";
    throw new Error(message);
  }
}

/** A file from the Artemis Insight API (a download), with the session's token. */
export async function apiBlob(url: string): Promise<Blob> {
  const path = url.startsWith("/api/") ? url.slice(4) : url;
  try {
    const response = await api.request({ url: path, method: "GET", responseType: "blob" });
    return response.data as Blob;
  } catch (reason) {
    const answer = (reason as { response?: { data?: unknown } }).response?.data;
    let message = "Download failed";
    if (answer instanceof Blob) {
      try { message = (JSON.parse(await answer.text()) as { error?: string }).error ?? message; } catch { /* not JSON */ }
    }
    throw new Error(message);
  }
}
