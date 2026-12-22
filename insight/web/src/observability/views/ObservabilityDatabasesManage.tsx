import { useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsManagedDatabase, ObsManagedDatabaseInput, ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { ENGINES, blankDatabase, databaseStatus, defaultPort, editDatabase, engineLabel, formIssue, keepsPassword, managedService, suggestName, tlsForEngine, tlsForHost, tlsLabel, tlsSwitch, type FormField } from "../domain/observabilityDatabases.ts";
import { SidePanel } from "./observabilityKit.tsx";
import postgresSetup from "../dbm-setup/postgres-setup.sql?raw";
import mysqlSetup from "../dbm-setup/mysql-setup.sql?raw";
import sqlserverSetup from "../dbm-setup/sqlserver-setup.sql?raw";
import { Confirm } from "./ObservabilitySyntheticsManage.tsx";
import { LoadError, usePageData } from "./observabilityShared.tsx";

/** All a database form or list needs of a workspace. */
type WorkspacePair = Pick<ObsWorkspace, "cluster" | "project">;

// Phase 17.3d: an administrator enters a database and the workspace's
// cluster agent monitors it — metrics, query samples, plans, waits — with no
// Secret or chart value to change. The password is sealed to that cluster's
// agent key on the server and never shown again.

const GRANTS: Record<string, string> = {
  postgres: "pg_monitor, pg_stat_statements and the artemis.explain_statement function",
  mysql: "PROCESS, REPLICATION CLIENT, SELECT on performance_schema and the artemis procedures",
  mssql: "VIEW SERVER STATE, VIEW ANY DEFINITION and CONNECT ANY DATABASE",
};

const SETUP_SQL: Record<string, string> = { postgres: postgresSetup, mysql: mysqlSetup, mssql: sqlserverSetup };

/** The agent's own setup script, for a DBA who makes the monitoring user by hand. */
function SetupSql({ engine, schema }: { engine: string; schema: string }) {
  const [copied, setCopied] = useState<"" | "yes" | "no">("");
  const raw = SETUP_SQL[engine] ?? "";
  const name = schema.trim();
  // MySQL's script names the schema to monitor; fill it in when the form has one.
  const text = engine === "mysql" && /^[A-Za-z0-9_$]+$/.test(name) ? raw.replaceAll("<schema>", `\`${name}\``) : raw;
  const copy = () => void navigator.clipboard?.writeText(text).then(() => setCopied("yes"), () => setCopied("no"));
  return <details className="obs-setup-sql">
    <summary>Show setup SQL</summary>
    <p className="muted">Run as an administrator{engine === "mysql" ? "" : ", then the per-database part in every database to monitor"}. Replace CHANGE-ME with the password you enter below. Server settings in the comments need a restart.</p>
    <div className="button-row">
      <button type="button" className="btn btn-secondary" onClick={copy}>{copied === "yes" ? "Copied" : "Copy SQL"}</button>
      {copied === "no" && <span className="muted" role="status">Copy did not work here; select the text instead.</span>}
    </div>
    <pre tabIndex={0} aria-label={`${engineLabel(engine)} setup SQL`}><code>{text}</code></pre>
  </details>;
}

/** Add a database, or edit one (editing): the engine and workspace stay, and an empty password keeps the saved one. */
export function DatabaseDialog({ api, workspace, editing, onSaved, onClose }: { api: ObservabilityApi; workspace: WorkspacePair; editing?: ObsManagedDatabase; onSaved: (d: ObsManagedDatabase) => void; onClose: () => void }) {
  const [d, setD] = useState<ObsManagedDatabaseInput>(() => editing ? editDatabase(editing) : blankDatabase(workspace.cluster, workspace.project));
  const [named, setNamed] = useState(!!editing);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [bad, setBad] = useState<FormField | null>(null);
  const set = (patch: Partial<ObsManagedDatabaseInput>) => {
    setD((c) => ({ ...c, ...patch }));
    if (bad && bad in patch) { setBad(null); setError(""); }
  };
  // Ties a field to the form's error: marked invalid and described by it.
  const field = (f: FormField) => ({ id: `db-${f}`, "aria-invalid": bad === f || undefined, "aria-describedby": bad === f ? "db-form-error" : undefined });

  async function submit(event: FormEvent) {
    event.preventDefault();
    const issue = formIssue(d, editing);
    if (issue) {
      setError(issue.message); setBad(issue.field);
      document.getElementById(`db-${issue.field}`)?.focus();
      return;
    }
    setBusy(true); setError(""); setBad(null);
    try {
      const input = { ...d, host: d.host.trim(), database: d.database.trim(), username: d.username.trim() };
      const saved = editing ? await api.updateManagedDatabase(editing.id, input) : await api.addManagedDatabase(input);
      setD((c) => ({ ...c, password: "" }));
      onSaved(saved);
    } catch (err) { setError((err as Error).message); setBusy(false); }
  }

  const admin = d.mode === "admin";
  const cloud = managedService(d.host, d.engine);
  const keep = keepsPassword(d, editing);
  const title = editing ? `Edit ${editing.name}` : "Add database";
  return <Dialog label={title} className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>{title}</h3>
    <p className="muted">The agent in <strong>{workspace.cluster}</strong> connects to it, so the database must be reachable from that cluster.</p>
    <form onSubmit={submit} noValidate>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <label><span>Engine</span>
          <select aria-label="Engine" value={d.engine} disabled={!!editing} title={editing ? "The engine cannot change; remove the database and add it again" : undefined} onChange={(e) => { const engine = e.target.value as ObsManagedDatabaseInput["engine"]; set({ engine, port: defaultPort(engine), ...tlsForEngine(engine, d) }); }}>
            {ENGINES.map((e) => <option key={e.id} value={e.id}>{e.label}</option>)}
          </select>
        </label>
        <div className="obs-monitor-thresholds">
          <label><span>Host</span><input {...field("host")} required maxLength={253} placeholder="db.internal" value={d.host}
            onChange={(e) => { const host = e.target.value; set({ host, ...(named ? {} : { name: suggestName(host) }), ...tlsForHost(host, d) }); }} /></label>
          <label><span>Port</span><input {...field("port")} required type="number" min="1" max="65535" step="1" value={d.port} onChange={(e) => set({ port: Number(e.target.value) })} /></label>
          <label><span>{d.engine === "mysql" ? "Schema" : "Database"}{d.engine === "mysql" ? "" : " (optional)"}</span>
            <input {...field("database")} maxLength={128} placeholder={d.engine === "postgres" ? "postgres" : d.engine === "mssql" ? "every database" : "shop"} value={d.database} onChange={(e) => set({ database: e.target.value })} /></label>
        </div>
        {cloud && <div className="obs-callout" role="note"><strong>{cloud.provider}.</strong> {cloud.note}</div>}
        <label><span>Name</span><input required maxLength={63} pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?" title="Lowercase letters, digits and dashes" {...field("name")} aria-describedby={bad === "name" ? "db-form-error db-name-help" : "db-name-help"} value={d.name}
          onChange={(e) => { setNamed(true); set({ name: e.target.value }); }} />
          <small id="db-name-help" aria-hidden="true" className="muted">How it is listed in Databases.</small></label>
        {d.engine !== "mysql" && <label className="obs-check-row"><input {...field("tls")} type="checkbox" checked={d.tls} onChange={(e) => set(tlsSwitch(e.target.checked, d))} /><span>Connect over TLS <small className="muted">Managed databases (AlloyDB, Cloud SQL, Azure, RDS) refuse connections without it.</small></span></label>}
        {d.engine !== "mysql" && d.tls && <label className="obs-check-row"><input type="checkbox" checked={d.tls_verify} onChange={(e) => set({ tls_verify: e.target.checked })} /><span>Verify the server's certificate <small className="muted">Makes sure nothing on the network poses as the database. Works as is with a public CA, as on Azure; for a private one (RDS, a company CA) paste its certificate below. Turn it off for AlloyDB, Cloud SQL and self-signed certificates: the connection stays encrypted.</small></span></label>}
        {d.engine !== "mysql" && d.tls && d.tls_verify && <label><span>CA certificate (optional)</span><textarea {...field("tls_ca")} rows={4} maxLength={32768} spellCheck={false} placeholder="-----BEGIN CERTIFICATE-----" value={d.tls_ca} onChange={(e) => set({ tls_ca: e.target.value })} />
          <small className="muted">Only when a private CA signed the server's certificate. Leave it empty for a public CA.</small></label>}

        <div role="radiogroup" aria-labelledby="db-user-kind" className="obs-page">
          <span id="db-user-kind" className="muted">The user you enter is</span>
          <label className="obs-check-row"><input type="radio" name="mode" checked={!admin} onChange={() => set({ mode: "existing" })} />
            <span><strong>a monitoring user</strong> the DBA already made with {GRANTS[d.engine]}.</span></label>
          {!admin && <SetupSql engine={d.engine} schema={d.database} />}
          <label className="obs-check-row"><input type="radio" name="mode" checked={admin} onChange={() => set({ mode: "admin" })} />
            <span><strong>an administrator</strong>: the agent uses it once to create <code>artemis_monitor</code> with those grants, then this password is deleted.</span></label>
        </div>
        <div className="obs-monitor-thresholds">
          <label><span>{admin ? "Administrator" : "User"}</span><input {...field("username")} required maxLength={128} autoComplete="off" placeholder={admin ? (d.engine === "mssql" ? "sa" : d.engine === "mysql" ? "root" : "postgres") : "artemis_monitor"} value={d.username} onChange={(e) => set({ username: e.target.value })} /></label>
          <label><span>Password</span><input {...field("password")} required={!keep} type="password" autoComplete="new-password" maxLength={256} placeholder={keep ? "Unchanged" : undefined} value={d.password} onChange={(e) => set({ password: e.target.value })} /></label>
        </div>
        <small className="muted">{editing && keep ? "Leave the password empty to keep the saved one. " : editing && !editing.key_current ? "The agent was reinstalled since this was saved, so the password is needed again. " : ""}The password is encrypted for the agent in {workspace.cluster} before it is stored; Artemis Insight cannot read it back and never shows it again.</small>
        {error && <div id="db-form-error" className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary">{editing ? (busy ? "Saving…" : "Save") : busy ? "Adding…" : "Add database"}</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

/** The workspace cluster's databases added here, with what the agent last found. */
/** The workspace's databases added here. `inline`: the list alone, inside another panel (Manage Observability › Setup). */
export function ManageDatabases({ api, workspace, onClose, onChanged, onAdd, refresh = 0, notice = "", inline = false }: { api: ObservabilityApi; workspace: WorkspacePair; onClose: () => void; onChanged: () => void; onAdd?: () => void; refresh?: number; notice?: string; inline?: boolean }) {
  const [tick, setTick] = useState(0);
  const { data, error } = usePageData<{ databases: ObsManagedDatabase[] }>(() => api.managedDatabases(), [api, tick, refresh]);
  const [busy, setBusy] = useState(0);
  const [confirming, setConfirming] = useState(0);
  const [problem, setProblem] = useState("");
  const [editing, setEditing] = useState<ObsManagedDatabase | null>(null);
  const [saved, setSaved] = useState("");
  const mine = (data?.databases ?? []).filter((d) => d.cluster === workspace.cluster && (!workspace.project || d.project === workspace.project));

  async function remove(d: ObsManagedDatabase) {
    setBusy(d.id); setProblem("");
    try { await api.deleteManagedDatabase(d.id); setConfirming(0); setTick((t) => t + 1); onChanged(); }
    catch (err) { setProblem(`${d.name} was not removed: ${(err as Error).message}`); }
    finally { setBusy(0); }
  }

  const add = onAdd && <button type="button" className="btn btn-primary" onClick={onAdd}>Add database</button>;
  const body = <>
    <div className="obs-page">
      {inline && mine.length > 0 && <div className="button-row">{add}</div>}
      {error && <LoadError message={error} />}
      {!data && !error && <Skeleton lines={4} />}
      <p role="status" className={notice || saved ? "notice" : "obs-sr-only"}>{saved || notice}</p>
      {problem && <div className="notice error" role="alert">{problem}</div>}
      {data && <section className="obs-section">
        <div className="ui-analytics-section-heading"><div><h3>Added here</h3>
          <p className="muted">The agent in {workspace.cluster} checks each connection every few minutes. <button type="button" className="obs-link" onClick={() => setTick((t) => t + 1)}>Refresh</button></p></div></div>
        {!mine.length ? <div className="obs-empty-cta"><p className="muted">No database added from here in this workspace yet.</p>{add}</div>
          : <ul className="obs-manage-list">{mine.map((d) => {
            const st = databaseStatus(d);
            const asking = confirming === d.id;
            return <li key={d.id}>
              <div><div className="obs-manage-name"><strong>{d.name}</strong><span className={`obs-chip is-${st.tone === "wait" ? "warn" : st.tone}`}>{st.label}</span></div>
                <small className="muted">{engineLabel(d.engine)} · <code>{d.host}:{d.port}{d.database ? `/${d.database}` : ""}</code>{tlsLabel(d) ? ` · ${tlsLabel(d)}` : ""} · as {d.username}{d.created_by ? ` · added by ${d.created_by}` : ""}</small>
                {st.detail && <small className={st.tone === "bad" ? "is-bad" : "muted"}>{st.detail}</small>}
                {asking && <Confirm what={`Stop monitoring ${d.name}? Its saved password is deleted; adding it again needs the password.`} label="Remove" busyLabel="Removing…"
                  busy={busy === d.id} disabled={!!busy} onYes={() => void remove(d)} onNo={() => setConfirming(0)} />}
              </div>
              {!asking && <div className="obs-manage-actions">
                <button type="button" className="btn btn-secondary" disabled={!!busy} aria-label={`Edit ${d.name}`} onClick={() => { setSaved(""); setEditing(d); }}>Edit</button>
                <button type="button" className="btn btn-secondary" disabled={!!busy} aria-label={`Remove ${d.name}`} onClick={() => setConfirming(d.id)}>Remove</button>
              </div>}
            </li>;
          })}</ul>}
      </section>}
    </div>
    {editing && <DatabaseDialog api={api} workspace={workspace} editing={editing} onClose={() => setEditing(null)}
      onSaved={(d) => { setEditing(null); setSaved(`${d.name} saved; the agent reconnects with it within a few minutes.`); setTick((t) => t + 1); onChanged(); }} />}
  </>;
  if (inline) return body;
  return <SidePanel label="Manage databases" wide={false} onClose={onClose} actions={mine.length ? add : undefined}
    header={<div><small className="muted">Databases · {workspace.project || workspace.cluster}</small><h3 className="obs-panel-title">Manage databases</h3></div>}>
    {body}
  </SidePanel>;
}
