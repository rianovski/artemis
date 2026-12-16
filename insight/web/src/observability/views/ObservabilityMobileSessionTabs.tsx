// The replay page's troubleshooting tabs, as Sentry's and Datadog's replay
// dev tools lay them out: what went wrong first and the device then, every
// call the session made, its errors with their stacks, and the device's state
// over time. Each row seeks the player to its moment.
import { useState } from "react";
import type { ObsMobileEvent } from "../api/observability.ts";
import { eventLine } from "../domain/mobileRecordings.ts";
import { callSummary, deviceAt, endingOf, eventFacts, exitReason, firstFailure, isError, isFailedCall, msText, type DeviceState } from "../domain/mobileTroubleshoot.ts";
import { ControlMark, EventMark } from "./mobileBrand.tsx";
import type { ReplayControl } from "./ObservabilityMobileReplay.tsx";

const clock = (ms: number) => { const s = Math.max(0, Math.floor(ms / 1000)); return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`; };

function Time({ c, e }: { c: ReplayControl; e: { ms: number } }) {
  return <button type="button" className="obs-dd-seekbtn" onClick={() => c.seek(e.ms)} title="Show this moment in the replay">{clock(e.ms - c.start)}</button>;
}

function DeviceChips({ d }: { d: DeviceState }) {
  const chips: Array<[string, string, boolean]> = [
    ["Network", d.network ?? "", d.network === "Offline"], ["Battery", d.battery ?? "", !!d.battery && parseInt(d.battery, 10) <= 15],
    ["Heat", d.heat ?? "", !!d.heat && !["none", "light"].includes(d.heat)], ["Memory free", d.memoryFree ?? "", !!d.lowMemory],
    ["App memory", d.appMemory ?? "", false], ["Storage free", d.storageFree ?? "", false],
  ];
  const shown = chips.filter(([, v]) => v);
  if (!shown.length) return <p className="muted obs-dd-small">The device sent no vitals before this moment.</p>;
  return <div className="obs-dd-chips">{shown.map(([k, v, bad]) => <span key={k} className={`obs-dd-chip${bad ? " is-bad" : ""}`}><span className="obs-dd-chip-key">{k}:</span>{v}{k === "Memory free" && d.lowMemory ? " (low)" : ""}</span>)}</div>;
}

/** What went wrong first, the device then, the steps before it, and how the session ended. */
export function FailureCard({ c, onTrace }: { c: ReplayControl; onTrace?: (id: string) => void }) {
  const first = firstFailure(c.events);
  const ending = endingOf(c.events);
  if (!first && !ending) return null;
  return <section className="obs-dd-card" aria-label="What went wrong first">
    {first && <>
      <h4 className="obs-dd-card-head"><EventMark icon="error" /> What went wrong first <Time c={c} e={first.event} /></h4>
      <p className="obs-dd-card-lead">{(() => { const l = eventLine(first.event); return <>{l.verb && `${l.verb} `}<strong>{l.subject}</strong>{first.event.screen && <> on <strong>{first.event.screen}</strong></>}</>; })()}</p>
      {first.failedCallsBefore > 0 && <p className="obs-dd-small muted">{first.failedCallsBefore} call{first.failedCallsBefore > 1 ? "s" : ""} had already failed before it.</p>}
      <h5>The device then</h5>
      <DeviceChips d={first.device} />
      {first.before.length > 0 && <><h5>Just before</h5>
        <ol className="obs-dd-steps">{first.before.map((e, i) => { const l = eventLine(e); return <li key={i}><Time c={c} e={e} /><EventMark icon={l.icon} /><span>{l.verb && `${l.verb} `}<strong>{l.subject}</strong>{e.kind === "request" && e.status ? ` · ${e.status}` : ""}</span></li>; })}</ol></>}
      {first.event.trace_id && onTrace && <button type="button" className="obs-dd-linkbtn" onClick={() => onTrace(first.event.trace_id)}>Open the backend trace <ControlMark name="external" size={14} /></button>}
    </>}
    {ending && <p className={`obs-dd-ending is-${ending.tone}`}><EventMark icon="end" /> {ending.text}</p>}
  </section>;
}

export function NetworkTab({ c, onTrace }: { c: ReplayControl; onTrace?: (id: string) => void }) {
  const [failedOnly, setFailedOnly] = useState(false);
  const [open, setOpen] = useState<number | null>(null);
  const calls = c.events.filter((e) => e.kind === "request");
  const shown = failedOnly ? calls.filter(isFailedCall) : calls;
  const sum = callSummary(calls);
  if (!calls.length) return <p className="muted obs-dd-none">This session made no calls the SDK saw.</p>;
  return <div className="obs-dd-tab">
    <div className="obs-dd-kpis">
      <span><strong>{sum.calls}</strong> calls</span>
      <span className={sum.failed ? "is-bad" : ""}><strong>{sum.failed}</strong> failed</span>
      <span className={sum.slow ? "is-warn" : ""}><strong>{sum.slow}</strong> over 3 s</span>
      <span><strong>{msText(sum.p50) || "-"}</strong> median</span>
    </div>
    {sum.worst?.duration_ms !== undefined && <p className="obs-dd-small muted">Slowest: <code>{sum.worst.detail || "a call"}</code> took {msText(sum.worst.duration_ms)}.</p>}
    <label className="obs-dd-toggle"><input type="checkbox" checked={failedOnly} onChange={(e) => setFailedOnly(e.target.checked)} /> Failed only</label>
    <div className="obs-dd-table-wrap"><table className="obs-dd-table obs-dd-net">
      <thead><tr><th>Time</th><th>Call</th><th className="num">Status</th><th className="num">Took</th></tr></thead>
      <tbody>{shown.map((e, i) => { const bad = isFailedCall(e); const slow = (e.duration_ms ?? 0) >= 3000; const isOpen = open === i;
        return [<tr key={i} className={bad ? "is-bad" : slow ? "is-warn" : ""} onClick={() => { c.seek(e.ms); setOpen(isOpen ? null : i); }} aria-expanded={isOpen}>
          <td><Time c={c} e={e} /></td>
          <td className="obs-break"><code>{e.detail || "request"}</code>{e.fields?.graphql_outcome === "error" && <span className="obs-dd-tag is-bad">GraphQL {e.fields.graphql_error_code || "error"}</span>}</td>
          <td className="num">{e.status || (e.fields?.error_type ? "—" : "")}</td>
          <td className="num">{msText(e.duration_ms)}</td>
        </tr>, isOpen && <tr key={`${i}d`} className="obs-dd-net-detail"><td colSpan={4}><Facts e={e} onTrace={onTrace} /></td></tr>]; })}</tbody>
    </table></div>
  </div>;
}

function Facts({ e, onTrace }: { e: ObsMobileEvent; onTrace?: (id: string) => void }) {
  const facts = eventFacts(e);
  return <div className="obs-dd-facts">
    {facts.length > 0 && <dl>{facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>}
    {e.stack && <details open><summary>Stack trace</summary><pre>{e.stack}</pre></details>}
    {e.trace_id && onTrace && <button type="button" className="obs-dd-linkbtn" onClick={(ev) => { ev.stopPropagation(); onTrace(e.trace_id); }}>Open the backend trace <ControlMark name="external" size={14} /></button>}
  </div>;
}

export function ErrorsTab({ c, onTrace }: { c: ReplayControl; onTrace?: (id: string) => void }) {
  const errors = c.events.filter((e) => isError(e) || isFailedCall(e) || (e.kind === "exit" && ["crash", "crash_native", "anr", "low_memory"].includes(e.fields?.exit_reason ?? "")));
  if (!errors.length) return <p className="muted obs-dd-none">Nothing failed in this session.</p>;
  return <ol className="obs-dd-errors">{errors.map((e, i) => { const l = eventLine(e); return <li key={i} className="obs-dd-card">
    <div className="obs-dd-error-head"><Time c={c} e={e} /><EventMark icon={l.icon} /><span className="obs-break">{l.verb && `${l.verb} `}<strong>{l.subject}</strong></span></div>
    {e.screen && <p className="obs-dd-small muted">On {e.screen}</p>}
    <Facts e={e} onTrace={onTrace} />
    <h5>The device then</h5><DeviceChips d={deviceAt(c.events, e.ms)} />
  </li>; })}</ol>;
}

export function DeviceTab({ c }: { c: ReplayControl }) {
  const rows = c.events.filter((e) => e.kind === "vitals" || e.kind === "network" || e.kind === "memory_warning" || e.kind === "exit" || e.kind === "app_start");
  if (!rows.length) return <p className="muted obs-dd-none">The device sent no vitals in this session.</p>;
  const lowest = rows.filter((e) => e.kind === "vitals").map((e) => Number(e.fields?.memory_available_mb)).filter(Number.isFinite);
  return <div className="obs-dd-tab">
    {lowest.length > 0 && <p className="obs-dd-small muted">Free memory went as low as {Math.min(...lowest)} MB.</p>}
    <ol className="obs-dd-device">{rows.map((e, i) => {
      const what = e.kind === "vitals" ? "Device vitals" : e.kind === "memory_warning" ? "Low memory warning" : e.kind === "exit" ? `App ended: ${exitReason(e.fields?.exit_reason)}` : e.kind === "app_start" ? `${e.fields?.start_type === "warm" ? "Warm" : "Cold"} start` : e.fields?.network_online === "false" ? "Went offline" : "Network changed";
      const facts = eventFacts(e).filter(([k]) => k !== "Backend trace");
      return <li key={i} className={e.kind === "memory_warning" || e.fields?.memory_low === "true" || e.fields?.network_online === "false" ? "is-warn" : e.kind === "exit" ? "is-bad" : ""}>
        <Time c={c} e={e} /><div><strong>{what}</strong>{facts.length > 0 && <span className="obs-dd-small muted obs-block">{facts.map(([k, v]) => `${k} ${v}`).join(" · ")}</span>}</div>
      </li>;
    })}</ol>
  </div>;
}
