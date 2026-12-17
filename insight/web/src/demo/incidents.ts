import type { ObsIncident, ObsIncidentChange, ObsIncidentDraft, ObsIncidentEvent } from "../observability/api/observability.ts";
import { INCIDENT_S, iso, now } from "./core";

// Demo incidents: two being worked on (one opened from the payments issue on
// Home) and a few resolved ones so the medians mean something. Unlike the
// rest of the demo they can be changed: changes live in this tab's session.

const KEY = "artemis-demo-incidents";
const ev = (t: number, by: string, kind: ObsIncidentEvent["kind"], text?: string): ObsIncidentEvent => ({ time: iso(t), by, kind, ...(text ? { text } : {}) });

function seed(): ObsIncident[] {
  const t = now();
  const payStart = t - INCIDENT_S + 180;
  const pgStart = t - 3 * 3600;
  const base = (id: number, over: Partial<ObsIncident>): ObsIncident => ({
    id, title: "", service: "", severity: "medium", status: "resolved", assignee: "", summary: "", timeline: [], created_by: "dana",
    created_at: iso(t), updated_at: iso(t), ...over,
  });
  const resolved = (id: number, title: string, service: string, severity: ObsIncident["severity"], ago: number, ackMin: number, fixMin: number, who: string, note: string) => {
    const s = t - ago;
    return base(id, { title, service, severity, assignee: who, created_at: iso(s), updated_at: iso(s + fixMin * 60), acknowledged_at: iso(s + ackMin * 60), resolved_at: iso(s + fixMin * 60),
      timeline: [ev(s, "dana", "opened", severity), ev(s + ackMin * 60, who, "assigned", who), ev(s + ackMin * 60, who, "acknowledged"), ev(s + (fixMin - 2) * 60, who, "note", note), ev(s + fixMin * 60, who, "resolved")] });
  };
  return [
    base(7, { title: "payments: errors up 6x after 2.14.0", service: "payments", severity: "critical", status: "open", issue_id: "h-payments", created_by: "rian",
      summary: "Error rate 7.8% (was 1.2%) since the 2.14.0 release.\nCalls to api.stripe.com time out after 3 s.\nCheckout confirmations fail for about one order in twelve.",
      created_at: iso(payStart), updated_at: iso(payStart), timeline: [ev(payStart, "rian", "opened", "critical")] }),
    base(6, { title: "postgres: lock waits on the orders table", service: "postgres", severity: "medium", status: "acknowledged", assignee: "arif", created_by: "dana",
      summary: "Nightly reindex overlaps with order writes; p95 of INSERT into orders 410 ms.", created_at: iso(pgStart), updated_at: iso(pgStart + 1800), acknowledged_at: iso(pgStart + 540),
      timeline: [ev(pgStart, "dana", "opened", "medium"), ev(pgStart + 540, "arif", "assigned", "arif"), ev(pgStart + 540, "arif", "acknowledged"), ev(pgStart + 1800, "arif", "note", "Moved the reindex to 03:30; watching tonight's run.")] }),
    resolved(5, "search: p95 latency over 2 s", "search", "high", 26 * 3600, 6, 48, "sari", "Cache warm-up after deploy; added a readiness gate."),
    resolved(4, "orders-api crash loop (OOMKilled)", "orders-api", "critical", 2 * 86400, 3, 35, "arif", "Raised memory limit to 768Mi; leak fixed in 3.8.2."),
    resolved(3, "Uptime check storefront /health failing", "storefront", "high", 3 * 86400, 11, 22, "dana", "Expired TLS cert on the edge; renewed."),
    resolved(2, "kafka consumer lag on order-events", "kafka", "medium", 5 * 86400, 25, 140, "sari", "Scaled consumers from 2 to 4."),
  ];
}

function read(): ObsIncident[] {
  try { const raw = sessionStorage.getItem(KEY); if (raw) return JSON.parse(raw) as ObsIncident[]; } catch { /* start over */ }
  const list = seed();
  write(list);
  return list;
}
function write(list: ObsIncident[]) { try { sessionStorage.setItem(KEY, JSON.stringify(list)); } catch { /* the demo forgets */ } }

const who = () => sessionStorage.getItem("artemis-demo-signed-in:name") || "demo";

export function incidents() { return { incidents: read(), can_edit: true }; }

export function incident(params: URLSearchParams) {
  const found = read().find((i) => i.id === Number(params.get("id")));
  return found ? { incident: found, can_edit: true } : null;
}

export function openIncident(body: ObsIncidentDraft) {
  const list = read();
  const t = iso(now());
  const by = who();
  const assignee = (body.assignee ?? "").trim();
  const created: ObsIncident = {
    id: Math.max(0, ...list.map((i) => i.id)) + 1, title: body.title.trim(), service: (body.service ?? "").trim(), severity: body.severity, status: "open",
    assignee, summary: (body.summary ?? "").trim(), issue_id: body.issue_id, created_by: by, created_at: t, updated_at: t,
    timeline: [{ time: t, by, kind: "opened", text: body.severity }, ...(assignee ? [{ time: t, by, kind: "assigned" as const, text: assignee }] : [])],
  };
  write([created, ...list]);
  return { incident: created, can_edit: true };
}

export function changeIncident(params: URLSearchParams, ch: ObsIncidentChange) {
  const list = read();
  const i = list.find((x) => x.id === Number(params.get("id")));
  if (!i) return null;
  const t = iso(now());
  const by = who();
  const add = (kind: ObsIncidentEvent["kind"], text?: string) => i.timeline.push({ time: t, by, kind, ...(text ? { text } : {}) });
  if (ch.severity && ch.severity !== i.severity) { i.severity = ch.severity; add("severity", ch.severity); }
  if (ch.assignee !== undefined && ch.assignee.trim() !== i.assignee) { i.assignee = ch.assignee.trim(); add("assigned", i.assignee); }
  if (ch.status && ch.status !== i.status) {
    if (ch.status === "acknowledged") { i.acknowledged_at ??= t; if (!i.assignee) { i.assignee = by; add("assigned", by); } add("acknowledged"); }
    if (ch.status === "resolved") { i.resolved_at = t; i.acknowledged_at ??= t; add("resolved"); }
    if (ch.status === "open") { delete i.resolved_at; add("reopened"); }
    i.status = ch.status;
  }
  if (ch.note?.trim()) add("note", ch.note.trim());
  i.updated_at = t;
  write(list);
  return { incident: i, can_edit: true };
}
