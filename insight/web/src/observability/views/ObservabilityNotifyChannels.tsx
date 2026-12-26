import { useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import type { ObsMonitorChannel, ObsNotifyChannel, ObsNotifyChannelInput, ObservabilityApi } from "../api/observability.ts";
import { CHANNEL_KINDS, CHANNEL_KIND_LIST, channelProblem, channelTarget, emptyChannel } from "../domain/observabilityNotify.ts";

// Alert channels: Slack, email, Telegram, PagerDuty and webhooks. Administrators
// make them here; people who edit monitors choose among them (ChannelChoice).

const toggled = <T,>(list: T[], item: T, on: boolean) => (on ? [...list, item] : list.filter((x) => x !== item));

/** Which channels one monitor sends to: the usual ones, or only those ticked. */
export function ChannelChoice({ channels, value, onChange }: { channels: ObsMonitorChannel[]; value: number[]; onChange: (ids: number[]) => void }) {
  const [own, setOwn] = useState(value.length > 0);
  const usual = channels.filter((c) => c.all_alerts).map((c) => c.name).join(", ");
  return <fieldset className="obs-channel-choice">
    <legend>Where alerts go</legend>
    <label className="obs-check-row"><input type="radio" name="monitor-channels" checked={!own} onChange={() => { setOwn(false); onChange([]); }} />
      <span>The usual channels <small className="muted">{usual || "None yet: an administrator has not set one up for this workspace's teams"}</small></span></label>
    <label className="obs-check-row"><input type="radio" name="monitor-channels" checked={own} onChange={() => setOwn(true)} /><span>Only these</span></label>
    {own && channels.map((c) => <label key={c.id} className="obs-check-row obs-channel-option">
      <input type="checkbox" checked={value.includes(c.id)} onChange={(e) => onChange(toggled(value, c.id, e.target.checked))} />
      <span>{c.name} <small className="muted">{c.kind === "group" ? "Microsoft Teams" : CHANNEL_KINDS[c.kind].label}{!c.enabled && ", switched off"}</small></span></label>)}
    {own && !value.length && <small className="muted">None ticked: the usual channels are used.</small>}
  </fieldset>;
}

function ChannelEditor({ api, initial, emailReady, teams, onSaved, onClose }: {
  api: ObservabilityApi; initial: ObsNotifyChannel | null; emailReady: boolean; teams: string[]; onSaved: () => void; onClose: () => void;
}) {
  const [draft, setDraft] = useState<ObsNotifyChannelInput>(() => (initial ? { ...emptyChannel(initial.kind), name: initial.name, target: initial.target, teams: initial.teams, all_alerts: initial.all_alerts, enabled: initial.enabled } : emptyChannel()));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const set = (change: Partial<ObsNotifyChannelInput>) => setDraft((d) => ({ ...d, ...change }));
  const kind = CHANNEL_KINDS[draft.kind];
  const problem = channelProblem(draft, !initial);
  const teamList = [...new Set([...teams, ...draft.teams])].sort();

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError("");
    try { await api.saveNotifyChannel(draft, initial?.id); onSaved(); }
    catch (err) { setError((err as Error).message); setBusy(false); }
  }

  return <Dialog label={initial ? "Edit channel" : "New channel"} className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>{initial ? `Edit ${kind.label} channel` : "New channel"}</h3>
    <form onSubmit={submit}>
      <fieldset disabled={busy} className="obs-page obs-editor">
        {!initial && <div className="obs-channel-kinds" role="radiogroup" aria-label="Kind of channel">{CHANNEL_KIND_LIST.map((k) =>
          <button key={k} type="button" role="radio" aria-checked={draft.kind === k} onClick={() => set({ ...emptyChannel(k), name: draft.name, teams: draft.teams, all_alerts: draft.all_alerts })}>
            <span className="obs-channel-mark" aria-hidden="true">{CHANNEL_KINDS[k].mark}</span>{CHANNEL_KINDS[k].label}</button>)}</div>}
        {draft.kind === "email" && !emailReady && <div className="notice" role="status">This server has no mail relay yet. Set <code>ARTEMIS_SMTP_HOST</code> and <code>ARTEMIS_SMTP_FROM</code>, or emails fail.</div>}
        <label><span>Name</span><input required maxLength={80} placeholder="On-call" value={draft.name} onChange={(e) => set({ name: e.target.value })} /></label>
        {kind.secret && <label><span>{kind.secret}</span><input type="password" autoComplete="off" maxLength={2048} placeholder={initial ? "Stored. Leave empty to keep it" : kind.secretHint} value={draft.secret} onChange={(e) => set({ secret: e.target.value })} />
          {draft.kind === "pagerduty" && <small className="muted">A warning, its turning critical and its end are one incident in PagerDuty.</small>}</label>}
        {draft.kind === "pagerduty" ? <label><span>{kind.target}</span><select value={draft.target} onChange={(e) => set({ target: e.target.value })}><option value="us">US</option><option value="eu">EU</option></select></label>
          : kind.target && <label><span>{kind.target}</span><input required value={draft.target} placeholder={kind.targetHint} onChange={(e) => set({ target: e.target.value })} /></label>}
        {draft.kind === "webhook" && <label><span>Signing secret (optional)</span><input type="password" autoComplete="off" maxLength={256} placeholder={initial?.signed ? "Stored. Leave empty to keep it" : ""} value={draft.signing_secret} onChange={(e) => set({ signing_secret: e.target.value })} />
          <small className="muted">Requests then carry an HMAC-SHA256 signature the receiver can check.</small></label>}
        <fieldset className="obs-channel-choice"><legend>Teams that use it</legend>
          {!teamList.length && <small className="muted">No team has a workspace yet.</small>}
          {teamList.map((team) => <label key={team} className="obs-check-row"><input type="checkbox" checked={draft.teams.includes(team)} onChange={(e) => set({ teams: toggled(draft.teams, team, e.target.checked) })} /><span>{team}</span></label>)}
        </fieldset>
        <label className="obs-check-row"><input type="checkbox" checked={draft.all_alerts} onChange={(e) => set({ all_alerts: e.target.checked })} />
          <span>Send every alert of these teams' workspaces <small className="muted">Off: only monitors that choose this channel send here.</small></span></label>
        <label className="obs-check-row"><input type="checkbox" checked={draft.enabled} onChange={(e) => set({ enabled: e.target.checked })} /><span>Channel is on</span></label>
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={problem !== ""} title={problem || undefined}>Save channel</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
          {problem && <small className="muted">{problem}</small>}
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

export function NotifyChannels({ api, channels, emailReady, serverEnabled, teams, showToast, onChange }: {
  api: ObservabilityApi; channels: ObsNotifyChannel[]; emailReady: boolean; serverEnabled: boolean; teams: string[]; showToast: (message: string) => void; onChange: () => void;
}) {
  const [editing, setEditing] = useState<ObsNotifyChannel | "new" | null>(null);
  const [testing, setTesting] = useState<number | null>(null);
  const [results, setResults] = useState<Record<number, { sent: boolean; error: string }>>({});

  async function test(c: ObsNotifyChannel) {
    setTesting(c.id);
    let result = { sent: false, error: "" };
    try { result = await api.testNotifyChannel(c.id); } catch (err) { result.error = (err as Error).message; }
    setResults((r) => ({ ...r, [c.id]: result }));
    setTesting(null);
  }
  async function remove(c: ObsNotifyChannel) {
    if (!window.confirm(`Delete channel "${c.name}"? Monitors that chose only this channel go back to the usual ones.`)) return;
    try { await api.deleteNotifyChannel(c.id); onChange(); showToast("Channel deleted"); } catch (err) { showToast((err as Error).message); }
  }

  return <>
    <div className="obs-dash-head"><h4>Channels</h4><button type="button" className="btn btn-primary" onClick={() => setEditing("new")}>New channel</button></div>
    <p className="muted">Slack, email, Telegram, PagerDuty and webhooks. A monitor can also choose its own.</p>
    {!channels.length ? <p className="muted obs-empty">No channels yet. Alerts go only to the Teams chats below.</p> :
      <ul className="obs-channel-list">{channels.map((c) => { const result = results[c.id]; return <li key={c.id} className={`obs-channel ${c.enabled ? "" : "is-off"}`}>
        <span className="obs-channel-mark" aria-hidden="true">{CHANNEL_KINDS[c.kind].mark}</span>
        <div>
          <span className="obs-manage-name"><strong>{c.name}</strong>{!c.enabled && <span className="obs-chip">Off</span>}</span>
          <small className="muted">{[CHANNEL_KINDS[c.kind].label, channelTarget(c)].filter(Boolean).join(" · ")}</small>
          <small>{c.all_alerts ? "Every alert of" : "Only monitors that choose it, for"} {c.teams.join(", ")}</small>
        </div>
        <div className="button-row">
          <button type="button" className="btn btn-secondary" disabled={!serverEnabled || testing !== null} title={serverEnabled ? undefined : "Sending is disabled on the server"} onClick={() => void test(c)}>{testing === c.id ? "Sending…" : "Send test"}</button>
          <button type="button" className="btn btn-secondary" onClick={() => setEditing(c)}>Edit</button>
          <button type="button" className="btn btn-secondary" onClick={() => void remove(c)}>Delete</button>
        </div>
        {result && <small role="status" className={`obs-channel-result ${result.sent ? "is-ok" : "is-bad"}`}>{result.sent ? "Test sent. Check that it arrived." : `Test failed: ${result.error}`}</small>}
      </li>; })}</ul>}
    {editing && <ChannelEditor api={api} initial={editing === "new" ? null : editing} emailReady={emailReady} teams={teams}
      onSaved={() => { if (editing !== "new") setResults(({ [editing.id]: _, ...rest }) => rest); setEditing(null); onChange(); showToast("Channel saved"); }} onClose={() => setEditing(null)} />}
  </>;
}
