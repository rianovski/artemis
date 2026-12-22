import { lazy, Suspense, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Activity, BellRing, Boxes, CalendarClock, House, LineChart, LogOut, MonitorSmartphone, PanelLeftClose, PanelLeftOpen, Plug, ScrollText, Server, Settings2, ShieldCheck, Users as UsersIcon, type LucideIcon } from "lucide-react";
import { Link, navigate, usePath } from "./router";
import { displayName, useSession } from "./session";
import archerLight from "./assets/artemis-archer-light.svg";
import { OBSERVABILITY_CATEGORIES, OBSERVABILITY_PATH, observabilityCategoryHref, observabilityMenuState, requestObservabilityView, subscribeObservabilityMenu } from "../observability/domain/observabilityMenu.ts";
import type { Tab } from "../observability/domain/observabilityNav.ts";

const Monitoring = lazy(() => import("./pages/Monitoring"));
const Manage = lazy(() => import("./pages/Manage"));
const Users = lazy(() => import("./pages/Users"));
const Account = lazy(() => import("./pages/Account"));

const PAGES = [
  { path: OBSERVABILITY_PATH, label: "Monitoring", icon: Activity, admin: false },
  { path: "/configuration/observability", label: "Manage", icon: Settings2, admin: true },
  { path: "/users", label: "Users & Teams", icon: UsersIcon, admin: true },
] as const;

const TITLES: Record<string, string> = {
  [OBSERVABILITY_PATH]: "Monitoring",
  "/configuration/observability": "Manage",
  "/users": "Users & Teams",
  "/account": "Account",
};

const CATEGORY_ICONS: Record<string, LucideIcon> = {
  Home: House, APM: Boxes, Infrastructure: Server, Monitors: BellRing, Events: CalendarClock, Logs: ScrollText,
  Metrics: LineChart, "User Experience": MonitorSmartphone, Security: ShieldCheck, Integrations: Plug,
};

/** Shorter names for the phone's rail, where each category is an icon over its name. */
const RAIL_NAMES: Record<string, string> = { Infrastructure: "Infra", "User Experience": "Users", Integrations: "Integrate" };

const initials = (name: string) => name.split(/[\s._@-]+/).filter(Boolean).slice(0, 2).map((w) => w[0]!.toUpperCase()).join("") || "?";

/** Opens a monitoring view: the open page switches itself, from elsewhere the address does. */
function openView(view: Tab, onMonitoring: boolean) {
  if (onMonitoring && requestObservabilityView(view)) return;
  navigate(observabilityCategoryHref(window.location.search, view));
}

