import { useCallback, useEffect, useMemo, useState, type FormEvent } from "react";
import { Plus, Search, Shield, Users as UsersIcon } from "lucide-react";
import api, { errorMessage } from "../../utils/api";
import { Dialog } from "../Dialog";
import { displayName, useSession, type Role, type User } from "../session";
import { useToast } from "../toast";

interface Team { id: number; name: string; members: number[] }

const ROLES: { value: Role; label: string; hint: string }[] = [
  { value: "admin", label: "Administrator", hint: "Sees every workspace and manages everything" },
  { value: "operator", label: "Operator", hint: "Works in their teams' workspaces: dashboards, monitors, views" },
  { value: "viewer", label: "Viewer", hint: "Reads their teams' workspaces" },
];
const roleLabel = (r: Role) => ROLES.find((x) => x.value === r)?.label ?? r;

/** Users & Teams, administrators only. */
export default function Users() {
  const toast = useToast();
  const { user: me } = useSession();
  const [users, setUsers] = useState<User[] | null>(null);
  const [teams, setTeams] = useState<Team[]>([]);
  const [tab, setTab] = useState<"users" | "teams">(() => (new URLSearchParams(window.location.search).get("tab") === "teams" ? "teams" : "users"));
  const [query, setQuery] = useState("");
  const [editingUser, setEditingUser] = useState<User | "new" | null>(null);
  const [editingTeam, setEditingTeam] = useState<Team | "new" | null>(null);

  const load = useCallback(async () => {
    try {
      const [u, t] = await Promise.all([api.get("/admin/users"), api.get("/teams")]);
      setUsers(u.data);
      setTeams(t.data);
    } catch (e) {
      toast(errorMessage(e, "Users cannot be read"), "error");
    }
  }, [toast]);
  useEffect(() => { void load(); }, [load]);

  const switchTab = (next: "users" | "teams") => {
    setTab(next);
    const url = new URL(window.location.href);
    url.searchParams.set("tab", next);
    window.history.replaceState(null, "", url.pathname + url.search);
  };

  const teamName = useMemo(() => new Map(teams.map((t) => [String(t.id), t.name])), [teams]);
  const q = query.trim().toLowerCase();
  const shownUsers = (users ?? []).filter((u) => !q || `${u.username} ${u.full_name} ${u.email}`.toLowerCase().includes(q));
  const shownTeams = teams.filter((t) => !q || t.name.toLowerCase().includes(q));

  return <div className="ai-page">
    <header className="ai-page-head">
      <div>
        <h1>Users &amp; Teams</h1>
        <p className="ai-muted">People who can sign in, their role, and the teams workspaces are shared with.</p>
      </div>
      <button className="ai-btn ai-btn-primary" type="button" onClick={() => (tab === "users" ? setEditingUser("new") : setEditingTeam("new"))}>
        <Plus size={16} aria-hidden /> {tab === "users" ? "Add user" : "Add team"}
      </button>
    </header>

    <div className="ai-toolbar">
      <div className="ai-tabs" role="tablist">
        <button role="tab" aria-selected={tab === "users"} className={tab === "users" ? "is-active" : ""} onClick={() => switchTab("users")}>
          <Shield size={15} aria-hidden /> Users <span className="ai-count">{users?.length ?? 0}</span>
        </button>
        <button role="tab" aria-selected={tab === "teams"} className={tab === "teams" ? "is-active" : ""} onClick={() => switchTab("teams")}>
          <UsersIcon size={15} aria-hidden /> Teams <span className="ai-count">{teams.length}</span>
        </button>
      </div>
      <label className="ai-search">
        <Search size={15} aria-hidden />
        <input placeholder={tab === "users" ? "Search users" : "Search teams"} value={query} onChange={(e) => setQuery(e.target.value)} aria-label="Search" />
      </label>
    </div>

    {tab === "users" ? <section className="ai-card">
      {users === null ? <p className="ai-muted ai-pad">Loading…</p> : shownUsers.length === 0 ? <p className="ai-empty">No users match.</p> :
        <table className="ai-table">
          <thead><tr><th>Name</th><th>Role</th><th>Teams</th><th>Sign-in</th><th>Status</th><th aria-label="Actions" /></tr></thead>
          <tbody>{shownUsers.map((u) => <tr key={u.id}>
            <td><div className="ai-person"><span className="ai-avatar" aria-hidden>{(displayName(u)[0] ?? "?").toUpperCase()}</span>
              <div><b>{displayName(u)}</b><div className="ai-muted ai-small">{u.username}{u.email ? ` · ${u.email}` : ""}</div></div></div></td>
            <td><span className={`ai-chip ai-role-${u.role}`}>{roleLabel(u.role)}</span>{u.siem && u.role !== "admin" && <span className="ai-chip">SIEM</span>}</td>
            <td className="ai-muted">{u.teams.length ? u.teams.map((t) => teamName.get(t) ?? t).join(", ") : "—"}</td>
            <td className="ai-muted">{[u.has_password && "Password", u.sso && "SSO"].filter(Boolean).join(" + ") || "—"}</td>
            <td>{u.active ? <span className="ai-dot ai-dot-ok">Active</span> : <span className="ai-dot ai-dot-off">Disabled</span>}</td>
            <td className="ai-right"><button className="ai-btn ai-btn-ghost" type="button" onClick={() => setEditingUser(u)}>Edit</button></td>
          </tr>)}</tbody>
        </table>}
    </section> : <section className="ai-card">
      {shownTeams.length === 0 ? <p className="ai-empty">No teams yet. A team is how a workspace is shared.</p> :
        <table className="ai-table">
          <thead><tr><th>Team</th><th>Members</th><th aria-label="Actions" /></tr></thead>
          <tbody>{shownTeams.map((t) => <tr key={t.id}>
            <td><b>{t.name}</b></td>
            <td className="ai-muted">{t.members.length === 0 ? "No members" : t.members.map((id) => {
              const u = users?.find((x) => x.id === id);
              return u ? displayName(u) : `#${id}`;
            }).join(", ")}</td>
            <td className="ai-right"><button className="ai-btn ai-btn-ghost" type="button" onClick={() => setEditingTeam(t)}>Edit</button></td>
          </tr>)}</tbody>
        </table>}
    </section>}

    {editingUser && <UserDialog user={editingUser === "new" ? null : editingUser} teams={teams} isSelf={editingUser !== "new" && editingUser.id === me?.id}
      onClose={() => setEditingUser(null)} onSaved={(msg) => { setEditingUser(null); toast(msg, "success"); void load(); }} />}
    {editingTeam && <TeamDialog team={editingTeam === "new" ? null : editingTeam} users={users ?? []}
      onClose={() => setEditingTeam(null)} onSaved={(msg) => { setEditingTeam(null); toast(msg, "success"); void load(); }} />}
  </div>;
}

