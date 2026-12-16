import { useRef, useState } from "react";
import { Dialog } from "../components/Dialog.tsx";
import type { ConsoleIncidentApi, ConsoleIncidentEntry } from "../api/consoleIncidents.ts";
import type { ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { usePageData } from "./observabilityShared.tsx";

export interface ObservedIncident {service: string; title: string; detail: string; issueType?: string}

export function ObservabilityIncident({seed, workspace, range, api, incidentApi, requester, onClose}: {
  seed: ObservedIncident; workspace: ObsWorkspace; range: string; api: ObservabilityApi; incidentApi: ConsoleIncidentApi; requester: string; onClose: () => void;
}) {
  const [title, setTitle] = useState(seed.title.slice(0, 255));
  const [host, setHost] = useState(seed.service.slice(0, 255));
  const [severity, setSeverity] = useState("High");
  const [details, setDetails] = useState(`Workspace: ${workspace.cluster}/${workspace.project}\nRentang: ${range}\n${seed.detail}\n${window.location.href}`.slice(0, 4000));
  const [pic, setPic] = useState("");
  const [busy, setBusy] = useState(false);
  const saving = useRef(false);
  const [error, setError] = useState("");
  const [created, setCreated] = useState<ConsoleIncidentEntry | null>(null);
  const {data: catalog} = usePageData(() => api.catalog(workspace.cluster, workspace.project), [api, workspace.cluster, workspace.project]);
  const owner = catalog?.services.find(service => service.service === seed.service);
  const onCall = owner?.on_call && owner.on_call !== "-" ? owner.on_call : "";
  async function save() {
    if (saving.current) return;
    saving.current = true; setBusy(true); setError("");
    try {
      const result = await incidentApi.create({hostname: host.trim(), category: "application", issue_type: seed.issueType || "Errors", title: title.trim(), source: "artemis", status: "firing", severity, requester,
        pic: pic.trim() || onCall || undefined, project_name: owner?.dependency_project_name || workspace.project, issue_details: details.trim(), notes: details.trim()});
      setCreated(result);
    } catch (err) {setError((err as Error).message);} finally {saving.current = false; setBusy(false);}
  }
  return <Dialog label="Create an incident from Observability" className="obs-incident-dialog" onClose={() => {if (!saving.current) onClose();}}>
    <h3>Create incident</h3>
    {created ? <div className="obs-page"><p role="status">Incident {created.tag_id || created.id} created.</p><a className="btn btn-primary" href="/console?menu=incident-management">Open Incident Management</a><button type="button" className="btn btn-secondary" onClick={onClose}>Close</button></div> : <form onSubmit={event => {event.preventDefault(); void save();}}>
      <fieldset disabled={busy} className="obs-page obs-editor">
        <p className="muted">Review the context and owner before saving. The incident is created only when you press Save incident.</p>
        {owner && <p className="notice">Team: {owner.team_id || "not set"} · On call today: {onCall || "not available"}</p>}
        <label><span>Incident title</span><input required maxLength={255} value={title} onChange={e => setTitle(e.target.value)} /></label>
        <label><span>Hostname / Service</span><input required maxLength={255} value={host} onChange={e => setHost(e.target.value)} /></label>
        <label><span>Severity</span><select aria-label="Severity" value={severity} onChange={e => setSeverity(e.target.value)}>{["Critical", "High", "Medium", "Low"].map(value => <option key={value}>{value}</option>)}</select></label>
        <label><span>PIC</span><input value={pic} maxLength={255} placeholder={onCall || "Incident Management's automatic assignment"} onChange={e => setPic(e.target.value)} /></label>
        <label><span>Incident details</span><textarea required rows={6} maxLength={4000} value={details} onChange={e => setDetails(e.target.value)} /></label>
        {error && <div className="notice error" role="alert">{error}</div>}
        <div className="button-row"><button type="submit" className="btn btn-primary" disabled={!title.trim() || !host.trim() || !details.trim()}>Save incident</button><button type="button" className="btn btn-secondary" onClick={onClose}>Cancel</button></div>
      </fieldset>
    </form>}
  </Dialog>;
}
