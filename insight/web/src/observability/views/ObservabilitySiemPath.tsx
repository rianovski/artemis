import { useState } from "react";
import { Icon, type IconName } from "../components/Icon.tsx";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsSiemPath, ObsSiemPaths, ObsSiemPathTarget, ObsWorkspace } from "../api/observability.ts";
import { severityTone } from "../domain/observabilitySiem.ts";
import { MOVE_LABELS, moveIsStrong, moveText, pathLinks, pathSpan, pathSteps, pathTitle, span, type PathStep } from "../domain/siemPath.ts";
import { useWidth } from "./ObservabilityRootCause.tsx";
import { SeverityChip, SignalPanel, StatusChip } from "./ObservabilitySiem.tsx";
import { EmptyCard, LoadError, usePageData } from "./observabilityShared.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { useObsNav } from "./observabilityEntity.tsx";

// Security › Signals › Attack path: the signals that belong to one intrusion,
// drawn as lanes (what was touched) by order of time, with the moves between.

const ICONS: Record<ObsSiemPathTarget["kind"], IconName> = { workload: "service", host: "host", database: "database", cloud: "cloud" };
const KINDS: Record<ObsSiemPathTarget["kind"], string> = { workload: "workload", host: "host", database: "database", cloud: "Azure" };
const clock = (iso: string) => new Date(iso).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
const day = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const LANE = 88, COLUMN = 64;

const MISSING: Record<string, string> = {
  addresses: "Pod and node addresses could not be read right now, so logins that came from a workload may be missing.",
  connections: "Connections between workloads could not be read right now, so moves inside the cluster may be missing.",
};

export function AttackPathTab({ api, workspace, range, tick, canTriage }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; canTriage: boolean }) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSiemPaths>(() => api.siemPaths(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick, version]);
  const [state, setState] = useUrlFilter<{ path?: string; signal?: number }>("siem-path", {});
  const nav = useObsNav();
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const open = (signal: number | undefined) => setState({ ...state, signal });
  const panel = state.signal ? <SignalPanel key={state.signal} api={api} workspace={workspace} id={state.signal} canTriage={canTriage} onOpen={open} onChanged={() => setVersion((v) => v + 1)} onClose={() => open(undefined)} /> : null;
  const missing = data.missing.map((m) => MISSING[m]).filter(Boolean);
  const notes = <>
    {missing.map((m) => <p key={m} className="notice warning">{m}</p>)}
    {data.cut && <p className="notice">More targets have signals than can be compared: these are the most severe and newest. A shorter range shows the rest.</p>}
  </>;
  const alone = data.alone > 0 && <p className="muted">{data.alone === 1 ? "1 other workload, host or database has" : `${data.alone} other workloads, hosts and databases have`} signals with nothing linking them to another. {nav?.view && <button type="button" className="button-link" onClick={() => nav.view("siem")}>See all signals</button>}</p>;
  if (!data.paths.length) return <div className="obs-page">
    {notes}
    <EmptyCard icon="lock" tone="ok" title="No signals that lead from one target to another">
      <small className="muted obs-block">When signals on two workloads, hosts or databases share an address, an account or a connection, they are drawn here as one path, in the order they happened.</small>
      {alone}
    </EmptyCard>
    {panel}
  </div>;
  // A path is known by where it began, which stays while it grows.
  const path = data.paths.find((p) => p.targets[0].key === state.path) ?? data.paths[0];
  return <div className="obs-page">
    {notes}
    {data.paths.length > 1 && <div className="obs-path-picker" role="group" aria-label="Attack paths">{data.paths.map((p) => <button key={p.targets[0].key} type="button" aria-pressed={p === path} className={`is-${severityTone(p.severity)}`} onClick={() => setState({ path: p.targets[0].key })}>
      <strong>{pathTitle(p, pathSteps(p, data.signals))}</strong>
      <small>{p.targets.length} targets · from {day(p.from)}</small>
    </button>)}</div>}
    <PathCards key={path.targets[0].key} path={path} data={data} onOpen={open} />
    {alone}
    {panel}
  </div>;
}

