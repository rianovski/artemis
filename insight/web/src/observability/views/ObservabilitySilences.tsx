import { useState, type FormEvent } from "react";
import { Dialog } from "../components/Dialog.tsx";
import { Icon } from "../components/Icon.tsx";
import type { ObsMonitor, ObsSilence, ObsSilenceInput } from "../api/observability.ts";
import { DAYS, TARGETS, fromLocalField, silenceProblem, silenceSchedule, silenceScope, silenceState, silenceTarget, silenceToSave, timeZones, toLocalField } from "../domain/observabilitySilences.ts";
import { Segmented } from "./observabilityKit.tsx";

// Silences: maintenance windows and quiet hours. Monitors are still checked and
// their history still written; only the messages are held back.

const LENGTHS = [[1, "1 hour"], [2, "2 hours"], [4, "4 hours"], [8, "8 hours"], [24, "1 day"]] as const;

export function SilenceEditor({ start, isNew, monitors, labels, onSave, onClose }: {
  start: ObsSilenceInput; isNew: boolean; monitors: ObsMonitor[]; labels: string[]; onSave: (s: ObsSilenceInput) => Promise<void>; onClose: () => void;
}) {
  const [draft, setDraft] = useState(start);
  const [target, setTarget] = useState(silenceTarget(start));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const set = (change: Partial<ObsSilenceInput>) => setDraft((d) => ({ ...d, ...change }));
  const [labelKey = labels[0] ?? "", labelValue = ""] = Object.entries(draft.labels)[0] ?? [];
  const problem = silenceProblem(draft, target);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true); setError("");
    try { await onSave(silenceToSave(draft, target, start)); }
    catch (err) { setError((err as Error).message); setBusy(false); }
  }

  return <Dialog label={isNew ? "New silence" : "Edit silence"} className="obs-incident-dialog" onClose={() => { if (!busy) onClose(); }}>
    <h3>{isNew ? "New silence" : "Edit silence"}</h3>
    <p className="muted">Monitors keep checking and their history stays. What is still wrong when the silence ends is announced then.</p>
    <form onSubmit={submit}>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <label><span>What it is for</span><input required maxLength={120} placeholder="Database upgrade" value={draft.name} onChange={(e) => set({ name: e.target.value })} /></label>
        <div className="obs-silence-when">
          <label><span>Silence</span><select value={target} onChange={(e) => setTarget(e.target.value as typeof target)}>{TARGETS.map(([key, text]) => <option key={key} value={key}>{text}</option>)}</select></label>
          {target === "monitor" && <label><span>Monitor</span><select value={draft.monitor_id} onChange={(e) => set({ monitor_id: Number(e.target.value) })}><option value={0}>Choose one</option>{monitors.map((m) => <option key={m.id} value={m.id}>{m.name}</option>)}</select></label>}
          {target === "service" && <label><span>Service</span><input maxLength={253} placeholder="orders-api, or orders-*" value={draft.service} onChange={(e) => set({ service: e.target.value })} /></label>}
          {target === "host" && <label><span>Host</span><input maxLength={253} placeholder="node-3, or node-*" value={draft.host} onChange={(e) => set({ host: e.target.value })} /></label>}
          {target === "label" && <>
            <label><span>Label</span><select value={labelKey} onChange={(e) => { const { [labelKey]: _, ...rest } = draft.labels; set({ labels: { [e.target.value]: labelValue, ...rest } }); }}>{labels.map((l) => <option key={l}>{l}</option>)}</select></label>
            <label><span>Value</span><input maxLength={253} placeholder="payments, or pay*" value={labelValue} onChange={(e) => set({ labels: { ...draft.labels, [labelKey]: e.target.value } })} /></label>
          </>}
        </div>
        <Segmented label="How often" value={draft.repeats ? "repeats" : "once"} onChange={(v) => {
          const repeats = v === "repeats", from = new Date();
          set({ repeats, starts_at: repeats ? null : from.toISOString(), ends_at: repeats ? null : new Date(from.getTime() + 3600000).toISOString() });
        }} options={[["once", "Once"], ["repeats", "Every week"]] as const} />
        {!draft.repeats ? <>
          <div className="obs-silence-when">
            <label><span>From</span><input required type="datetime-local" value={toLocalField(draft.starts_at)} onChange={(e) => set({ starts_at: fromLocalField(e.target.value) })} /></label>
            <label><span>To</span><input required type="datetime-local" value={toLocalField(draft.ends_at)} onChange={(e) => set({ ends_at: fromLocalField(e.target.value) })} /></label>
          </div>
          <div className="obs-silence-presets" role="group" aria-label="How long">{LENGTHS.map(([hours, text]) =>
            <button key={hours} type="button" onClick={() => { const from = draft.starts_at ?? new Date().toISOString(); set({ starts_at: from, ends_at: new Date(Date.parse(from) + hours * 3600000).toISOString() }); }}>{text}</button>)}</div>
        </> : <>
          <div className="obs-silence-days" role="group" aria-label="Days it starts on">{DAYS.map(([day, name]) =>
            <button key={day} type="button" aria-pressed={draft.days.includes(day)} onClick={() => set({ days: draft.days.includes(day) ? draft.days.filter((d) => d !== day) : [...draft.days, day] })}>{name}</button>)}</div>
          <div className="obs-silence-when">
            <label><span>From</span><input required type="time" value={draft.from} onChange={(e) => set({ from: e.target.value })} /></label>
            <label><span>To</span><input required type="time" value={draft.to} onChange={(e) => set({ to: e.target.value })} /></label>
            <label><span>Time zone</span><select value={draft.timezone} onChange={(e) => set({ timezone: e.target.value })}>{timeZones(draft.timezone).map((z) => <option key={z}>{z}</option>)}</select></label>
          </div>
        </>}
        {!problem && <small className="muted">{silenceSchedule(draft)}</small>}
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row">
          <button type="submit" className="btn btn-primary" disabled={problem !== ""}>Save silence</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
          {problem && <small className="muted">{problem}</small>}
        </div>
      </fieldset>
    </form>
  </Dialog>;
}

