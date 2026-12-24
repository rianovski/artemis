import { useMemo, type JSX } from "react";
import type { ObsEvent } from "../api/observability.ts";
import { eventLanes, eventTime, firstTrouble } from "../domain/eventLanes.ts";
import { rangeBounds, spansDays } from "../domain/observabilityQuery.ts";
import { shortSpan } from "../domain/errorInbox.ts";
import { EmptyState } from "./observabilityShared.tsx";

const TICKS = 5;

/** A line per service, host or check with its events in time, the one that moved first on top. */
export function EventLanes({ events, range, labels, colors, tools, onOpen }: { events: ObsEvent[]; range: string; labels: Record<string, string>; colors: Record<string, string>; tools: JSX.Element; onOpen: (event: ObsEvent) => void }) {
  const bounds = rangeBounds(range);
  const from = bounds?.from ?? 0, to = bounds?.to ?? 0;
  const { lanes, left } = useMemo(() => eventLanes(events, from, to), [events, from, to]);
  const start = useMemo(() => firstTrouble(events), [events]);
  const long = spansDays(range);
  const clock = (t: number) => { const date = new Date(t * 1000), time = date.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" }); return long ? `${date.toLocaleDateString("en-GB", { day: "2-digit", month: "short" })} ${time}` : time; };
  const place = (t: number) => `${((t - from) / (to - from)) * 100}%`;
  const kinds = [...new Set(lanes.flatMap((lane) => lane.marks.flatMap((m) => m.events.map((e) => e.kind))))];
  const ticks = Array.from({ length: TICKS }, (_, i) => from + ((i + 0.5) * (to - from)) / TICKS);
  return <article className="card obs-chart obs-event-lanes">
    <div className="obs-chart-heading"><h3>Events</h3>{tools}</div>
    {!lanes.length ? <EmptyState kind="no-data" /> : <>
      {start && <p className="obs-event-first">First trouble at <strong>{clock(eventTime(start.trouble))}</strong>: {start.trouble.title}.{start.release && <> <strong>{shortSpan(start.seconds * 1000)}</strong> earlier, {start.release.title}.</>}</p>}
      <div className="obs-event-lane-rows">
        {lanes.map((lane, i) => <div key={lane.name} className="obs-event-lane" style={{ ["--i" as string]: i }}>
          <span title={lane.name}>{lane.name}</span>
          <div>{ticks.map((t) => <i key={t} className="obs-event-lane-tick" style={{ left: place(t) }} aria-hidden="true" />)}
            {lane.marks.map((m) => { const text = m.events.map((e) => `${clock(eventTime(e))} ${e.title}`).join("\n"); return <button key={m.at} type="button" className={`obs-event-lane-mark is-${m.lead.severity}`} style={{ left: place(m.at), ["--tone" as string]: colors[m.lead.kind] ?? "var(--neutral-400)" }} title={text} aria-label={`${lane.name}: ${text}`} onClick={() => onOpen(m.lead)}>{m.events.length > 1 ? m.events.length : ""}</button>; })}
          </div>
        </div>)}
        <div className="obs-event-lane is-axis" aria-hidden="true"><span /><div>{ticks.map((t) => <small key={t} style={{ left: place(t) }}>{clock(t)}</small>)}</div></div>
      </div>
      <p className="obs-event-lane-legend muted">{kinds.map((kind) => <span key={kind}><i style={{ background: colors[kind] ?? "var(--neutral-400)" }} />{labels[kind] ?? kind}</span>)}{left > 0 && <span>{left} quieter {left === 1 ? "line" : "lines"} not drawn</span>}</p>
    </>}
  </article>;
}
