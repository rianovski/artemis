import { useMemo, useState, type FormEvent } from "react";
import { Skeleton } from "../components/Skeleton.tsx";
import { Paged } from "../components/Pager.tsx";
import type { ObservabilityApi, ObsSiemAgentRuleRow, ObsSiemRuleDraft, ObsSiemRuleRow, ObsSiemRulesPage, ObsSiemRuleTest, ObsWorkspace } from "../api/observability.ts";
import { formatQuery, matchesQuery, parseQuery, selected as chosen, toggleTerm } from "../domain/observabilityQuery.ts";
import { EMPTY_RULE, ago, openCell, ruleCell, ruleDraftProblem, ruleFields, ruleHealth, severityTone, sortRules, tacticCoverage, type SiemFacet } from "../domain/observabilitySiem.ts";
import { FacetPanel, QueryBar, SidePanel } from "./observabilityKit.tsx";
import { LoadError, Stat, usePageData } from "./observabilityShared.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";
import { useObsNav } from "./observabilityEntity.tsx";

// SIEM phase S1 (docs/observability/OBSERVABILITY_SIEM_PLAN.md): Security ›
// Detection rules. The built-in rules read what the hub already collects
// (host and database logs, the agents' detections, posture); a workspace turns
// each on or off for itself, and administrators and leaders write their own
// rules over a log search, tested on recent logs before they are saved.

interface Props { api: ObservabilityApi; workspace: ObsWorkspace; tick: number }
type Ui = { search?: string; rule?: string; edit?: string };