function UserDialog({ user, teams, isSelf, onClose, onSaved }: {
  user: User | null; teams: Team[]; isSelf: boolean; onClose: () => void; onSaved: (message: string) => void;
}) {
  const [username, setUsername] = useState(user?.username ?? "");
  const [fullName, setFullName] = useState(user?.full_name ?? "");
  const [email, setEmail] = useState(user?.email ?? "");
  const [role, setRole] = useState<Role>(user?.role ?? "viewer");
  const [password, setPassword] = useState("");
  const [active, setActive] = useState(user?.active ?? true);
  const [siem, setSiem] = useState(user?.siem ?? false);
  const [memberOf, setMemberOf] = useState<Set<string>>(new Set(user?.teams ?? []));
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    const body: Record<string, unknown> = { full_name: fullName, email, role, active, siem, teams: [...memberOf] };
    if (password) body.password = password;
    try {
      if (user) await api.patch(`/admin/users/${user.id}`, body);
      else await api.post("/admin/users", { ...body, username });
      onSaved(user ? "User saved" : "User added");
    } catch (reason) {
      setError(errorMessage(reason, "Could not save"));
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!user || !window.confirm(`Delete ${user.username}? They can no longer sign in, and their grants are removed.`)) return;
    setBusy(true);
    try {
      await api.delete(`/admin/users/${user.id}`);
      onSaved("User deleted");
    } catch (reason) {
      setError(errorMessage(reason, "Could not delete"));
      setBusy(false);
    }
  };

  return <Dialog title={user ? `Edit ${user.username}` : "Add user"} onClose={onClose}
    footer={<>
      {user && !isSelf && <button className="ai-btn ai-btn-ghost ai-btn-danger" type="button" disabled={busy} onClick={remove}>Delete</button>}
      <span className="ai-spacer" />
      <button className="ai-btn ai-btn-secondary" type="button" onClick={onClose}>Cancel</button>
      <button className="ai-btn ai-btn-primary" type="submit" form="ai-user-form" disabled={busy}>{busy ? "Saving…" : "Save"}</button>
    </>}>
    <form id="ai-user-form" className="ai-form" onSubmit={submit}>
      {error && <p className="ai-alert" role="alert">{error}</p>}
      <div className="ai-grid-2">
        <label>Username
          <input value={username} onChange={(e) => setUsername(e.target.value)} required disabled={!!user} autoComplete="off" />
        </label>
        <label>Full name
          <input value={fullName} onChange={(e) => setFullName(e.target.value)} autoComplete="off" />
        </label>
      </div>
      <label>Email <span className="ai-muted ai-small">(links an SSO sign-in to this user)</span>
        <input type="email" value={email} onChange={(e) => setEmail(e.target.value)} autoComplete="off" />
      </label>
      <fieldset className="ai-roles">
        <legend>Role</legend>
        {ROLES.map((r) => <label key={r.value} className={`ai-role-option${role === r.value ? " is-active" : ""}`}>
          <input type="radio" name="role" value={r.value} checked={role === r.value} disabled={isSelf} onChange={() => setRole(r.value)} />
          <span><b>{r.label}</b><span className="ai-muted ai-small">{r.hint}</span></span>
        </label>)}
      </fieldset>
      <label>{user ? "New password" : "Password"} <span className="ai-muted ai-small">{user ? "(leave empty to keep)" : "(empty for SSO-only users)"}</span>
        <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={10} autoComplete="new-password" />
      </label>
      {teams.length > 0 && <fieldset className="ai-checks">
        <legend>Teams</legend>
        {teams.map((t) => <label key={t.id}><input type="checkbox" checked={memberOf.has(String(t.id))}
          onChange={(e) => setMemberOf((s) => { const n = new Set(s); if (e.target.checked) n.add(String(t.id)); else n.delete(String(t.id)); return n; })} /> {t.name}</label>)}
      </fieldset>}
      <div className="ai-checks ai-checks-row">
        <label><input type="checkbox" checked={active} disabled={isSelf} onChange={(e) => setActive(e.target.checked)} /> Can sign in</label>
        {role !== "admin" && <label><input type="checkbox" checked={siem} onChange={(e) => setSiem(e.target.checked)} /> Sees security signals (SIEM)</label>}
      </div>
    </form>
  </Dialog>;
}

