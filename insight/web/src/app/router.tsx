import { useEffect, useState } from "react";
import { currentPath, withBase } from "./basePath";

/**
 * A small path router. The observability views keep their own state in the
 * query string (pushState/replaceState), so only the path picks the page.
 */
export function usePath(): string {
  const [path, setPath] = useState(currentPath);
  useEffect(() => {
    const sync = () => setPath(currentPath());
    window.addEventListener("popstate", sync);
    window.addEventListener("artemis:navigate", sync);
    return () => {
      window.removeEventListener("popstate", sync);
      window.removeEventListener("artemis:navigate", sync);
    };
  }, []);
  return path;
}

export function navigate(to: string, replace = false) {
  if (replace) window.history.replaceState(null, "", withBase(to));
  else window.history.pushState(null, "", withBase(to));
  window.dispatchEvent(new Event("artemis:navigate"));
  window.scrollTo(0, 0);
}

/** A link that navigates without reloading; modified clicks open as usual. */
export function Link({ to, className, children, title, ariaCurrent }: {
  to: string; className?: string; children: React.ReactNode; title?: string; ariaCurrent?: boolean;
}) {
  return <a href={withBase(to)} className={className} title={title} aria-current={ariaCurrent ? "page" : undefined}
    onClick={(e) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
      e.preventDefault();
      navigate(to);
    }}>{children}</a>;
}
