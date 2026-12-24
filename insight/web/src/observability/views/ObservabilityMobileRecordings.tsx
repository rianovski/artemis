// The Session Replay tab, laid out as Datadog's "Search Recordings": a filter
// card over the sessions the page holds, then one row per session with Play
// (Replay once seen in this browser), who it was with their avatar, chips
// with the OS and framework logos and the country's flag, the first and last
// screen, and its view, action, error and frustration counts.
import { useMemo, useState } from "react";
import type { ObsMobileSession } from "../api/observability.ts";
import { TROUBLES, filterRecordings, osName, spent, userOf, type Platform, type RecordingFilter } from "../domain/mobileRecordings.ts";
import { Avatar, ControlMark, Flag, FrameworkLogo, OsLogo, PhoneMark, frameworkLabel } from "./mobileBrand.tsx";
import { countryNameOf } from "./mobileCountry.ts";
import { Paged } from "../components/Pager.tsx";

const WATCHED = "obs.mobile.watched";

/** Sessions watched in this browser; a convenience only, so a blocked storage just forgets. */
export function readWatched(): Set<string> {
  try { return new Set(JSON.parse(localStorage.getItem(WATCHED) ?? "[]") as string[]); } catch { return new Set(); }
}

export function markWatched(id: string) {
  try {
    const seen = [...readWatched()].filter((v) => v !== id);
    localStorage.setItem(WATCHED, JSON.stringify([...seen.slice(-499), id]));
  } catch { /* storage blocked: nothing to remember */ }
}

/** "Nov 13, 3:53 pm", as Datadog writes it. */
export function when(iso: string): string {
  return new Date(iso).toLocaleString("en-US", { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }).replace(/\s?(AM|PM)$/, (_, m: string) => ` ${m.toLowerCase()}`);
}

type Pick = (key: string, value: string) => void;

/** A session attribute as a chip; clicking it narrows the page to it. */
export function Chip({ k, v, pick, children, title }: { k?: string; v?: string; pick?: Pick; children: React.ReactNode; title?: string }) {
  if (pick && k && v) return <button type="button" className="obs-dd-chip" title={title ?? `Show only ${k}:${v}`} onClick={(e) => { e.stopPropagation(); pick(k, v); }}>{children}</button>;
  return <span className="obs-dd-chip" title={title}>{children}</span>;
}

export function SessionChips({ s, pick }: { s: ObsMobileSession; pick?: Pick }) {
  return <span className="obs-dd-chips">
    {s.version && <Chip k="version" v={s.version} pick={pick}><span className="obs-dd-chip-key">version:</span>{s.version}</Chip>}
    {s.os && <Chip k="os" v={osName(s.os)} pick={pick} title={s.os}><OsLogo os={s.os} /> {osName(s.os) || s.os}</Chip>}
    {/* A native app is what its OS already says. */}
    {s.framework === "react-native" && <Chip title="Built with React Native"><FrameworkLogo framework={s.framework} os={s.os} /> {frameworkLabel(s.framework, s.os)}</Chip>}
    {s.device && <Chip k="model" v={s.device} pick={pick}><PhoneMark /> {s.device}</Chip>}
    {s.country && s.country !== "Unknown" && <Chip k="country" v={s.country} pick={pick}><Flag code={s.country} /> {countryNameOf(s.country)}</Chip>}
  </span>;
}

export function UserChip({ s }: { s: ObsMobileSession }) {
  const user = userOf(s);
  return <span className="obs-dd-user"><Avatar seed={user || s.id} /><span>{user || "Anonymous user"}</span></span>;
}

const TIME_SPENT: Array<[string, number]> = [["All", 0], [">=10s", 10], [">=45s", 45], [">=1m", 60], [">=5m", 300]];
const ACTIONS: Array<[string, number]> = [["All", 0], [">=1", 1], [">=4", 4], [">=10", 10]];

