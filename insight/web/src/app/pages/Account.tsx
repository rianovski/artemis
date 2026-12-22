import { useState, type FormEvent } from "react";
import api, { errorMessage } from "../../utils/api";
import { displayName, useSession } from "../session";
import { McpAccess } from "../McpAccess";
import { useToast } from "../toast";

const ROLE_TEXT = { admin: "Administrator", operator: "Operator", viewer: "Viewer" } as const;

/** The signed-in person's own account. */
export default function Account() {
  const { user } = useSession();
  const toast = useToast();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [repeat, setRepeat] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  if (!user) return null;

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (next !== repeat) {
      setError("The new passwords do not match.");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api.post("/auth/password", { current, new: next });
      setCurrent(""); setNext(""); setRepeat("");
      toast("Password changed", "success");
    } catch (reason) {
      setError(errorMessage(reason, "Could not change the password"));
    } finally {
      setBusy(false);
    }
  };

  return <div className="ai-page ai-page-narrow">
    <header className="ai-page-head"><div><h1>Account</h1><p className="ai-muted">Your profile, sign-in and AI assistants.</p></div></header>
    <section className="ai-card ai-pad">
      <div className="ai-person ai-person-lg">
        <span className="ai-avatar" aria-hidden>{(displayName(user)[0] ?? "?").toUpperCase()}</span>
        <div><b>{displayName(user)}</b><div className="ai-muted">{user.username}{user.email ? ` · ${user.email}` : ""}</div></div>
        <span className={`ai-chip ai-role-${user.role}`}>{ROLE_TEXT[user.role]}</span>
      </div>
    </section>
    <McpAccess />
    {user.has_password ? <section className="ai-card ai-pad">
      <h2>Change password</h2>
      <p className="ai-muted ai-small ai-card-note">Changing it also revokes your access tokens.</p>
      <form className="ai-form" onSubmit={submit}>
        {error && <p className="ai-alert" role="alert">{error}</p>}
        <label>Current password<input type="password" autoComplete="current-password" value={current} onChange={(e) => setCurrent(e.target.value)} required /></label>
        <div className="ai-grid-2">
          <label>New password<input type="password" autoComplete="new-password" minLength={10} value={next} onChange={(e) => setNext(e.target.value)} required /></label>
          <label>Repeat new password<input type="password" autoComplete="new-password" minLength={10} value={repeat} onChange={(e) => setRepeat(e.target.value)} required /></label>
        </div>
        <div><button className="ai-btn ai-btn-primary" type="submit" disabled={busy}>{busy ? "Saving…" : "Change password"}</button></div>
      </form>
    </section> : <section className="ai-card ai-pad"><p className="ai-muted">You sign in with single sign-on; your password is managed there.</p></section>}
  </div>;
}
