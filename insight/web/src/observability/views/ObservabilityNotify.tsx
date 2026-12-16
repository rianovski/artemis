import { useState } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsNotifyMessage, ObsNotifyRoute, ObsNotifyStatus } from "../api/observability.ts";
import { notifyChatProblem } from "../domain/observabilityNotify.ts";
import { LoadError, usePageData } from "./observabilityShared.tsx";

// Monitors › Notifications (administrators). Nothing is sent while the switch
// is off or the server-side setting is off; held messages show what would have
// gone out and are never sent later.

const STATUS_LABEL: Record<ObsNotifyStatus, string> = { held: "Held", pending: "Pending", sent: "Sent", failed: "Failed" };
const STATUS_CLASS: Record<ObsNotifyStatus, string> = { held: "", pending: "is-warn", sent: "is-ok", failed: "is-bad" };
const SEVERITY_LABEL = { warn: "Warning", critical: "Critical", resolved: "Resolved" } as const;
const SEVERITY_CLASS = { warn: "is-warn", critical: "is-bad", resolved: "is-ok" } as const;
const CHANNEL_LABEL = { group: "Group chat", dm: "Direct message" } as const;
const clock = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });

function RouteRow({ team, route, onSave }: { team: string; route: ObsNotifyRoute | undefined; onSave: (route: { team_id: string; chat_id: string; dm_critical: boolean }) => Promise<void> }) {
  const [chat, setChat] = useState(route?.chat_id ?? "");
  const [dm, setDm] = useState(route?.dm_critical ?? true);
  const [busy, setBusy] = useState(false);
  const trimmed = chat.trim();
  const problem = notifyChatProblem(trimmed);
  const changed = trimmed !== (route?.chat_id ?? "") || dm !== (route?.dm_critical ?? true);
  async function save() {
    setBusy(true);
    try { await onSave({ team_id: team, chat_id: trimmed, dm_critical: dm }); } finally { setBusy(false); }
  }
  return <tr>
    <td>{team}</td>
    <td><input aria-label={`${team}: Teams group chat id`} className="obs-notify-chat" maxLength={512} placeholder="No chat: nothing is sent for this team" value={chat} aria-invalid={problem !== ""} onChange={(e) => setChat(e.target.value)} />
      {problem && <small className="muted obs-block">{problem}</small>}</td>
    <td><label className="agent-clusters-auto"><input type="checkbox" checked={dm} onChange={(e) => setDm(e.target.checked)} /><span>{dm ? "Yes" : "No"}</span></label></td>
    <td><button type="button" className="btn btn-secondary" disabled={busy || !changed || problem !== ""} onClick={() => void save()}>{trimmed ? "Save" : route ? "Remove" : "Save"}</button></td>
  </tr>;
}

function Outbox({ messages }: { messages: ObsNotifyMessage[] }) {
  if (!messages.length) return <p className="muted obs-empty">No messages yet. A message is recorded each time a monitor turns warning, critical or back to normal for a team with a chat.</p>;
  return <div className="table-wrap aira-analytics-table-shell">
    <table className="aira-analytics-table obs-table">
      <thead><tr><th>When</th><th>Severity</th><th>Monitor</th><th>Team</th><th>Channel</th><th>Status</th><th>Message</th></tr></thead>
      <tbody>{messages.map((m) => <tr key={m.id}>
        <td>{clock(m.created_at)}</td>
        <td><span className={`obs-chip ${SEVERITY_CLASS[m.severity] ?? ""}`}>{SEVERITY_LABEL[m.severity] ?? m.severity}</span></td>
        <td>{m.monitor}<small className="muted obs-block">{m.group}</small></td>
        <td>{m.team}</td>
        <td>{CHANNEL_LABEL[m.channel] ?? m.channel}</td>
        <td><span className={`obs-chip ${STATUS_CLASS[m.status] ?? ""}`}>{STATUS_LABEL[m.status] ?? m.status}</span>{m.last_error && <small className="muted obs-block">{m.last_error}</small>}</td>
        <td className="obs-notify-message">{m.body}</td>
      </tr>)}</tbody>
    </table>
  </div>;
}

