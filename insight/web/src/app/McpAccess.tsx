import { useCallback, useEffect, useState, type FormEvent } from "react";
import { Bot, Check, Copy, KeyRound, Plus } from "lucide-react";
import api, { errorMessage } from "../utils/api";
import { Dialog } from "./Dialog";
import { expiryText, mcpClients, usedText } from "./mcpClients";
import { useToast } from "./toast";

interface Token { id: number; name: string; scope: "read" | "write"; created_at: string; expires_at: string; last_used_at: string | null }
interface Tokens { enabled: boolean; can_write: boolean; sign_in_days: number; tokens: Token[] }

const ASKS = ["What is broken right now?", "Why is checkout slow since 10:00?", "Did the last release cause these errors?"];

/** Personal access for AI assistants: how to connect one, and the tokens they sign in with. */
export function McpAccess() {
  const toast = useToast();
  const [data, setData] = useState<Tokens | null>(null);
  const [failed, setFailed] = useState("");
  const [adding, setAdding] = useState(false);
  const [revoking, setRevoking] = useState<Token | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      setData((await api.get("/auth/tokens")).data);
      setFailed("");
    } catch (reason) {
      setFailed(errorMessage(reason, "Access tokens cannot be read right now."));
    }
  }, []);
  useEffect(() => { void load(); }, [load]);

  const revoke = async (token: Token) => {
    setBusy(true);
    try {
      await api.delete(`/auth/tokens/${token.id}`);
      toast(`${token.name} can no longer connect`, "success");
      setRevoking(null);
      await load();
    } catch (reason) {
      toast(errorMessage(reason, "Could not revoke the token"), "error");
    } finally {
      setBusy(false);
    }
  };

  return <>
    <section className="ai-card ai-mcp" aria-labelledby="ai-mcp-title">
      <div className="ai-mcp-intro">
        <span className="ai-mcp-mark" aria-hidden><Bot size={22} /></span>
        <div>
          <h2 id="ai-mcp-title">AI assistants</h2>
          <p>Ask Claude, Cursor or VS Code about your services. They read Artemis over MCP and see only the workspaces you can open.</p>
          <ul className="ai-mcp-asks" aria-label="Things to ask">{ASKS.map((ask) => <li key={ask}>{ask}</li>)}</ul>
        </div>
      </div>
      {data?.enabled === false ? <p className="ai-mcp-off">An administrator turned this off for this server.</p> : <ConnectSteps />}
    </section>

    <section className="ai-card" aria-labelledby="ai-tokens-title">
      <div className="ai-mcp-head">
        <div><h2 id="ai-tokens-title">Access tokens</h2><p className="ai-muted ai-small">One for each assistant, so you can cut one off without the others.{data?.sign_in_days ? ` They pause when you have not signed in here for ${data.sign_in_days} days.` : ""}</p></div>
        {data?.enabled && <button type="button" className="ai-btn ai-btn-primary" onClick={() => setAdding(true)}><Plus size={16} aria-hidden /> Create token</button>}
      </div>
      {failed ? <p className="ai-alert ai-mcp-failed" role="alert">{failed}</p>
        : !data ? <p className="ai-muted ai-pad">Loading…</p>
        : data.tokens.length === 0 ? <p className="ai-empty">No tokens yet. Create one to connect your first assistant.</p>
        : <ul className="ai-tokens">{data.tokens.map((token) => {
          const expiry = expiryText(token.expires_at);
          return <li key={token.id}>
            <KeyRound size={18} aria-hidden />
            <div className="ai-token-name"><b>{token.name}</b><span className="ai-muted ai-small">{usedText(token.last_used_at)}</span></div>
            <span className={`ai-chip${token.scope === "write" ? " ai-chip-write" : ""}`}>{token.scope === "write" ? "Read and triage" : "Read only"}</span>
            <span className={`ai-small ${expiry.soon ? "ai-token-soon" : "ai-muted"}`}>{expiry.text}</span>
            <button type="button" className="ai-btn ai-btn-ghost ai-btn-danger" onClick={() => setRevoking(token)} aria-label={`Revoke ${token.name}`}>Revoke</button>
          </li>;
        })}</ul>}
    </section>

    {adding && data && <CreateToken canWrite={data.can_write} onClose={() => setAdding(false)} onMade={() => void load()} />}
    {revoking && <Dialog title={`Revoke ${revoking.name}?`} onClose={() => setRevoking(null)} footer={<>
      <span className="ai-spacer" />
      <button type="button" className="ai-btn ai-btn-secondary" onClick={() => setRevoking(null)}>Keep it</button>
      <button type="button" className="ai-btn ai-btn-secondary ai-btn-danger" disabled={busy} onClick={() => void revoke(revoking)}>{busy ? "Revoking…" : "Revoke token"}</button>
    </>}>
      <p>The assistant that uses it loses access at once. This cannot be undone, but you can create a new token.</p>
    </Dialog>}
  </>;
}

