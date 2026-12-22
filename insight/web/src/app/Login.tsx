import { useEffect, useState, type FormEvent } from "react";
import api, { errorMessage } from "../utils/api";
import { withBase } from "./basePath";
import archer from "./assets/artemis-archer-light.svg";
import type { AuthConfig } from "./session";

const SSO_ERRORS: Record<string, string> = {
  sso_unavailable: "Single sign-on is unavailable right now. Try again in a moment.",
  sso_expired: "That sign-in took too long. Start again.",
  sso_denied: "Single sign-on was cancelled or refused.",
  sso_invalid: "Single sign-on answered with a token that could not be trusted.",
  sso_no_account: "Your account is not allowed here. Ask an administrator to add you.",
};

/** The sky behind the brand panel: x, y, radius in a 600 by 800 box. */
const STARS: ReadonlyArray<readonly [number, number, number]> = [[60, 90, 2], [140, 220, 1.4], [520, 120, 2.2], [460, 300, 1.2], [90, 520, 1.6], [300, 60, 1.2], [560, 620, 1.8], [380, 720, 1.3], [220, 680, 2], [500, 460, 1.1], [30, 330, 1.2], [260, 420, 1]];

function returnPath(): string {
  const r = new URLSearchParams(window.location.search).get("return") ?? "/observability";
  return r.startsWith("/") && !r.startsWith("//") && r !== "/login" ? r : "/observability";
}

const DEMO = import.meta.env.VITE_DEMO === "1";

export function Login({ onSignedIn }: { onSignedIn: () => Promise<void> }) {
  const [config, setConfig] = useState<AuthConfig | null>(null);
  const [username, setUsername] = useState(DEMO ? "demo" : "");
  const [password, setPassword] = useState(DEMO ? "demo" : "");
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
      window.history.replaceState(null, "", withBase(returnPath()));
      window.dispatchEvent(new Event("artemis:navigate"));
    } catch (reason) {
      setError(errorMessage(reason, "Sign-in failed"));
    } finally {
      setBusy(false);
    }
  };

  return <main className="ai-login">
    <section className="ai-login-hero" aria-hidden="true">
      <svg className="ai-login-sky" viewBox="0 0 600 800" preserveAspectRatio="xMidYMid slice">
        {STARS.map(([x, y, r], i) => <circle key={i} cx={x} cy={y} r={r} style={{ animationDelay: `${(i * 0.37) % 3}s` }} />)}
        <circle className="ai-login-orbit" cx="300" cy="400" r="330" /><circle className="ai-login-orbit" cx="300" cy="400" r="250" />
      </svg>
      <p className="ai-login-lockup"><img src={archer} alt="" width={44} height={39} /><span><b>Artemis</b> Insight</span></p>
      <div className="ai-login-copy">
        <img className="ai-login-archer" src={archer} alt="" width={300} height={266} />
        <h2>Find where it started, not just where it hurts.</h2>
        <p>Metrics, logs, traces and profiles in one place, with the root cause on the first page.</p>
      </div>
      <div className="ai-login-note">
        <span className="ai-login-dot" />
        <span><b>Root cause found</b><small>Errors traced to the service where they began, before the first alert fired</small></span>
      </div>
    </section>
    <section className="ai-login-side">
    <div className="ai-login-card" aria-labelledby="ai-login-title">
      <div className="ai-login-brand">
        <h1 id="ai-login-title">Sign in</h1>
        <p>to Artemis Insight</p>
      </div>
      {DEMO && <p className="ai-login-demo">Demo with made-up data. Any username and password sign in.</p>}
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
    </div>
    <p className="ai-login-legal">Artemis Insight · Access is logged</p>
    </section>
  </main>;
}