const count = (n: number) => Math.round(n).toLocaleString("en-GB");
const when = (iso: string) => new Date(iso).toLocaleString("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const clipText = (text: string, n: number) => (text.length > n ? `${text.slice(0, n - 1)}…` : text);
const KIND_LABELS: Record<string, string> = { threshold: "Count", new_value: "New value", sequence: "Sequence", correlation: "Correlation", volume: "Volume", drift: "Change" };

function facet(key: string, label: string, values: string[], labels?: Record<string, string>): SiemFacet {
  const counts = new Map<string, number>();
  for (const v of values) if (v) counts.set(v, (counts.get(v) ?? 0) + 1);
  const list = [...counts].map(([value, n]) => ({ value, count: n })).sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
  return { key, label, values: list, labels };
}

/** Every rule as a square under the attack step it looks for, in the order an attack goes: what fired, and which steps nothing watches. */
function CoverageMap({ rules, agent, onAgentRule, tactics, chosenTactics, onTactic, onRule }: { rules: ObsSiemRuleRow[]; agent: ObsSiemAgentRuleRow[]; onAgentRule?: (id: string) => void; tactics: string[]; chosenTactics: string[]; onTactic: (tactic: string) => void; onRule: (id: string) => void }) {
  const steps = tacticCoverage(rules, tactics);
  // The agents' own rules run wherever an agent does; there is nothing to turn off here.
  const own = tacticCoverage(agent.map((r) => ({ ...r, enabled: true })), tactics);
  const covered = steps.filter((s, i) => s.on + own[i].on > 0).length;
  return <section className="card obs-coverage" aria-label="Coverage by attack step">
    <div className="obs-chart-heading"><h3>Coverage by attack step</h3><small className="muted">{covered === steps.length ? "a rule is on for every step" : `a rule is on for ${covered} of ${steps.length} steps`}</small></div>
    <ol>{steps.map((s, i) => {
      const open = s.open + own[i].open;
      const on = s.on + own[i].on;
      return <li key={s.tactic} className={open ? "has-open" : on ? undefined : "is-bare"}>
        <button type="button" className="obs-coverage-step" aria-pressed={chosenTactics.includes(s.tactic)} disabled={!s.rules.length} onClick={() => onTactic(s.tactic)} title={s.rules.length ? `Show only ${s.tactic}` : `No detection rule below looks for ${s.tactic}`}>{s.tactic}</button>
        <div className="obs-coverage-cells">
          {s.rules.map((r) => <button key={r.id} type="button" className={`is-${ruleCell(r)}`} onClick={() => onRule(r.id)}
            title={`${r.id} ${r.title}: ${r.open_signals ? `${count(r.open_signals)} open` : ruleHealth(r).text.toLowerCase()}`} aria-label={`${r.id} ${r.title}`} />)}
          {own[i].rules.map((r) => <button key={r.id} type="button" className={`is-agent is-${r.open_signals > 0 ? openCell(r.severity) : "quiet"}`} disabled={!onAgentRule} onClick={() => onAgentRule?.(r.id)}
            title={`${r.id} ${r.title}, by the agents: ${r.open_signals ? `${count(r.open_signals)} open` : "nothing open"}`} aria-label={`${r.id} ${r.title}`} />)}
        </div>
        <small>{open ? <strong>{count(open)} open</strong> : on ? `${on} on` : "no rule"}</small>
      </li>;
    })}</ol>
    <p className="obs-coverage-key" aria-hidden="true"><i className="is-bad" />open, high or critical <i className="is-warn" />open, medium <i className="is-low" />open, low <i className="is-quiet" />watching <i className="is-problem" />not running well <i className="is-off" />off{agent.length > 0 && <><i className="is-quiet is-agent" />round: watched by the agents</>}</p>
  </section>;
}

export function DetectionRulesTab({ api, workspace, tick }: Props) {
  const [version, setVersion] = useState(0);
  const { data, error } = usePageData<ObsSiemRulesPage>(() => api.siemRules(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project, tick, version]);
  const [ui, setUi] = useUrlFilter<Ui>("siem-rules", {});
  const nav = useObsNav();
  const search = ui.search ?? "";
  const query = useMemo(() => parseQuery(search), [search]);
  const [busy, setBusy] = useState("");
  const [problem, setProblem] = useState("");
  const reload = () => setVersion((v) => v + 1);
  if (error) return <LoadError message={error} />;
  if (!data) return <Skeleton lines={8} />;
  const rows = sortRules(data.rules);
  const shown = rows.filter((r) => matchesQuery(ruleFields(r), query));
  const facets = [
    facet("state", "State", rows.map((r) => (r.enabled ? "on" : "off")), { on: "On", off: "Off" }),
    facet("source", "Source", rows.map((r) => r.source_label || r.source)),
    facet("severity", "Severity", rows.map((r) => r.severity)),
    facet("origin", "Origin", rows.map((r) => (r.built_in ? "built-in" : "custom")), { "built-in": "Built in", custom: "This workspace's" }),
    facet("tactic", "Tactic", rows.map((r) => r.tactic)),
  ].filter((f) => f.values.length > 0);
  const on = rows.filter((r) => r.enabled);
  const attention = on.filter((r) => ["bad", "warn"].includes(ruleHealth(r).tone));
  const toggle = async (r: ObsSiemRuleRow, enabled: boolean) => {
    setBusy(r.id);
    setProblem("");
    try {
      await api.setSiemRuleEnabled(workspace.cluster, workspace.project, r.id, enabled);
      reload();
    } catch (e) {
      setProblem(e instanceof Error ? e.message : "The change could not be saved");
    } finally {
      setBusy("");
    }
  };
  const openRule = (id: string | undefined) => setUi({ search: ui.search, rule: id });
  const edit = (id: string | undefined) => setUi({ search: ui.search, edit: id });
  const selected = ui.rule ? rows.find((r) => r.id === ui.rule) : undefined;
  const editing = ui.edit === "new" ? undefined : ui.edit ? rows.find((r) => r.id === ui.edit) : undefined;
  return <div className="obs-page">
    <div className="card-grid obs-stats">
      <Stat label="Rules on" value={`${on.length} of ${rows.length}`} note={`${rows.filter((r) => !r.built_in).length} written for this workspace`} />
      <Stat label="Signals in 24 h" value={count(on.reduce((t, r) => t + r.signals_24h, 0))} note="opened or added to by detection rules" />
      <Stat label="Open signals" value={count(rows.reduce((t, r) => t + r.open_signals, 0))} note="from detection rules, still to triage" state={rows.some((r) => r.open_signals > 0) ? "warn" : undefined} />
      <Stat label="Need attention" value={String(attention.length)} note={attention.length ? attention.map((r) => r.id).join(", ") : "every rule that is on runs"} state={attention.some((r) => ruleHealth(r).tone === "bad") ? "bad" : attention.length ? "warn" : undefined} />
    </div>
    <CoverageMap rules={rows} agent={data.agent_rules ?? []} onAgentRule={nav?.view ? (id) => nav.view?.("siem", { search: `rule:${id}` }) : undefined} tactics={data.tactics} chosenTactics={chosen(query, "tactic")} onTactic={(tactic) => setUi({ ...ui, search: formatQuery(toggleTerm(query, "tactic", tactic)) || undefined })} onRule={openRule} />
    <div className="obs-explorer">
      <FacetPanel facets={facets} query={query} onChange={(next) => setUi({ ...ui, search: formatQuery(next) || undefined })} />
      <div className="obs-explorer-main">
        {data.can_edit && <div className="obs-toolbar-end"><button type="button" className="button primary" onClick={() => edit("new")}>New rule</button></div>}
        <QueryBar value={search} onSubmit={(next) => setUi({ ...ui, search: next || undefined })} facets={Object.fromEntries(facets.map((f) => [f.key, f.values.map((v) => v.value)]))} placeholder="e.g. state:on source:Hosts ssh" />
        {problem && <small className="notice error">{problem}</small>}
        {!shown.length ? <p className="muted obs-empty">No rules match the search.</p> : <Paged rows={shown} reset={search}>{(page, pager) => <><div className="table-wrap ui-analytics-table-shell">
          <table className="ui-analytics-table obs-table">
            <thead><tr><th>Rule</th><th>Fires when</th><th className="num">Last 24 h</th><th>Status</th><th>On</th></tr></thead>
            <tbody>{page.map((r) => {
              const health = ruleHealth(r);
              return <tr key={r.id} className={`obs-row-open is-${r.enabled ? (health.tone === "info" ? "ok" : health.tone) : "ok"}`} onClick={() => openRule(r.id)}>
                <td className="wrap-cell obs-siem-title"><span className={`obs-chip is-${severityTone(r.severity)}`}>{r.severity}</span> <strong>{r.title}</strong>
                  <small className="muted obs-block">{r.id} · {r.source_label || r.source}{r.tactic ? ` · ${r.tactic}` : ""}{!r.built_in && " · this workspace's"}</small></td>
                <td className="wrap-cell"><small>{r.logic}</small></td>
                <td className="num"><strong>{count(r.signals_24h)}</strong>{r.open_signals > 0 && <small className="muted obs-block">{count(r.open_signals)} open</small>}</td>
                <td className="wrap-cell"><span className={`obs-chip is-${health.tone}`}>{health.text}</span>{health.detail && health.tone !== "ok" && <small className="muted obs-block" title={health.detail}>{clipText(health.detail, 90)}</small>}</td>
                <td onClick={(e) => e.stopPropagation()}>{data.can_edit
                  ? <label className="obs-check"><input type="checkbox" role="switch" checked={r.enabled} disabled={busy === r.id} aria-label={`${r.enabled ? "Turn off" : "Turn on"} ${r.title}`} onChange={(e) => void toggle(r, e.target.checked)} /><span className="obs-sr-only">{r.enabled ? "On" : "Off"}</span></label>
                  : <span className="muted">{r.enabled ? "On" : "Off"}</span>}</td>
              </tr>;
            })}</tbody>
          </table>
        </div>{pager}</>}</Paged>}
        <p className="muted">Rules read the logs and metrics the hub already keeps: host logs from VMs, database logs, the agents' runtime detections and Kubernetes posture. Rules over application logs are off until a workspace turns them on, because they read every line its applications write. Turning a rule off stops new signals for this workspace; its signals stay.</p>
      </div>
    </div>
    {selected && !ui.edit && <RulePanel rule={selected} canEdit={data.can_edit} api={api} workspace={workspace} onEdit={() => edit(selected.id)} onDeleted={() => { openRule(undefined); reload(); }} onClose={() => openRule(undefined)} />}
    {ui.edit && (ui.edit === "new" || editing) && <RuleEditor key={ui.edit} api={api} workspace={workspace} page={data} rule={editing}
      onSaved={(id) => { setUi({ search: ui.search, rule: id }); reload(); }} onClose={() => (editing ? openRule(editing.id) : edit(undefined))} />}
  </div>;
}

function RulePanel({ rule: r, canEdit, api, workspace, onEdit, onDeleted, onClose }: {
  rule: ObsSiemRuleRow; canEdit: boolean; api: ObservabilityApi; workspace: ObsWorkspace; onEdit: () => void; onDeleted: () => void; onClose: () => void;
}) {
  const nav = useObsNav();
  const health = ruleHealth(r);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const remove = async () => {
    setBusy(true);
    setProblem("");
    try {
      await api.deleteSiemRule(workspace.cluster, workspace.project, r.id);
      onDeleted();
    } catch (e) {
      setProblem(e instanceof Error ? e.message : "The rule could not be deleted");
      setBusy(false);
    }
  };
  const header = <div><small className="muted">{r.id} · {r.built_in ? "built in" : `written by ${r.created_by || "this workspace"}`}</small>
    <h3 className="obs-panel-title">{r.title}</h3>
    <div className="obs-chip-row"><span className={`obs-chip is-${severityTone(r.severity)}`}>{r.severity}</span><span className={`obs-chip is-${health.tone}`}>{health.text}</span><span className="obs-chip">{r.source_label || r.source}</span></div></div>;
  return <SidePanel label={`Detection rule ${r.id}`} onClose={onClose} header={header}>
    <div className="obs-page">
      <section className="obs-section">
        <div className="button-row">
          {nav?.view && <button type="button" className="button" onClick={() => nav.view("siem", { search: `rule:${r.id}` })}>Show its signals</button>}
          {canEdit && !r.built_in && <button type="button" className="button" onClick={onEdit}>Edit…</button>}
          {canEdit && !r.built_in && !confirm && <button type="button" className="button-link" onClick={() => setConfirm(true)}>Delete…</button>}
        </div>
        {confirm && <div className="notice"><p>Delete {r.id} “{r.title}”? It stops at once; the signals it opened stay and can still be triaged.</p>
          <div className="button-row"><button type="button" className="btn btn-danger" disabled={busy} onClick={() => void remove()}>Delete rule</button><button type="button" className="button-link" onClick={() => setConfirm(false)}>Cancel</button></div></div>}
        {problem && <small className="notice error">{problem}</small>}
      </section>
      <section className="obs-section">
        <h4>What it detects</h4>
        <p>{r.what || "No description."}</p>
        {r.why && <><h5 className="obs-subhead">Why it matters</h5><p className="muted">{r.why}</p></>}
        <dl className="obs-kv">
          <dt>Fires when</dt><dd>{r.logic}</dd>
          <dt>Kind</dt><dd>{KIND_LABELS[r.kind] ?? r.kind}{r.kind === "new_value" && <span className="muted"> · learns what is usual for 7 days before it reports</span>}</dd>
          <dt>Reads</dt><dd>{r.source_label || r.source}{r.query && <> · <code className="obs-break">{r.query}</code></>}</dd>
          <dt>Window</dt><dd>{r.window_minutes} min{r.threshold > 1 && r.kind === "threshold" ? ` · at least ${count(r.threshold)} lines` : ""}</dd>
          <dt>MITRE ATT&amp;CK</dt><dd>{r.tactic || "-"}{r.technique_id && <> · <a href={`https://attack.mitre.org/techniques/${r.technique_id.replace(".", "/")}/`} target="_blank" rel="noreferrer noopener">{r.technique_id} {r.technique}</a></>}</dd>
          <dt>Here</dt><dd>{r.enabled ? "On" : "Off"}{r.built_in && !r.default_on && <span className="muted"> · off unless a workspace turns it on</span>}</dd>
          <dt>Last 24 h</dt><dd>{count(r.signals_24h)} signals · {count(r.open_signals)} open</dd>
          {r.state?.last_run && <><dt>Last run</dt><dd>{when(r.state.last_run)} <span className="muted">({ago(r.state.last_run)} ago{r.state.duration_ms ? `, ${(r.state.duration_ms / 1000).toFixed(1)} s` : ""})</span></dd></>}
          {!r.state?.last_run && r.enabled && <><dt>Last run</dt><dd>Not yet <span className="muted">(there is nothing from its source to read)</span></dd></>}
          {health.detail && health.tone !== "ok" && <><dt>Status</dt><dd className="obs-break">{health.detail}</dd></>}
          {!r.built_in && r.updated_by && r.updated_at && <><dt>Changed</dt><dd>{when(r.updated_at)} by {r.updated_by}</dd></>}
        </dl>
      </section>
      {r.check.length > 0 && <section className="obs-section"><h4>What to check</h4><ol className="obs-steps">{r.check.map((x) => <li key={x}>{x}</li>)}</ol></section>}
      {r.contain.length > 0 && <section className="obs-section"><h4>How to contain it</h4><ol className="obs-steps">{r.contain.map((x) => <li key={x}>{x}</li>)}</ol></section>}
      {r.benign && <section className="obs-section"><h4>When it is benign</h4><p className="muted">{r.benign}</p></section>}
    </div>
  </SidePanel>;
}

const draftOf = (r?: ObsSiemRuleRow): ObsSiemRuleDraft => (r
  ? { id: r.id, title: r.title, severity: r.severity, source: r.source, query: r.query ?? "", window_minutes: r.window_minutes, threshold: r.threshold, tactic: r.tactic, technique_id: r.technique_id, technique: r.technique, what: r.what }
  : { ...EMPTY_RULE });

function RuleEditor({ api, workspace, page, rule, onSaved, onClose }: {
  api: ObservabilityApi; workspace: ObsWorkspace; page: ObsSiemRulesPage; rule?: ObsSiemRuleRow; onSaved: (id: string) => void; onClose: () => void;
}) {
  const [draft, setDraft] = useState<ObsSiemRuleDraft>(() => draftOf(rule));
  const [busy, setBusy] = useState<"" | "test" | "save">("");
  const [problem, setProblem] = useState("");
  const [test, setTest] = useState<ObsSiemRuleTest | null>(null);
  const set = <K extends keyof ObsSiemRuleDraft>(key: K, value: ObsSiemRuleDraft[K]) => { setDraft({ ...draft, [key]: value }); setTest(null); };
  const source = page.sources.find((s) => s.id === draft.source);
  const local = ruleDraftProblem(draft, page.windows);
  const run = async (what: "test" | "save") => {
    if (local) { setProblem(local); return; }
    setBusy(what);
    setProblem("");
    try {
      if (what === "test") setTest(await api.testSiemRule(workspace.cluster, workspace.project, draft));
      else onSaved((await api.saveSiemRule(workspace.cluster, workspace.project, draft)).id);
    } catch (e) {
      setProblem(e instanceof Error ? e.message : what === "test" ? "The rule could not be tested" : "The rule could not be saved");
    } finally {
      setBusy("");
    }
  };
  const submit = (e: FormEvent) => { e.preventDefault(); void run("save"); };
  const header = <div><small className="muted">{rule ? `${rule.id} · custom rule` : "Custom rule"}</small><h3 className="obs-panel-title">{rule ? `Edit ${rule.title}` : "New detection rule"}</h3></div>;
  return <SidePanel label={rule ? `Edit rule ${rule.id}` : "New detection rule"} onClose={onClose} header={header}>
    <form onSubmit={submit}>
      <fieldset disabled={busy !== ""} className="obs-page obs-editor">
        <label><span>Title</span><input value={draft.title} maxLength={120} required onChange={(e) => set("title", e.target.value)} placeholder="e.g. Burst of declined payments" /></label>
        <div className="obs-monitor-thresholds">
          <label><span>Reads</span><select value={draft.source} onChange={(e) => set("source", e.target.value)}>{page.sources.map((src) => <option key={src.id} value={src.id}>{src.label}</option>)}</select></label>
          <label><span>Severity</span><select value={draft.severity} onChange={(e) => set("severity", e.target.value)}>{["critical", "high", "medium", "low"].map((sev) => <option key={sev} value={sev}>{sev}</option>)}</select></label>
        </div>
        <label><span>Search</span><input value={draft.query} maxLength={1000} required className="obs-mono" onChange={(e) => set("query", e.target.value)} placeholder={'e.g. service:payments "card declined" -env:test'} />
          <small className="muted">The Log Explorer's search: words and "phrases" match the line, key:value matches a label, a leading - excludes. The rule reads this workspace only.</small></label>
        <div className="obs-monitor-thresholds">
          <label><span>At least (lines)</span><input type="number" min={1} max={100000} step={1} value={draft.threshold} required onChange={(e) => set("threshold", Math.floor(Number(e.target.value) || 0))} /></label>
          <label><span>In</span><select value={draft.window_minutes} onChange={(e) => set("window_minutes", Number(e.target.value))}>{page.windows.map((w) => <option key={w} value={w}>{w} minutes</option>)}</select></label>
        </div>
        <small className="muted">One signal per {source?.scope ?? "workload"} that reaches it in one window; later windows add to the open signal.</small>
        <div className="obs-monitor-thresholds">
          <label><span>Tactic (optional)</span><select value={draft.tactic} onChange={(e) => set("tactic", e.target.value)}><option value="">None</option>{page.tactics.map((t) => <option key={t} value={t}>{t}</option>)}</select></label>
          <label><span>Technique id</span><input value={draft.technique_id} maxLength={9} onChange={(e) => set("technique_id", e.target.value)} placeholder="T1110" /></label>
          <label><span>Technique name</span><input value={draft.technique} maxLength={120} onChange={(e) => set("technique", e.target.value)} placeholder="Brute Force" /></label>
        </div>
        <label><span>What it means</span><textarea value={draft.what} maxLength={1000} rows={3} onChange={(e) => set("what", e.target.value)} placeholder="What a signal of this rule says happened, and what to look at first" /></label>
        {source?.heavy && <p className="muted">Application logs are large: the test reads the last hour, and the rule reads only this workspace's applications.</p>}
        {problem && <div className="notice error" role="alert">{problem}</div>}
        <div className="button-row">
          <button type="button" className="btn btn-secondary" onClick={() => void run("test")}>{busy === "test" ? "Testing…" : `Test on the last ${source?.heavy ? "hour" : "24 hours"}`}</button>
          <button type="submit" className="btn btn-primary">{busy === "save" ? "Saving…" : rule ? "Save changes" : "Save rule"}</button>
          <button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button>
        </div>
      </fieldset>
      {test && <TestResult test={test} threshold={draft.threshold} />}
    </form>
  </SidePanel>;
}

function TestResult({ test, threshold }: { test: ObsSiemRuleTest; threshold: number }) {
  const fired = test.windows > 0;
  const span = test.range === "1h" ? "hour" : "24 hours";
  return <section className="obs-section" aria-live="polite">
    <h4>{fired ? `Would have fired in ${count(test.windows)} of the last ${span}'s windows` : `Would not have fired in the last ${span}`}</h4>
    <p className="muted">{count(test.matches)} matching lines{fired ? `, on ${count(test.signals)} ${test.signals === 1 ? "target" : "targets"}` : test.matches ? `, never ${count(threshold)} in one window` : ""} · read in {(test.took_ms / 1000).toFixed(1)} s</p>
    {test.targets.length > 0 && <><h5 className="obs-subhead">Most matching lines</h5><ul className="obs-mini-list">{test.targets.map((t) => <li key={t.name}><span><code className="obs-break">{t.name}</code> <small className="muted">×{count(t.count)}</small></span></li>)}</ul></>}
    {test.samples.length > 0 && <><h5 className="obs-subhead">Newest lines</h5><ul className="obs-siem-samples">{test.samples.map((x, i) => <li key={i}><span className="obs-timeline-time">{when(x.time)}</span><small className="muted">{x.pod || x.node}</small><code className="obs-break">{x.line}</code></li>)}</ul></>}
  </section>;
}
