// APM › Add Tracing: the steps an application team follows to give a service
// framework spans and exceptions (OpenTelemetry). Nothing is filled in by
// hand: the node agent names the traces after the pod. Nothing here writes
// anything; the team changes its own image and Deployment.
import { AFTER_ROLLOUT, LANGUAGES, LANGUAGE_NOTES, NETWORK_NOTE, ROLLBACK, instrumentSteps, type InstrumentLanguage, type InstrumentVariant } from "../domain/observabilityInstrument.ts";
import { useUrlFilter } from "./observabilityUrl.ts";
import { Tabs } from "./observabilityKit.tsx";
import { CopyBlock } from "./observabilityShared.tsx";

function StepVariants({ variants, value, onChange }: { variants: InstrumentVariant[]; value?: string; onChange: (id: string) => void }) {
  const current = variants.find((v) => v.id === value) ?? variants[0];
  return <div className="obs-instrument-variants">
    <Tabs value={current.id} onChange={onChange} label="How the Deployment is made" tabs={variants.map((v) => [v.id, v.label] as [string, string])} />
    <CopyBlock code={current.code} label={current.codeLabel} />
  </div>;
}

export function InstrumentTab() {
  const [filter, setFilter] = useUrlFilter<{ service?: string; lang?: InstrumentLanguage; deploy?: string }>("instrument", {});
  const language: InstrumentLanguage = LANGUAGES.some(([id]) => id === filter.lang) ? filter.lang! : "node";
  const steps = instrumentSteps(language);
  return <div className="obs-page obs-instrument">
    <div className="card obs-instrument-intro">
      <h3>Add detailed tracing{filter.service ? <> to <span className="obs-instrument-service">{filter.service}</span></> : " to a service"}</h3>
      <p className="muted">Every service is already traced from outside. Adding OpenTelemetry to the app also shows what happens inside a request: handlers, database and HTTP calls with their timing, and errors with the line that threw them. One image change and one Deployment change, no code change. The service keeps its name; there is nothing to fill in.</p>
      <div className="obs-instrument-pick">
        <Tabs value={language} onChange={(lang) => setFilter({ ...filter, lang })} label="Language" tabs={LANGUAGES.map(([id, label]) => [id, label] as [InstrumentLanguage, string])} />
      </div>
    </div>
    <ol className="obs-instrument-steps">{steps.map((step, i) => <li key={step.title} className="card">
      <div className="obs-instrument-step-head"><span className="obs-instrument-num" aria-hidden="true">{i + 1}</span><h4>{step.title}</h4></div>
      <p>{step.text}</p>
      {step.code && <CopyBlock code={step.code} label={step.codeLabel} />}
      {step.variants && <StepVariants variants={step.variants} value={filter.deploy} onChange={(deploy) => setFilter({ ...filter, deploy })} />}
    </li>)}</ol>
    <details className="card obs-instrument-notes">
      <summary>Only if the app already uses Datadog or Sentry, or its Dockerfile is unusual</summary>
      <ul>{[...LANGUAGE_NOTES[language], { title: "The namespace has an egress NetworkPolicy", text: NETWORK_NOTE }].map((note) => <li key={note.title}>
        <h4>{note.title}</h4>
        <p>{note.text}</p>
        {note.code && <CopyBlock code={note.code} label={note.codeLabel} />}
      </li>)}</ul>
    </details>
    <div className="obs-columns">
      <div className="card obs-instrument-after"><h4>After the rollout</h4><ul>{AFTER_ROLLOUT.map((line) => <li key={line}>{line}</li>)}</ul></div>
      <div className="card obs-instrument-after"><h4>Undo</h4><p>{ROLLBACK}</p><p className="muted">Start in a non-production environment and compare CPU and memory before and after; the overhead is usually a few percent.</p></div>
    </div>
  </div>;
}
