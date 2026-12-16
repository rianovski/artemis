import { useCallback, useEffect, useState } from "react";

// Observability keeps what is on screen in the address (workspace, range,
// view, service, endpoint, trace and the open view's filter), so a link sent
// to Teams opens the same thing. The menu parameter is the app's own and is
// never touched here. Filters live under "f.<name>" as JSON and belong to the
// view that wrote them; changing view drops them.

const FILTER_PREFIX = "f.";

export function urlParams(): URLSearchParams {
  return new URLSearchParams(window.location.search);
}

/** Writes changes into the address; null or "" removes a parameter. */
export function writeUrl(changes: Record<string, string | null | undefined>, options: { push?: boolean; clearFilters?: boolean } = {}) {
  const params = urlParams();
  if (options.clearFilters) {
    for (const key of [...params.keys()]) if (key.startsWith(FILTER_PREFIX)) params.delete(key);
  }
  for (const [key, value] of Object.entries(changes)) {
    if (value === null || value === undefined || value === "") params.delete(key);
    else params.set(key, value);
  }
  const search = params.toString();
  const next = `${window.location.pathname}${search ? `?${search}` : ""}${window.location.hash}`;
  if (next === `${window.location.pathname}${window.location.search}${window.location.hash}`) return;
  if (options.push) window.history.pushState(window.history.state, "", next);
  else window.history.replaceState(window.history.state, "", next);
}

function readFilter<T extends object>(name: string, initial: T): T {
  const raw = urlParams().get(FILTER_PREFIX + name);
  if (!raw) return initial;
  try {
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? { ...initial, ...(parsed as Partial<T>) } : initial;
  } catch {
    return initial;
  }
}

/**
 * A view's filter, kept in the address. It starts from the link it was opened
 * with and follows Back/Forward.
 */
export function useUrlFilter<T extends object>(name: string, initial: T): [T, (next: T, options?: { push?: boolean }) => void] {
  const [value, setValue] = useState<T>(() => readFilter(name, initial));
  useEffect(() => {
    const follow = () => setValue(readFilter(name, initial));
    window.addEventListener("popstate", follow);
    return () => window.removeEventListener("popstate", follow);
    // initial is a literal at each call site; following it would loop.
  }, [name]);
  // push: a new history entry (opening a panel), so Back closes it rather than leaving the view.
  const set = useCallback((next: T, options?: { push?: boolean }) => {
    setValue(next);
    const compact = Object.fromEntries(Object.entries(next).filter(([, v]) => v !== undefined && v !== "" && v !== false && !(Array.isArray(v) && v.length === 0)));
    writeUrl({ [FILTER_PREFIX + name]: Object.keys(compact).length ? JSON.stringify(compact) : null }, { push: options?.push });
  }, [name]);
  return [value, set];
}
