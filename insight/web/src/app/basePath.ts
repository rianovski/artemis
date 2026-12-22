/**
 * The folder the app is served from: "" at the root of its own host, "/demo"
 * for the demo beside the marketing site (vite build --base=/demo/). The app
 * names its pages from its own root ("/observability"); only the address bar
 * and links carry the folder.
 */
export const BASE_PATH = (import.meta.env?.BASE_URL ?? "/").replace(/\/+$/, "");

/** The address of an app page: "/users" is "/demo/users" when served from /demo. */
export const withBase = (path: string, base = BASE_PATH): string => `${base}${path}`;

/** The app page of an address, without the folder it is served from. */
export function withoutBase(pathname: string, base = BASE_PATH): string {
  if (!base || (pathname !== base && !pathname.startsWith(`${base}/`))) return pathname;
  return pathname.slice(base.length) || "/";
}

/** The app page that is open now. */
export const currentPath = (): string => withoutBase(window.location.pathname);