function ConnectSteps({ secret }: { secret?: string }) {
  const clients = mcpClients(window.location.origin, secret);
  const [open, setOpen] = useState(clients[0].id);
  const client = clients.find((c) => c.id === open) ?? clients[0];
  return <div className="ai-mcp-connect">
    <div className="ai-tabs" role="group" aria-label="Assistant">
      {clients.map((c) => <button key={c.id} type="button" aria-pressed={c.id === open} className={c.id === open ? "is-active" : ""} onClick={() => setOpen(c.id)}>{c.label}</button>)}
    </div>
    <p className="ai-muted ai-small">{client.where}</p>
    <Code text={client.code} label={`${client.label} setup`} />
  </div>;
}

function Code({ text, label }: { text: string; label: string }) {
  const toast = useToast();
  const [copied, setCopied] = useState(false);
  useEffect(() => { setCopied(false); }, [text]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      toast("Could not copy; select the text instead", "error");
    }
  };
  return <div className="ai-code">
    <pre tabIndex={0} aria-label={label}>{text}</pre>
    <button type="button" onClick={() => void copy()} aria-label={`Copy ${label}`}>{copied ? <Check size={15} aria-hidden /> : <Copy size={15} aria-hidden />}{copied ? "Copied" : "Copy"}</button>
  </div>;
}

function CreateToken({ canWrite, onClose, onMade }: { canWrite: boolean; onClose: () => void; onMade: () => void }) {
  const [name, setName] = useState("");
  const [scope, setScope] = useState<"read" | "write">("read");
  const [days, setDays] = useState(30);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [secret, setSecret] = useState("");

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setError("");
    try {
      const { data } = await api.post("/auth/tokens", { name, scope, days });
      setSecret(data.secret);
      onMade();
    } catch (reason) {
      setError(errorMessage(reason, "Could not create the token"));
    } finally {
      setBusy(false);
    }
  };

  if (secret) return <Dialog title="Copy your token now" wide onClose={onClose} footer={<><span className="ai-spacer" /><button type="button" className="ai-btn ai-btn-primary" onClick={onClose}>I have copied it</button></>}>
    <p>Artemis does not keep a readable copy, so this is the only time it is shown. Anyone who has it can read what you can.</p>
    <Code text={secret} label="access token" />
    <h3 className="ai-mcp-next">Connect an assistant</h3>
    <ConnectSteps secret={secret} />
  </Dialog>;

  return <Dialog title="Create access token" onClose={onClose} footer={<>
    <span className="ai-spacer" />
    <button type="button" className="ai-btn ai-btn-secondary" onClick={onClose}>Cancel</button>
    <button type="submit" form="ai-token-form" className="ai-btn ai-btn-primary" disabled={busy}>{busy ? "Creating…" : "Create token"}</button>
  </>}>
    <form id="ai-token-form" className="ai-form" onSubmit={submit}>
      {error && <p className="ai-alert" role="alert">{error}</p>}
      <label>Name<input value={name} onChange={(e) => setName(e.target.value)} maxLength={80} placeholder="Claude Code on my laptop" required /></label>
      <fieldset>
        <legend>What it may do</legend>
        <div className="ai-roles">
          <label className={`ai-role-option${scope === "read" ? " is-active" : ""}`}><input type="radio" name="scope" checked={scope === "read"} onChange={() => setScope("read")} />
            <span><b>Read only</b><span className="ai-muted ai-small">Issues, services, logs, traces, metrics and incidents.</span></span></label>
          <label className={`ai-role-option${scope === "write" ? " is-active" : ""}`}><input type="radio" name="scope" checked={scope === "write"} disabled={!canWrite} onChange={() => setScope("write")} />
            <span><b>Read and triage</b><span className="ai-muted ai-small">{canWrite ? "Also opens and updates incidents and marks errors resolved, in your name." : "Your role can only read."}</span></span></label>
        </div>
      </fieldset>
      <label>Expires after<select value={days} onChange={(e) => setDays(Number(e.target.value))}>
        <option value={7}>7 days</option><option value={30}>30 days</option><option value={90}>90 days</option>
      </select></label>
      <p className="ai-muted ai-small ai-mcp-warn">What the assistant reads is sent to its AI provider. Artemis removes passwords and keys it recognises in logs first, but cannot recognise all of them.</p>
    </form>
  </Dialog>;
}