export function NotifySection({ api, showToast }: { api: ObservabilityApi; showToast: (message: string) => void }) {
  const [reload, setReload] = useState(0);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const settings = usePageData(() => api.notifySettings(), [api, reload]);
  const outbox = usePageData(() => api.notifyOutbox(), [api, reload]);
  if (settings.error) return <LoadError message={settings.error} />;
  if (!settings.data) return <Skeleton lines={4} />;
  // Not the control plane: nothing to set up here, and nothing failed.
  if (settings.data.control_plane === false) return <section className="obs-notify" aria-label="Notifications">
    <div className="obs-section-head"><h3>Notifications</h3><span className="muted">Teams messages for monitors that turn warning, critical or normal</span></div>
    <p className="muted">Not sent from this server. Notifications are set up and sent on the control-plane instance; the monitors above still show what would fire.</p>
  </section>;
  const { enabled, server_enabled, routes, teams } = settings.data;
  const routeOf = (team: string) => routes.find((r) => r.team_id === team);
  const allTeams = [...new Set([...teams, ...routes.map((r) => r.team_id)])].sort();

  async function setSwitch(next: boolean) {
    setBusy(true);
    try {
      await api.setNotifyEnabled(next, next);
      setConfirming(false);
      setReload((v) => v + 1);
      showToast(next ? "Notifications turned on" : "Notifications turned off");
    } catch (err) { showToast((err as Error).message); }
    finally { setBusy(false); }
  }
  async function saveRoute(route: { team_id: string; chat_id: string; dm_critical: boolean }) {
    try {
      await api.saveNotifyRoute(route);
      setReload((v) => v + 1);
      showToast(route.chat_id ? "Route saved" : "Route removed");
    } catch (err) { showToast((err as Error).message); }
  }

  return <section className="obs-notify" aria-label="Notifications">
    <div className="obs-section-head"><h3>Notifications</h3><span className="muted">Teams messages for monitors that turn warning, critical or normal</span></div>
    <div className="obs-notify-switch">
      <span className={`obs-chip ${enabled ? "is-warn" : ""}`}>{enabled ? "On" : "Off"}</span>
      <div>
        <strong>{enabled ? "Notifications are on" : "Notifications are off"}</strong>
        <small className="muted obs-block">{enabled ? "Messages go out only while the server setting is also enabled." : "Nothing is sent. Messages are recorded as held so you can see what would have gone out."}</small>
      </div>
      <button type="button" className={`btn ${enabled ? "btn-secondary" : "btn-primary"}`} disabled={busy} onClick={() => (enabled ? void setSwitch(false) : setConfirming(true))}>{enabled ? "Turn off" : "Turn on"}</button>
    </div>
    {!server_enabled && <div className="notice" role="status">Sending is also disabled on the server. Nothing is sent, even with the switch on.</div>}

    <h4>Where alerts go</h4>
    <p className="muted">A workspace's alerts go to the teams it is open to. Warnings and critical alerts go to the team's group chat; critical ones also message whoever is on standby today when the box is ticked. A team without a chat gets nothing.</p>
    {!allTeams.length ? <p className="muted obs-empty">No team has a workspace yet.</p> :
      <div className="table-wrap aira-analytics-table-shell">
        <table className="aira-analytics-table obs-table">
          <thead><tr><th>Team</th><th>Teams group chat id</th><th>Critical also messages on-call</th><th><span className="obs-sr-only">Action</span></th></tr></thead>
          <tbody>{allTeams.map((team) => <RouteRow key={`${team}:${routeOf(team)?.chat_id ?? ""}:${routeOf(team)?.dm_critical ?? ""}`} team={team} route={routeOf(team)} onSave={saveRoute} />)}</tbody>
        </table>
      </div>}

    <h4>Messages</h4>
    <p className="muted">The newest 100. Held messages were recorded while a switch was off and are never sent later.</p>
    {outbox.error ? <LoadError message={outbox.error} /> : !outbox.data ? <Skeleton lines={4} /> : <Outbox messages={outbox.data} />}

    {confirming && <Dialog label="Turn on notifications" className="obs-incident-dialog" onClose={() => { if (!busy) setConfirming(false); }}>
      <h3>Turn on notifications</h3>
      <p>Monitor alerts will be sent to Teams: to each team's group chat, and critical ones to whoever is on standby today.</p>
      <p className="muted">Messages recorded while this was off stay held and are not sent. Sending also needs the server setting.</p>
      <div className="button-row">
        <button type="button" className="btn btn-primary" disabled={busy} onClick={() => void setSwitch(true)}>Yes, send alerts to Teams</button>
        <button type="button" className="btn btn-secondary" disabled={busy} onClick={() => setConfirming(false)}>Cancel</button>
      </div>
    </Dialog>}
  </section>;
}