function TeamDialog({ team, users, onClose, onSaved }: {
  team: Team | null; users: User[]; onClose: () => void; onSaved: (message: string) => void;
}) {
  const [name, setName] = useState(team?.name ?? "");
  const [members, setMembers] = useState<Set<number>>(new Set(team?.members ?? []));
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      if (team) await api.patch(`/admin/teams/${team.id}`, { name, members: [...members] });
      else await api.post("/admin/teams", { name, members: [...members] });
      onSaved(team ? "Team saved" : "Team added");
    } catch (reason) {
      setError(errorMessage(reason, "Could not save"));
    } finally {
      setBusy(false);
    }
  };
  const remove = async () => {
    if (!team || !window.confirm(`Delete team ${team.name}? Workspaces shared with it are no longer open to its members.`)) return;
    setBusy(true);
    try {
      await api.delete(`/admin/teams/${team.id}`);
      onSaved("Team deleted");
    } catch (reason) {
      setError(errorMessage(reason, "Could not delete"));
      setBusy(false);
    }
  };
  return <Dialog title={team ? `Edit ${team.name}` : "Add team"} onClose={onClose}
    footer={<>
      {team && <button className="ai-btn ai-btn-ghost ai-btn-danger" type="button" disabled={busy} onClick={remove}>Delete</button>}
      <span className="ai-spacer" />
      <button className="ai-btn ai-btn-secondary" type="button" onClick={onClose}>Cancel</button>
      <button className="ai-btn ai-btn-primary" type="submit" form="ai-team-form" disabled={busy}>{busy ? "Saving…" : "Save"}</button>
    </>}>
    <form id="ai-team-form" className="ai-form" onSubmit={submit}>
      {error && <p className="ai-alert" role="alert">{error}</p>}
      <label>Team name
        <input value={name} onChange={(e) => setName(e.target.value)} required autoComplete="off" />
      </label>
      <fieldset className="ai-checks ai-checks-scroll">
        <legend>Members</legend>
        {users.length === 0 ? <p className="ai-muted">No users yet.</p> : users.map((u) => <label key={u.id}>
          <input type="checkbox" checked={members.has(u.id)}
            onChange={(e) => setMembers((s) => { const n = new Set(s); if (e.target.checked) n.add(u.id); else n.delete(u.id); return n; })} />
          {displayName(u)} <span className="ai-muted ai-small">{u.username}</span>
        </label>)}
      </fieldset>
    </form>
  </Dialog>;
}
