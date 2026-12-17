import { TAB_GROUPS, type GroupBadge, type Tab } from "./observabilityNav.ts";

// The app sidebar lists Observability's categories as a group, as it does
// Configuration's pages; the page keeps only the active category's views.
// The page owns the address (it writes view, service, filters itself), so the
// sidebar learns the open category and the issue counts from here, not from
// the router.

export const OBSERVABILITY_PATH = "/observability";

/** Each category opens on its first view, as the old in-page rail did. */
export const OBSERVABILITY_CATEGORIES: ReadonlyArray<{ label: string; view: Tab }> = TAB_GROUPS.map((g) => ({ label: g.label, view: g.tabs[0][0] }));

/** The address a category opens: its first view, keeping the workspace and range, dropping the rest (service, trace, filters). */
export function observabilityCategoryHref(search: string, view: Tab): string {
  const current = new URLSearchParams(search);
  const next = new URLSearchParams();
  for (const key of ["ws", "range"]) {
    const value = current.get(key);
    if (value) next.set(key, value);
  }
  if (view !== "home") next.set("view", view);
  const query = next.toString();
  return `${OBSERVABILITY_PATH}${query ? `?${query}` : ""}`;
}

export type ObservabilityCategory = { label: string; view: Tab };
/** categories: the open workspace's own list when its kind limits it (a mobile project: Mobile Apps only). */
/** views: the open category's views, for the sidebar's panel; current: the view it marks as open. */
export interface ObservabilityMenuState { group: string | null; badges: ReadonlyMap<string, GroupBadge>; categories?: ReadonlyArray<ObservabilityCategory>; views?: ReadonlyArray<readonly [Tab, string]>; current?: Tab }

const EMPTY: ObservabilityMenuState = { group: null, badges: new Map() };
let state: ObservabilityMenuState = EMPTY;
const listeners = new Set<() => void>();

const signature = (s: ObservabilityMenuState) => `${s.group ?? ""}|${[...s.badges].map(([k, b]) => `${k}:${b.count}:${b.tone}`).join(",")}|${(s.categories ?? []).map((c) => `${c.label}>${c.view}`).join(",")}|${(s.views ?? []).map(([id]) => id).join(",")}|${s.current ?? ""}`;

/** The page reports the open category and its issue badges; null group when it closes. */
export function publishObservabilityMenu(next: ObservabilityMenuState | null) {
  const value = next ?? EMPTY;
  if (signature(value) === signature(state)) return;
  state = value;
  for (const listener of listeners) listener();
}

export const observabilityMenuState = (): ObservabilityMenuState => state;

export function subscribeObservabilityMenu(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

// The sidebar asks the open page to switch view, so the page's own checks
// (a view this application has no data for) still apply.
let viewHandler: ((view: Tab) => void) | null = null;

/** The page takes the sidebar's view requests while it is open. */
export function handleObservabilityViews(handler: (view: Tab) => void): () => void {
  viewHandler = handler;
  return () => { if (viewHandler === handler) viewHandler = null; };
}

/** Switches the open page's view; false when no page is open to take it. */
export function requestObservabilityView(view: Tab): boolean {
  if (!viewHandler) return false;
  viewHandler(view);
  return true;
}
