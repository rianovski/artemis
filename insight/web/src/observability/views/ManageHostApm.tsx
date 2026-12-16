// APM for VMs and Windows Servers (agent 0.19.11+): the applications each
// host group's servers could trace, turned on or off for the whole group. The
// servers follow within a minute, recycling only that IIS pool or restarting
// only that service.
import { useState } from "react";
import type { ObsAgentCluster, ObsHostApmChoice, ObservabilityApi } from "../api/observability.ts";
import { LANGUAGE_LABELS } from "../domain/observabilityApm.ts";
import { HOST_APM_SORTS, hostApmGroup, hostApmState, hostApmView, pageNumbers, type HostApmRow, type HostApmSort } from "../domain/observabilityHostApm.ts";

const LANGS = ["java", "nodejs", "python", "dotnet"] as const;
const PAGE_SIZES = [15, 50, 100] as const;
const TONE = { ok: "is-installed", off: "", waiting: "is-waiting", bad: "is-bad" } as const;

export function HostApmPanel({ api, groups, onChanged }: { api: ObservabilityApi; groups: ObsAgentCluster[]; onChanged: () => void }) {
  const [choices, setChoices] = useState<Record<string, Record<string, ObsHostApmChoice>>>({});
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [langs, setLangs] = useState<Record<string, string>>({});
  // Search, sort and paging are per host group.
  const [view, setView] = useState<Record<string, { query: string; sort: HostApmSort; page: number; size: number }>>({});
  if (!groups.length) return null;

  function set(group: string, row: HostApmRow, on: boolean) {
    const key = `${group}/${row.name}`;
    const lang = row.kind === "unit" ? (langs[key] || row.lang) : "";
    setBusy(key);
    setError("");
    api.setHostApm(group, row.name, on, lang).then(
      (next) => { setChoices((c) => ({ ...c, [group]: next })); onChanged(); },
      (err: Error) => setError(err.message),
    ).finally(() => setBusy(""));
  }

  return <div className="obs-host-apm">
    <p className="muted">Turn tracing on for an application and every server of the group that runs it starts sending traces within a minute, no code change.
      Only that IIS application pool is recycled, or that service restarted, once on each server.</p>
    {error && <div className="notice error">{error}</div>}
    {groups.map((g) => {
      const { rows: all, older } = hostApmGroup({ ...g, host_apm: { ...g.host_apm, ...choices[g.cluster] } });
      const v = view[g.cluster] ?? { query: "", sort: "status" as HostApmSort, page: 1, size: PAGE_SIZES[0] };
      const put = (next: Partial<typeof v>) => setView((all) => ({ ...all, [g.cluster]: { ...v, page: 1, ...next } }));
      const matched = hostApmView(all, v.query, v.sort);
      const pages = Math.max(1, Math.ceil(matched.length / v.size));
      const page = Math.min(v.page, pages);
      const rows = matched.slice((page - 1) * v.size, page * v.size);
      const windows = (g.hosts ?? []).some((h) => h.os === "windows");
      return <section key={g.cluster} className="obs-host-apm-group">
        <h4>{g.cluster} <small className="muted">{windows ? "IIS application pools" : "systemd services"}</small></h4>
        {older.length > 0 && <p className="notice">{older.join(", ")} {older.length === 1 ? "runs an agent" : "run agents"} older than 0.19.11, which cannot be told what to trace. They update by themselves when the group's auto-update is on.</p>}
        {all.length > 0 && <div className="obs-host-apm-toolbar">
          <label className="obs-host-apm-search">Search
            <input type="search" value={v.query} onChange={(e) => put({ query: e.target.value })} placeholder={windows ? "Pool or server name" : "Service or VM name"} /></label>
          <label className="obs-host-apm-sort">Sort by
            <select value={v.sort} onChange={(e) => put({ sort: e.target.value as HostApmSort })}>
              {HOST_APM_SORTS.map((o) => <option key={o.id} value={o.id}>{o.label}</option>)}</select></label>
        </div>}
        {!all.length ? <p className="muted">{older.length ? "Nothing reported yet." : windows ? "No application pool serves an application on these servers." : "No running service runs Java, Node.js, Python or .NET on these VMs."}</p>
          : <div className="table-wrap"><table className="obs-table obs-host-apm-table">
            <thead><tr><th>Application</th><th>Language</th><th>Servers</th><th>Tracing</th><th aria-label="Action" /></tr></thead>
            <tbody>{rows.map((r) => {
              const key = `${g.cluster}/${r.name}`;
              const state = hostApmState(r);
              const on = r.choice?.on ?? r.traced.length > 0;
              const needsLang = r.kind === "unit" && !r.lang;
              return <tr key={r.name}>
                <td><strong>{r.name}</strong>{r.errors.map((e) => <small key={e.host} className="obs-host-apm-error">{e.host}: {e.error}</small>)}</td>
                <td>{needsLang
                  ? <select aria-label={`Language of ${r.name}`} value={langs[key] ?? ""} onChange={(e) => setLangs((l) => ({ ...l, [key]: e.target.value }))}>
                    <option value="">Choose</option>{LANGS.map((l) => <option key={l} value={l}>{LANGUAGE_LABELS[l]}</option>)}</select>
                  : (LANGUAGE_LABELS as Record<string, string>)[r.lang] ?? (r.kind === "pool" ? ".NET" : r.lang)}</td>
                <td>{r.hosts.length === 1 ? r.hosts[0] : `${r.hosts.length} servers`}</td>
                <td><span className={`agent-install-state ${TONE[state.tone]}`}>{state.text}</span></td>
                <td className="agent-install-actions">
                  <button type="button" className={on ? "btn btn-secondary" : "btn btn-primary"} disabled={busy === key || (!on && needsLang && !langs[key])}
                    onClick={() => set(g.cluster, r, !on)}>{busy === key ? "Saving…" : on ? "Turn off" : "Turn on"}</button>
                </td>
              </tr>;
            })}</tbody>
          </table></div>}
        {all.length > 0 && !rows.length && <p className="muted">No application matches “{v.query}”.</p>}
        {matched.length > 0 && <nav className="obs-host-apm-pager" aria-label={`Pages of ${g.cluster}`}>
          <span className="muted">{(page - 1) * v.size + 1}–{(page - 1) * v.size + rows.length} of {matched.length}{matched.length < all.length ? ` (${all.length} in all)` : ""}</span>
          <label>Rows <select value={v.size} onChange={(e) => put({ size: Number(e.target.value) })}>
            {PAGE_SIZES.map((n) => <option key={n} value={n}>{n}</option>)}</select></label>
          {pages > 1 && <span className="obs-host-apm-pages">
            <button type="button" className="btn btn-secondary" disabled={page === 1} onClick={() => put({ page: page - 1 })} aria-label="Previous page">‹</button>
            {pageNumbers(page, pages).map((n, i) => n === "gap"
              ? <span key={`gap${i}`} className="muted" aria-hidden="true">…</span>
              : <button key={n} type="button" className={n === page ? "btn btn-primary" : "btn btn-secondary"} aria-current={n === page ? "page" : undefined} onClick={() => put({ page: n })}>{n}</button>)}
            <button type="button" className="btn btn-secondary" disabled={page === pages} onClick={() => put({ page: page + 1 })} aria-label="Next page">›</button>
          </span>}
        </nav>}
      </section>;
    })}
  </div>;
}
