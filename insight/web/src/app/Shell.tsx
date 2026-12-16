import { lazy, Suspense, useEffect, useState } from "react";
import { Activity, ChevronsLeft, ChevronsRight, LogOut, Settings2, UserRound, Users as UsersIcon } from "lucide-react";
import { Wordmark, LogoMark } from "./Logo";
import { Link, navigate, usePath } from "./router";
import { displayName, useSession } from "./session";

const Monitoring = lazy(() => import("./pages/Monitoring"));
const Manage = lazy(() => import("./pages/Manage"));
const Users = lazy(() => import("./pages/Users"));
const Account = lazy(() => import("./pages/Account"));

const PAGES = [
  { path: "/observability", label: "Monitoring", icon: Activity, admin: false },
  { path: "/configuration/observability", label: "Manage", icon: Settings2, admin: true },
  { path: "/users", label: "Users & Teams", icon: UsersIcon, admin: true },
] as const;

const TITLES: Record<string, string> = {
  "/observability": "Monitoring",
  "/configuration/observability": "Manage",
  "/users": "Users & Teams",
  "/account": "Account",
};

export function Shell() {
  const { user, signOut } = useSession();
  const path = usePath();
  const [collapsed, setCollapsed] = useState(() => localStorage.getItem("artemis.nav.collapsed") === "1");
  const isAdmin = user?.role === "admin";
  const known = PAGES.some((p) => p.path === path) || path === "/account";
  const allowed = !PAGES.find((p) => p.path === path)?.admin || isAdmin;

  useEffect(() => {
    if (!known || !allowed) navigate("/observability", true);
  }, [known, allowed]);
  useEffect(() => {
    document.title = `${TITLES[path] ?? "Monitoring"} · Artemis Insight`;
  }, [path]);
  useEffect(() => { localStorage.setItem("artemis.nav.collapsed", collapsed ? "1" : "0"); }, [collapsed]);

  if (!user) return null;
  return <div className={`ai-shell${collapsed ? " is-collapsed" : ""}`}>
    <nav className="ai-nav" aria-label="Main">
      <div className="ai-nav-brand">{collapsed ? <LogoMark size={30} /> : <Wordmark />}</div>
      <ul>
        {PAGES.filter((p) => !p.admin || isAdmin).map((p) => <li key={p.path}>
          <Link to={p.path} className={`ai-nav-item${path === p.path ? " is-active" : ""}`} ariaCurrent={path === p.path} title={collapsed ? p.label : undefined}>
            <p.icon size={18} aria-hidden /><span>{p.label}</span>
          </Link>
        </li>)}
      </ul>
      <div className="ai-nav-foot">
        <Link to="/account" className={`ai-nav-item ai-nav-user${path === "/account" ? " is-active" : ""}`} ariaCurrent={path === "/account"} title={collapsed ? displayName(user) : undefined}>
          <UserRound size={18} aria-hidden />
          <span><b>{displayName(user)}</b><small>{user.role}</small></span>
        </Link>
        <button type="button" className="ai-nav-item" onClick={() => void signOut()} title={collapsed ? "Sign out" : undefined}>
          <LogOut size={18} aria-hidden /><span>Sign out</span>
        </button>
        <button type="button" className="ai-nav-item ai-nav-collapse" onClick={() => setCollapsed((c) => !c)} aria-label={collapsed ? "Expand menu" : "Collapse menu"}>
          {collapsed ? <ChevronsRight size={18} aria-hidden /> : <ChevronsLeft size={18} aria-hidden />}<span>Collapse</span>
        </button>
      </div>
    </nav>
    <main className="ai-main">
      <Suspense fallback={<div className="ai-loading">Loading…</div>}>
        {path === "/observability" && <Monitoring />}
        {path === "/configuration/observability" && isAdmin && <Manage />}
        {path === "/users" && isAdmin && <Users />}
        {path === "/account" && <Account />}
      </Suspense>
    </main>
  </div>;
}