export function Recordings({ sessions, onWatch, pick, rangeLabel }: { sessions: ObsMobileSession[]; onWatch: (id: string, app: string) => void; pick: Pick; rangeLabel: string }) {
  const [f, setF] = useState<RecordingFilter>({});
  const [watched] = useState(readWatched);
  const shown = useMemo(() => filterRecordings(sessions, f), [sessions, f]);
  const screens = useMemo(() => sessions.flatMap((s) => [s.initial_screen, s.last_screen]).filter((v, i, all): v is string => !!v && all.indexOf(v) === i).sort(), [sessions]);
  const set = (patch: Partial<RecordingFilter>) => setF({ ...f, ...patch });
  const chosen = Object.values(f).some((v) => v !== undefined && v !== "" && v !== 0);
  return <div className="obs-dd-recordings">
    <section className="obs-dd-filter" aria-label="Filter recordings">
      <h4>Narrow the visits</h4>
      <div className="obs-dd-filter-row">
        <span className="obs-dd-field is-range"><span className="obs-dd-field-label">Time range</span><span className="obs-dd-field-box"><span className="obs-dd-range-chip">{rangeLabel}</span>Set at the top of the page</span></span>
        <label className="obs-dd-field is-grow"><span className="obs-dd-field-label">User</span>
          <input type="search" className="obs-dd-field-box" value={f.user ?? ""} placeholder="Search for sessions by user" onChange={(e) => set({ user: e.target.value })} /></label>
        <label className="obs-dd-field"><span className="obs-dd-field-label">Platform</span>
          <select className={`obs-dd-field-box${f.platform ? " is-set" : ""}`} value={f.platform ?? ""} onChange={(e) => set({ platform: e.target.value as Platform | "" })}>
            <option value="">All</option><option value="ios">iOS</option><option value="android">Android</option></select></label>
        <label className="obs-dd-field"><span className="obs-dd-field-label">Has replay</span>
          <select className={`obs-dd-field-box${f.replay ? " is-set" : ""}`} value={f.replay ?? ""} onChange={(e) => set({ replay: e.target.value as RecordingFilter["replay"] })}>
            <option value="">All</option><option value="yes">true</option><option value="no">false</option></select></label>
        <label className="obs-dd-field"><span className="obs-dd-field-label">Time spent</span>
          <select className={`obs-dd-field-box${f.minSeconds ? " is-set" : ""}`} value={f.minSeconds ?? 0} onChange={(e) => set({ minSeconds: Number(e.target.value) })}>
            {TIME_SPENT.map(([label, value]) => <option key={value} value={value}>{label}</option>)}</select></label>
        <label className="obs-dd-field"><span className="obs-dd-field-label">Action count</span>
          <select className={`obs-dd-field-box${f.minActions ? " is-set" : ""}`} value={f.minActions ?? 0} onChange={(e) => set({ minActions: Number(e.target.value) })}>
            {ACTIONS.map(([label, value]) => <option key={value} value={value}>{label}</option>)}</select></label>
        {chosen && <button type="button" className="obs-dd-clear" onClick={() => setF({})}>Clear</button>}
      </div>
      <h4>Visits that went wrong</h4>
      <div className="obs-dd-quick" role="group" aria-label="Sessions that went wrong">
        {TROUBLES.map(([key, label, test]) => { const n = sessions.filter(test).length; const on = f.trouble === key;
          return <button key={key} type="button" aria-pressed={on} className={`obs-dd-quickbtn${on ? " is-on" : ""}`} disabled={!n && !on} onClick={() => set({ trouble: on ? "" : key })}>{label}<span>{n}</span></button>; })}
      </div>
      <h4>Started or ended on</h4>
      <label className="obs-dd-where"><span className="obs-dd-where-step">1</span><span className="obs-sr-only">First or last screen</span>
        <select value={f.screen ?? ""} onChange={(e) => set({ screen: e.target.value })}>
          <option value="">Select a screen</option>{screens.map((s) => <option key={s} value={s}>{s}</option>)}</select></label>
    </section>

    <p className="obs-dd-showing"><span className="obs-dd-play-dot"><ControlMark name="play" size={10} /></span>
      {shown.length ? <><strong>{shown.length}</strong> {shown.length === 1 ? "session" : "sessions"}</> : "No session matches these filters"}
      {shown.length > 0 && <span className="muted"> · {shown.filter((s) => s.replay).length} with replay</span>}</p>

    {shown.length > 0 && <Paged rows={shown} reset={JSON.stringify(f)}>{(page, pager) => <><div className="obs-dd-table-wrap"><table className="obs-dd-table">
      <thead><tr><th>Time spent</th><th>Session details</th><th className="num">Screens</th><th className="num">Actions</th><th className="num">Errors</th><th className="num">Frustration</th></tr></thead>
      <tbody>{page.map((s) => {
        const seen = watched.has(s.id);
        const errors = s.errors + s.crashes + s.anrs;
        return <tr key={`${s.app}/${s.id}`} onClick={() => onWatch(s.id, s.app)}>
          <td className="obs-dd-spent">
            <button type="button" className={`obs-dd-watch${seen ? " is-seen" : ""}${s.replay ? "" : " is-bare"}`} onClick={(e) => { e.stopPropagation(); onWatch(s.id, s.app); }}
              aria-label={`${s.replay ? (seen ? "Replay" : "Play") : "Open"} the session of ${userOf(s) || "an anonymous user"}`}>
              {s.replay ? <ControlMark name={seen ? "rewatch" : "play"} size={seen ? 16 : 14} /> : <ControlMark name="eye" size={16} />}{s.replay ? (seen ? "Replay" : "Play") : "Events"}
            </button>
            <span className="obs-dd-clock"><svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8"><circle cx="12" cy="12" r="9" /><path d="M12 7v5l3 2" /></svg>{spent(s.duration_ms)}</span>
          </td>
          <td><div className="obs-dd-details">
            <UserChip s={s} />
            <SessionChips s={s} pick={pick} />
            <span className="obs-dd-visits">
              <span>{when(s.first_seen)}</span>
              {(s.initial_screen || s.last_screen) && <><span className="obs-dd-sep" aria-hidden="true" />
                <span>First screen <span className="obs-dd-screen">{s.initial_screen || "-"}</span></span>
                <span aria-hidden="true">→</span>
                <span>Last screen <span className="obs-dd-screen">{s.last_screen || "-"}</span></span></>}
            </span>
          </div></td>
          <td className="num">{s.screens}</td>
          <td className="num">{s.actions}</td>
          <td className={`num${errors ? " is-bad" : ""}`}>{errors}</td>
          <td className={`num${s.frustrations ? " is-warn" : ""}`}>{s.frustrations}</td>
        </tr>;
      })}</tbody>
    </table></div>{pager}</>}</Paged>}
  </div>;
}