function PathCards({ path, data, onOpen }: { path: ObsSiemPath; data: ObsSiemPaths; onOpen: (id: number) => void }) {
  const [play, setPlay] = useState(0);
  const [hot, setHot] = useState<number | null>(null);
  const steps = pathSteps(path, data.signals);
  const links = pathLinks(path, steps);
  const cols = steps.length;
  // Drawn in pixels: a stretched drawing would bend the lines and their dashes.
  const [scroll, room] = useWidth();
  const width = Math.max(room, cols * COLUMN), lanes = LANE * path.targets.length;
  const x = (s: PathStep) => ((s.n - 0.5) * width) / cols, y = (s: PathStep) => (s.lane + 0.5) * LANE;
  const delay = (n: number) => ({ animationDelay: `${Math.min(n * 90, 2400)}ms` });
  const arrival = new Map(links.map((l) => [l.to.n, l]));
  return <>
    <section className="card obs-path" aria-label="Attack path">
      <header className="obs-path-head">
        <div>
          <div className="obs-chip-row"><SeverityChip severity={path.severity} /><span className="obs-chip">{path.targets.length} targets</span><span className="obs-chip">{cols} signals over {pathSpan(steps)}</span></div>
          <h3>{pathTitle(path, steps)}</h3>
          <p className="muted">{path.sources.length ? <>First reached from the internet address{path.sources.length > 1 ? "es" : ""} <code>{path.sources.join(", ")}</code>. </> : ""}Began {day(path.from)}, newest detection {day(path.to)}.</p>
        </div>
        <button type="button" className="button" onClick={() => setPlay((v) => v + 1)}><Icon name="refresh" />Replay</button>
      </header>
      <div className="obs-path-board" key={play}>
        <ol className="obs-path-lanes">{path.targets.map((t) => {
          const move = path.moves.find((m) => m.to === t.key);
          return <li key={t.key} style={{ height: LANE }}>
            <span className={`obs-path-icon is-${severityTone(t.severity)}`}><Icon name={ICONS[t.kind]} /></span>
            <span className="obs-path-name"><strong title={t.name}>{t.name}</strong><small>{t.kind === "workload" ? t.namespace : KINDS[t.kind]}{move ? ` · ${MOVE_LABELS[move.evidence] ?? "linked"}` : " · start"}</small></span>
          </li>;
        })}</ol>
        <div className="obs-path-scroll" ref={scroll} tabIndex={0} role="group" aria-label="Signals in the order they happened">
          <div className="obs-path-track" style={{ width, height: lanes + 28 }}>
            {path.targets.map((t, i) => <span key={t.key} className="obs-path-line" style={{ top: (i + 0.5) * LANE }} />)}
            <svg width={width} height={lanes} aria-hidden="true">
              {links.map(({ move, from, to }) => {
                const mid = (x(from) + x(to)) / 2;
                const d = `M${x(from)} ${y(from)} C${mid} ${y(from)} ${mid} ${y(to)} ${x(to)} ${y(to)}`;
                return <g key={move.to} className={hot === to.n ? "is-hot" : undefined}>
                  <path className={`obs-path-draw${moveIsStrong(move) ? "" : " is-weak"}`} d={d} style={delay(to.n)} />
                </g>;
              })}
            </svg>
            {steps.map((s) => <button key={s.signal.id} type="button" className={`obs-path-dot is-${severityTone(s.signal.severity)}${hot === s.n ? " is-hot" : ""}`} style={{ left: x(s), top: y(s), ...delay(s.n) }}
              aria-label={`${s.n}. ${s.signal.title} on ${s.signal.workload}, ${day(s.signal.first_seen)}`} title={`${s.signal.title}\n${day(s.signal.first_seen)}`}
              onMouseEnter={() => setHot(s.n)} onMouseLeave={() => setHot(null)} onFocus={() => setHot(s.n)} onBlur={() => setHot(null)} onClick={() => onOpen(s.signal.id)}>{s.n}</button>)}
            {steps.map((s) => <time key={s.signal.id} dateTime={s.signal.first_seen} style={{ left: x(s) }}>{clock(s.signal.first_seen)}</time>)}
          </div>
        </div>
      </div>
      <p className="muted obs-path-key"><span className="obs-path-sample" /> seen: an address or a machine leads from one to the other <span className="obs-path-sample is-weak" /> likely: a shared node, account or connection. Columns are in order, not to scale.</p>
    </section>
    <section className="card obs-path-steps" aria-label="Step by step">
      <h3>Step by step</h3>
      <ol>{steps.map((s) => {
        const target = path.targets[s.lane], move = arrival.get(s.n)?.move;
        return <li key={s.signal.id} className={`is-${severityTone(s.signal.severity)}${hot === s.n ? " is-hot" : ""}`} onMouseEnter={() => setHot(s.n)} onMouseLeave={() => setHot(null)}>
          <span className="obs-path-n">{s.n}</span>
          <span className="obs-path-when"><strong>{clock(s.signal.first_seen)}</strong><small>{s.n === 1 ? "start" : `+${span(s.after)}`}</small></span>
          <div>
            {move && <p className="obs-path-move"><Icon name="link" />{moveText(move, path.targets)}</p>}
            <div className="obs-finding-head"><button type="button" className="button-link" onClick={() => onOpen(s.signal.id)}>{s.signal.title}</button><SeverityChip severity={s.signal.severity} />{s.signal.status !== "open" && <StatusChip signal={s.signal} />}</div>
            <small className="muted">{target.name}{s.signal.tactic ? ` · ${s.signal.tactic}` : ""}{s.signal.technique_id ? ` · ${s.signal.technique_id}` : ""}</small>
          </div>
        </li>;
      })}</ol>
    </section>
  </>;
}