export function SilencesSection({ silences, monitors, canEdit, onNew, onEdit, onDelete }: {
  silences: ObsSilence[]; monitors: ObsMonitor[]; canEdit: boolean; onNew: (repeats: boolean) => void; onEdit: (s: ObsSilence) => void; onDelete: (s: ObsSilence) => void;
}) {
  return <section className="obs-silences" aria-label="Silences">
    <div className="obs-dash-head">
      <div className="obs-section-head"><h3>Silences</h3><span className="muted">Maintenance windows and quiet hours: monitors keep checking, nobody is told</span></div>
      {canEdit && <div className="button-row"><button type="button" className="btn btn-secondary" onClick={() => onNew(true)}>Quiet hours</button><button type="button" className="btn btn-secondary" onClick={() => onNew(false)}>Maintenance window</button></div>}
    </div>
    {!silences.length ? <p className="muted obs-empty">No silences. Alerts are sent at any time.</p> :
      <ul className="obs-channel-list">{silences.map((s) => { const state = silenceState(s); return <li key={s.id} className={`obs-channel ${s.active ? "is-active" : s.next ? "" : "is-off"}`}>
        <span className="obs-channel-mark"><Icon name={s.repeats ? "moon" : "clock"} /></span>
        <div>
          <span className="obs-manage-name"><strong>{s.name}</strong><span className={`obs-chip ${s.active ? "is-warn" : ""}`}>{state.label}</span></span>
          <small>{silenceScope(s, monitors)}</small>
          <small className="muted">{silenceSchedule(s)}{s.repeats && state.detail && `; ${state.detail}`}</small>
        </div>
        {canEdit && <div className="button-row">
          {(s.active || s.next) && <button type="button" className="btn btn-secondary" onClick={() => onEdit(s)}>Edit</button>}
          <button type="button" className="btn btn-secondary" onClick={() => onDelete(s)}>{s.active ? "End now" : "Delete"}</button>
        </div>}
      </li>; })}</ul>}
  </section>;
}
