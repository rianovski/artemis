import { useMemo, useState } from "react";
import { Icon } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObsIncident, ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { incidentReport, incidentStory, lastChange, relative, storyMarks, storyRange, storyWindow, worstTone, type StoryLane } from "../domain/incidentStory.ts";
import { usePageData } from "./observabilityShared.tsx";

// What went on around an incident: releases, faults and what the team did as
// three lanes on one time axis, then the same as a list, and a report of it to
// copy or download.

const LANES: ReadonlyArray<readonly [StoryLane, string]> = [["change", "Changes"], ["trouble", "Trouble"], ["team", "Team"]];
/** Rows shown before "Show all"; the service's own come first into them. */
const ROWS = 8;
const named = (items: Array<{ at: number; title: string }>) => items.map((s) => `${hour(s.at)} ${s.title}`).join("\n");
const hour = (ms: number) => new Date(ms).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });

export function IncidentStory({ api, workspace, incident, now }: { api: ObservabilityApi; workspace: ObsWorkspace; incident: ObsIncident; now: number }) {
  const w = storyWindow(incident, now);
  const range = storyRange(w);
  const events = usePageData(() => api.events(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range]);
  const monitors = usePageData(() => api.monitors(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, range]);
  const [all, setAll] = useState(false);
  const [picked, setPicked] = useState("");
  const [copied, setCopied] = useState("");
  const story = useMemo(() => incidentStory(incident, w, events.data?.events ?? [], monitors.data?.events ?? []),
    // The window moves with every render of a running incident; its range key once a minute.
    [incident, range, events.data, monitors.data]);
  const change = lastChange(story, w);
  const place = (ms: number) => `${Math.min(100, Math.max(0, (ms - w.from) / (w.to - w.from) * 100))}%`;
  const marks = LANES.flatMap(([lane]) => storyMarks(story.filter((s) => s.lane === lane), w).map((items) => ({ lane, items, key: `${lane}${items[0]!.at}${items[0]!.title}` })));
  const shown = marks.find((m) => m.key === picked);
  const facts = story.filter((s) => s.lane !== "team");
  const first = [...facts].sort((a, b) => Number(b === change) - Number(a === change) || Number(b.own) - Number(a.own) || Math.abs(a.at - w.opened) - Math.abs(b.at - w.opened)).slice(0, ROWS);
  const rows = all ? facts : facts.filter((s) => first.includes(s));
  const report = () => incidentReport(incident, w, story, Date.now());
  const copy = () => {
    const failed = () => setCopied("The browser did not allow copying: download it instead.");
    if (!navigator.clipboard) { failed(); return; }
    navigator.clipboard.writeText(report()).then(() => setCopied("Report copied."), failed);
  };
  const download = () => {
    const url = URL.createObjectURL(new Blob([report()], { type: "text/markdown" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `incident-${incident.id}.md`;
    a.click();
    URL.revokeObjectURL(url);
  };
  return <section className="obs-inc-section obs-story">
    <div className="obs-story-head"><h5>Around that time</h5>
      <div className="button-row">
        <button type="button" className="btn btn-secondary" onClick={copy}><Icon name="clipboard" />Copy report</button>
        <button type="button" className="btn btn-secondary" onClick={download}><Icon name="download" />Download</button>
      </div>
    </div>
    {copied && <small className="muted" role="status">{copied}</small>}
    {!events.data && !events.error ? <Skeleton lines={4} /> : <>
      {change ? <p className="obs-story-lead"><Icon name="rocket" /><span><strong>{change.title}</strong> {relative(change.at, w.opened)} it was opened{change.own ? "" : ", in another service"}. The last {change.release ? "release" : "change"} before the incident: look there first.</span></p>
        : <p className="muted">No release or scaling was seen in the hour before it was opened.</p>}
      <div className="obs-story-chart" role="group" aria-label="What happened, on one time axis">
        {LANES.map(([lane, label]) => <div key={lane} className="obs-story-lane">
          <span>{label}</span>
          <div className="obs-story-track">
            <i className="obs-story-span" style={{ left: place(w.opened), right: `calc(100% - ${place(w.ended ?? w.to)})` }} />
            {marks.filter((m) => m.lane === lane).map((m) => <button key={m.key} type="button" className={`is-${lane === "change" ? "change" : worstTone(m.items)}${m.items.some((s) => s.own) ? "" : " is-other"}${m.items.length > 1 ? " is-many" : ""}${picked === m.key ? " is-picked" : ""}`} style={{ left: place(m.items[0]!.at) }}
              aria-pressed={picked === m.key} aria-label={named(m.items)} title={named(m.items)} onClick={() => setPicked(picked === m.key ? "" : m.key)}>{m.items.length > 1 ? m.items.length : null}</button>)}
          </div>
        </div>)}
        <div className="obs-story-axis" aria-hidden="true"><span /><div><time>{hour(w.from)}</time><time style={{ left: place(w.opened) }}>opened {hour(w.opened)}</time><time>{w.ended !== null || w.to < now - 120_000 ? hour(w.to) : "now"}</time></div></div>
      </div>
      {shown && <div className="obs-story-picked" role="status">{shown.items.map((s) => <p key={`${s.at}${s.title}`}><time>{hour(s.at)}</time> <strong>{s.title}</strong>{s.detail && s.detail !== "monitor" ? ` · ${s.detail}` : ""}{s.count > 1 ? ` · ${s.count} times, last ${hour(s.last)}` : ""}</p>)}</div>}
      {rows.length > 0 && <ul className="obs-story-list">{rows.map((s) => <li key={`${s.at}${s.title}`} className={s === change ? "is-lead" : undefined}>
        <time dateTime={new Date(s.at).toISOString()}>{hour(s.at)}</time><i className={`is-${s.lane === "change" ? "change" : s.tone}`} aria-hidden="true" />
        <span><strong>{s.title}</strong>{s.count > 1 && <span className="obs-tab-count">{s.count}×</span>}{s.detail && s.detail !== "monitor" && <small className="muted obs-block">{s.detail}</small>}</span>
        <small className="muted">{relative(s.at, w.opened)}</small>
      </li>)}</ul>}
      {facts.length > first.length && <button type="button" className="btn btn-secondary obs-story-more" onClick={() => setAll(!all)}>{all ? "Show the closest" : `Show all ${facts.length}`}</button>}
      {events.error && <small className="muted">Releases and faults could not be read: {events.error}</small>}
    </>}
  </section>;
}
