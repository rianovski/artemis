import { useEffect, useMemo, useState } from "react";
import type { ObsSourceAnswer, ObsSourceRef } from "../api/observability.ts";
import { shortCommit } from "../domain/observabilitySource.ts";
import { diagnoseError } from "../domain/observabilityDiagnose.ts";
import type { Explanation, Go } from "../domain/observabilityExplain.ts";
import { useObsNav } from "./observabilityEntity.tsx";
import { foldFrames, frameLocation, parseStack, type StackFrame } from "../domain/observabilityStack.ts";
import { SetupPointer } from "./ObservabilitySetupGuide.tsx";

// Observability phase 13.2: what an error says, made readable. A stack trace
// leads with the line it failed at and folds library frames; a diagnosis says
// what kind of failure it is and where to look. Both are shared by Error
// Tracking's issue panel and the trace's Errors tab.

const SIDE_LABEL: Record<string, string> = { "this service": "in this service", "a dependency": "in a dependency", "the caller": "from the caller", "the platform": "in the platform", unknown: "" };

export function DiagnosisCard({ type, message, status }: { type: string; message: string; status?: string }) {
  const d = diagnoseError(type, message, status);
  if (!d) return null;
  return <article className="obs-callout is-warn obs-diagnosis">
    <div className="obs-finding-head"><span className="obs-chip is-warn">Likely cause</span><strong>{d.title}</strong>{SIDE_LABEL[d.side] && <span className="obs-chip">{SIDE_LABEL[d.side]}</span>}
      <small className="muted" title="The text this diagnosis matched">matched “{d.evidence}”</small></div>
    <p>{d.meaning}</p>
    <ol className="obs-steps">{d.steps.map((s) => <li key={s}>{s}</li>)}</ol>
  </article>;
}

/** Phase 17.0: where a stack's code lives, and how to read a frame of it. */
export interface StackSource {
  ref: ObsSourceRef;
  read: (frame: Pick<StackFrame, "file" | "fn" | "line">) => Promise<ObsSourceAnswer>;
}

/** A frame at its commit: the lines around it when the hub can read the repository, else a link. */
function FrameCode({ source, frame, auto }: { source: StackSource; frame: StackFrame; auto: boolean }) {
  const [shown, setShown] = useState(auto);
  const [answer, setAnswer] = useState<ObsSourceAnswer | null>(null);
  const [failed, setFailed] = useState("");
  useEffect(() => {
    if (!shown || answer || failed) return;
    let live = true;
    source.read(frame).then((a) => { if (live) setAnswer(a); }, (e: unknown) => { if (live) setFailed(e instanceof Error ? e.message : "The code could not be read."); });
    return () => { live = false; };
  }, [shown, answer, failed, source, frame]);
  if (!shown) return <button type="button" className="obs-link obs-frame-code-toggle" onClick={() => setShown(true)}>Code</button>;
  if (failed) return <small className="muted obs-block">{failed}</small>;
  if (!answer) return <small className="muted obs-block">Reading {frameLocation(frame)} at {shortCommit(source.ref.commit)}…</small>;
  return <div className="obs-frame-code">
    {answer.lines && answer.lines.length > 0 && answer.start !== undefined && <pre className="obs-code" aria-label={`${answer.path} around line ${frame.line}`}>
      {answer.lines.map((l, i) => {
        const n = answer.start! + i;
        return <span key={n} className={n === frame.line ? "obs-code-line is-hit" : "obs-code-line"}><span className="obs-code-no">{n}</span>{l || " "}{"\n"}</span>;
      })}
    </pre>}
    <div className="obs-frame-code-foot">
      <a className="obs-link" href={answer.url} target="_blank" rel="noopener noreferrer">Open {answer.exact ? answer.path : "in git"} at {shortCommit(source.ref.commit)}</a>
      {answer.reason && <small className="muted">{answer.reason}</small>}
    </div>
  </div>;
}

