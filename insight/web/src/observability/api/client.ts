import { logRequestError, logRequestFailure } from "../lib/log.ts";
import { announceDataChange, isDataMutation } from "../domain/crossTabSync.ts";
import { createSessionStore, type SessionStore, type StorageLike } from "../session/storage.ts";

export type FetchLike = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
export type ScheduleLike = (callback: () => void, delayMs: number) => unknown;

export interface ApiClientOptions {
  fetchImpl: FetchLike;
  session?: SessionStore;
  storage?: StorageLike;
  onSessionExpired?: () => void;
  schedule?: ScheduleLike;
  redirectToLogin?: () => void;
}

export interface ApiClient {
  authorizedFetch(url: string, options?: RequestInit): Promise<Response>;
}

/**
 * The compatibility boundary for all API calls. The 401 behavior mirrors the
 * legacy authorizedFetch: clear a real stale session, notify once, and defer
 * navigation to /login by 1200ms. Guest mode is never cleared by this path.
 */
export function createApiClient({
  fetchImpl,
  session,
  storage,
  onSessionExpired = () => undefined,
  schedule = (callback, delayMs) => globalThis.setTimeout(callback, delayMs),
  redirectToLogin = () => {
    if (typeof window !== "undefined") window.location.href = "/login";
  },
}: ApiClientOptions): ApiClient {
  const sessionStore = session ?? createSessionStore(storage);
  let handlingExpiredSession = false;

  return {
    async authorizedFetch(url, options = {}) {
      if (!options.headers) options.headers = {};
      const token = sessionStore.readToken();
      if (token) {
        if (options.headers instanceof Headers) {
          options.headers.set("Authorization", `Bearer ${token}`);
        } else if (Array.isArray(options.headers)) {
          const headers = new Headers(options.headers);
          headers.set("Authorization", `Bearer ${token}`);
          options.headers = headers;
        } else {
          // Preserve the in-place mutation used by legacy plain-object callers.
          (options.headers as Record<string, string>)["Authorization"] = `Bearer ${token}`;
        }
      }
      // Reads always go to the server: a copy kept by the browser or a proxy
      // would show a new tab data that another tab has since changed.
      const method = (options.method ?? "GET").toUpperCase();
      if (options.cache === undefined && (method === "GET" || method === "HEAD")) options.cache = "no-store";
      let response: Response;
      try {
        response = await fetchImpl(url, options);
      } catch (reason) {
        // A request that never got a response is invisible otherwise: the view
        // shows "unavailable" and nothing says whether the network, the origin
        // or the request itself was the problem.
        logRequestError(options.method ?? "GET", url, reason);
        throw reason;
      }
      if (!response.ok) {
        logRequestFailure(options.method ?? "GET", url, response.status);
      }
      // Let this browser's other tabs know shared data changed (domain/crossTabSync).
      if (isDataMutation(method, url, response.status)) announceDataChange(method, url);
      if (response.status === 401 && token && token !== "guest_mode" && !handlingExpiredSession) {
        handlingExpiredSession = true;
        sessionStore.clear();
        onSessionExpired();
        schedule(() => redirectToLogin(), 1200);
      }
      return response;
    },
  };
}
