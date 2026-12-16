import { useEffect, useState, type FormEvent } from "react";
import api, { errorMessage } from "../utils/api";
import archer from "./assets/artemis-archer.png";
import type { AuthConfig } from "./session";

const SSO_ERRORS: Record<string, string> = {
  sso_unavailable: "Single sign-on is unavailable right now. Try again in a moment.",
  sso_expired: "That sign-in took too long. Start again.",
  sso_denied: "Single sign-on was cancelled or refused.",
  sso_invalid: "Single sign-on answered with a token that could not be trusted.",
  sso_no_account: "Your account is not allowed here. Ask an administrator to add you.",
};

function returnPath(): string {
  const r = new URLSearchParams(window.location.search).get("return") ?? "/observability";
  return r.startsWith("/") && !r.startsWith("//") && r !== "/login" ? r : "/observability";
}

export function Login({ onSignedIn }: { onSignedIn: () => Promise<void> }) {
  const [config, setConfig] = useState<AuthConfig | null>(null);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(() => SSO_ERRORS[new URLSearchParams(window.location.search).get("error") ?? ""] ?? "");

  useEffect(() => {
    api.get("/auth/config").then(({ data }) => setConfig(data)).catch(() => setConfig({ password_login: true, sso: { enabled: false, name: "" } }));
  }, []);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      await api.post("/auth/login", { username, password });
      await onSignedIn();
      window.history.replaceState(null, "", returnPath());
      window.dispatchEvent(new Event("artemis:navigate"));
    } catch (reason) {
      setError(errorMessage(reason, "Sign-in failed"));
    } finally {
      setBusy(false);
    }
  };

  return <main className="ai-login">
    <section className="ai-login-hero" aria-hidden="true">
      <img className="ai-login-archer" src={archer} alt="" width={400} height={305} />
      <p className="ai-login-word"><b>Artemis</b> Insight</p>
      <p className="ai-login-tag">See what is wrong, where it started and what changed, before your users notice.</p>
      <ul className="ai-login-points">
        <li>Metrics, logs, traces and profiles in one place</li>
        <li>Root cause on the home page, not three tools later</li>
        <li>Live by default, every five seconds</li>
      </ul>
    </section>
    <section className="ai-login-card" aria-labelledby="ai-login-title">
      <div className="ai-login-brand">
        <h1 id="ai-login-title">Sign in</h1>
        <p>to Artemis Insight</p>
      </div>
      {error && <p className="ai-alert" role="alert">{error}</p>}
      {config?.password_login !== false && <form onSubmit={submit} className="ai-form">
        <label>Username
          <input autoComplete="username" autoFocus value={username} onChange={(e) => setUsername(e.target.value)} required />
        </label>
        <label>Password
          <input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} required />
        </label>
        <button className="ai-btn ai-btn-primary" type="submit" disabled={busy}>{busy ? "Signing in…" : "Sign in"}</button>
      </form>}
      {config?.sso.enabled && <>
        {config.password_login && <div className="ai-divider"><span>or</span></div>}
        <a className="ai-btn ai-btn-secondary ai-btn-block" href={`/api/auth/oidc/start?return=${encodeURIComponent(returnPath())}`}>
          Sign in with {config.sso.name}
        </a>
      </>}
    </section>
  </main>;
}