export function StackView({ text, source }: { text: string; source?: StackSource | null }) {
  const stack = useMemo(() => parseStack(text), [text]);
  const [open, setOpen] = useState<Set<number>>(new Set());
  const [raw, setRaw] = useState(false);
  if (!stack.frames.length || raw) return <>
    <pre className="obs-stack">{text}</pre>
    {stack.frames.length > 0 && <button type="button" className="obs-link" onClick={() => setRaw(false)}>Show frames</button>}
  </>;
  const culprit = stack.frames[stack.culprit];
  const groups = foldFrames(stack.frames, stack.culprit);
  let lastCause = 0;
  return <div className="obs-stackview">
    {culprit && <div className="obs-culprit">
      <span className="muted">Failed at</span> <code className="obs-culprit-loc">{frameLocation(culprit)}</code>
      <span className="muted">in</span> <code>{culprit.fn}</code>
      {!culprit.inApp && <small className="muted"> (no application frame found: this is the innermost frame)</small>}
      {source && culprit.inApp && <FrameCode source={source} frame={culprit} auto />}
    </div>}
    {!source && culprit?.inApp && <div className="obs-loc-hint">
      <SetupPointer item="line-of-code" label="Set up line of code"><span className="muted">This service does not report its commit, so frames are not linked to the code.</span></SetupPointer>
    </div>}
    {stack.exceptions[0] && <p className="obs-stack-exception"><strong>{stack.exceptions[0]}</strong></p>}
    <ol className="obs-frames" aria-label="Stack frames">{groups.map((g) => {
      if (g.kind === "folded") {
        const key = g.from;
        const count = g.to - g.from + 1;
        if (!open.has(key)) return <li key={`f${key}`} className="obs-frame is-folded"><button type="button" className="obs-link" onClick={() => setOpen(new Set([...open, key]))}>{count} library frame{count > 1 ? "s" : ""}</button></li>;
        return stack.frames.slice(g.from, g.to + 1).map((f, j) => <li key={`f${key}-${j}`} className="obs-frame is-library"><code>{f.fn}</code> <span className="muted">{frameLocation(f)}</span></li>);
      }
      const f = stack.frames[g.index];
      const header = f.cause > lastCause ? stack.exceptions[f.cause] : undefined;
      lastCause = f.cause;
      return [header !== undefined && <li key={`c${g.index}`} className="obs-frame-cause">Caused by <strong>{header}</strong></li>,
        <li key={g.index} className={`obs-frame${f.inApp ? " is-app" : " is-library"}${g.index === stack.culprit ? " is-culprit" : ""}`}>
          <code>{f.fn}</code> <span className="obs-frame-loc">{frameLocation(f)}</span>{f.column !== null && <span className="muted">:{f.column}</span>}
          {g.index === stack.culprit && <span className="obs-chip is-bad">here</span>}
          <small className="muted obs-block" title={f.file}>{f.file}</small>
          {source && f.inApp && g.index !== stack.culprit && <FrameCode source={source} frame={f} auto={false} />}
        </li>];
    })}</ol>
    <div className="obs-stack-actions">
      <small className="muted">{stack.frames.filter((f) => f.inApp).length} of {stack.frames.length} frames are application code · {stack.language === "unknown" ? "format not recognised" : stack.language}</small>
      <button type="button" className="obs-link" onClick={() => setRaw(true)}>Raw text</button>
      <button type="button" className="obs-link" onClick={() => void navigator.clipboard?.writeText(text)}>Copy</button>
    </div>
  </div>;
}

/** Phase 13.6: why something happened, its likely causes and steps that link to where to check. */
export function ExplainCard({ x, compact }: { x: Explanation | null; compact?: boolean }) {
  const nav = useObsNav();
  if (!x) return null;
  const follow = (g: Go) => { if ("entity" in g) nav?.open(g.entity); else nav?.view?.(g.view, g.filter); };
  return <article className={`obs-callout is-${x.severity === "info" ? "ok" : x.severity} obs-diagnosis obs-explain`}>
    <div className="obs-finding-head"><span className={`obs-chip is-${x.severity === "info" ? "info" : x.severity}`}>Why</span><strong>{x.title}</strong>
      {x.evidence && <small className="muted obs-explain-evidence" title="What this explanation matched">matched “{x.evidence.length > 140 ? `${x.evidence.slice(0, 139)}…` : x.evidence}”</small>}</div>
    <p>{x.meaning}</p>
    {x.causes.length > 0 && <><h5 className="obs-subhead">Likely causes, most likely first</h5><ol className="obs-steps">{(compact ? x.causes.slice(0, 3) : x.causes).map((c) => <li key={c}>{c}</li>)}</ol></>}
    {x.steps.length > 0 && <><h5 className="obs-subhead">What to check</h5><ol className="obs-steps">{x.steps.map((s) => <li key={s.text}>{s.text}
      {s.go && nav && (("entity" in s.go) || nav.view) && <> <button type="button" className="obs-link obs-explain-go" onClick={() => follow(s.go!)}>{s.label ?? "Open"} →</button></>}</li>)}</ol></>}
  </article>;
}