export function Shell() {
  const { user, signOut } = useSession();
  const path = usePath();
  const menu = useSyncExternalStore(subscribeObservabilityMenu, observabilityMenuState);
  const [collapsed, setCollapsed] = useState(() => localStorage.getItem("artemis.nav.collapsed") === "1");
  const isAdmin = user?.role === "admin";
  const known = PAGES.some((p) => p.path === path) || path === "/account";
  const allowed = !PAGES.find((p) => p.path === path)?.admin || isAdmin;

  useEffect(() => {
    if (!known || !allowed) navigate(OBSERVABILITY_PATH, true);
  }, [known, allowed]);
  useEffect(() => {
    document.title = `${TITLES[path] ?? "Monitoring"} · Artemis Insight`;
  }, [path]);
  useEffect(() => { localStorage.setItem("artemis.nav.collapsed", collapsed ? "1" : "0"); }, [collapsed]);

  // On a phone the rail scrolls sideways: the open category comes into view.
  const rail = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const row = rail.current, on = row?.querySelector<HTMLElement>(".is-on");
    if (row && on && row.scrollWidth > row.clientWidth) row.scrollTo({ left: on.offsetLeft - (row.clientWidth - on.offsetWidth) / 2, behavior: "smooth" });
  }, [path, menu.group]);

  if (!user) return null;
  const monitoring = path === OBSERVABILITY_PATH;
  const categories = menu.categories ?? OBSERVABILITY_CATEGORIES;
  const open = monitoring ? menu.group : null;
  const badge = open ? menu.badges.get(open) : undefined;
  const panel = monitoring && !collapsed && !!open;
  const name = displayName(user);

  return <div className={`ai-shell${panel ? " has-panel" : ""}`}>
    <nav className="ai-nav" aria-label="Main">
      <div className="ai-rail" ref={rail}>
        <Link to={OBSERVABILITY_PATH} className="ai-rail-mark" title="Artemis Insight"><img src={archerLight} alt="Artemis Insight" width={46} height={41} /></Link>
        <ul aria-label="Monitoring">
          {categories.map((c) => {
            const Icon = CATEGORY_ICONS[c.label] ?? Activity;
            const b = monitoring ? menu.badges.get(c.label) : undefined;
            const on = open === c.label;
            return <li key={c.label}>
              <button type="button" className={`ai-rail-btn${on ? " is-on" : ""}`} onClick={() => openView(c.view, monitoring)} aria-label={b ? `${c.label}, ${b.count} ${b.count === 1 ? "issue" : "issues"}` : c.label} aria-current={on ? "page" : undefined}>
                <Icon size={19} aria-hidden />
                <span className="ai-rail-name" aria-hidden>{RAIL_NAMES[c.label] ?? c.label}</span>
                {b && <i className={`is-${b.tone}`} aria-hidden>{b.count}</i>}
                <span className="ai-rail-tip" aria-hidden>{c.label}</span>
              </button>
            </li>;
          })}
        </ul>
        {monitoring && collapsed && <button type="button" className="ai-rail-btn ai-rail-unfold" onClick={() => setCollapsed(false)} aria-label="Show panel">
          <PanelLeftOpen size={17} aria-hidden /><span className="ai-rail-tip" aria-hidden>Show panel</span>
        </button>}
        <span className="ai-rail-grow" />
        <ul aria-label="Settings">
          {PAGES.filter((p) => p.admin && isAdmin).map((p) => <li key={p.path}>
            <Link to={p.path} className={`ai-rail-btn${path === p.path ? " is-on" : ""}`} ariaCurrent={path === p.path}>
              <p.icon size={18} aria-hidden /><span className="ai-rail-tip">{p.label}</span>
            </Link>
          </li>)}
          <li>
            <Link to="/account" className={`ai-rail-btn ai-rail-avatar${path === "/account" ? " is-on" : ""}`} ariaCurrent={path === "/account"}>
              <b aria-hidden>{initials(name)}</b><span className="ai-rail-tip">{name} · {user.role}</span>
            </Link>
          </li>
          <li>
            <button type="button" className="ai-rail-btn" onClick={() => void signOut()} aria-label="Sign out">
              <LogOut size={17} aria-hidden /><span className="ai-rail-tip" aria-hidden>Sign out</span>
            </button>
          </li>
        </ul>
      </div>
      {panel && <div className="ai-panel" key={open}>
        <p className="ai-panel-eyebrow">Monitoring</p>
        <h2>{open}</h2>
        {badge
          ? <p className={`ai-panel-state is-${badge.tone}`}>{badge.count} {badge.count === 1 ? "issue needs" : "issues need"} attention</p>
          : <p className="ai-panel-state is-ok">Nothing needs attention</p>}
        <ul aria-label={`${open} views`}>
          {(menu.views ?? []).map(([id, label]) => <li key={id}>
            <button type="button" className={menu.current === id ? "is-current" : undefined} aria-current={menu.current === id ? "page" : undefined} onClick={() => openView(id, monitoring)}>{label}</button>
          </li>)}
        </ul>
        <button type="button" className="ai-panel-fold" onClick={() => setCollapsed(true)}><PanelLeftClose size={16} aria-hidden />Hide panel</button>
      </div>}
    </nav>
    <main className="ai-main">
      <Suspense fallback={<div className="ai-loading">Loading…</div>}>
        {path === OBSERVABILITY_PATH && <Monitoring />}
        {path === "/configuration/observability" && isAdmin && <Manage />}
        {path === "/users" && isAdmin && <Users />}
        {path === "/account" && <Account />}
      </Suspense>
    </main>
  </div>;
}
