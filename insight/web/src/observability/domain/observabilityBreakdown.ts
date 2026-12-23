import type { ObsRepeatedCall, ObsRequestBreakdown, ObsSpan } from "../api/observability.ts";

/** How many identical calls in one request count as repeated (core-api's RepeatedCallMin). */
export const REPEATED_CALL_MIN = 5;

/** What the joined numbers stand on, in one line. */
export function breakdownBasis(b: Pick<ObsRequestBreakdown, "sampled" | "joined" | "partial" | "pending">): string {
  const of = `${b.joined} of the last hour's ${b.sampled} sampled request${b.sampled === 1 ? "" : "s"}`;
  const base = `From ${of}, each joined to the calls it made. Averages are per joined request; calls made in parallel each count fully.`;
  if (b.pending) return `${base} More requests are still being joined.`;
  return b.partial ? `${base} Some calls may be missing: a search read as many spans as it asks for.` : base;
}

/** Why there is no breakdown, when requests were read but none joined. */
export function notJoinedReason(b: Pick<ObsRequestBreakdown, "sampled" | "joined">): string {
  if (b.sampled === 0) return "No request to this endpoint was stored in the last hour.";
  return `None of the last hour's ${b.sampled} sampled requests could be joined to calls. Calls are linked to their request for runtimes that serve one request per thread (Java, PHP, Python, nginx), including calls a Java client makes from an I/O thread, and across services by connection. Async runtimes (Node.js, Go, reactive Java) are not linked yet, and a request may also make no calls at all.`;
}

export interface RepeatedFinding { title: string; evidence: string; steps: string[] }

/** A repeated call explained: N+1 for a database, a chatty call otherwise. */
export function repeatedFinding(r: ObsRepeatedCall, totalMs: (v: number) => string): RepeatedFinding {
  const reqs = `${r.requests} joined request${r.requests === 1 ? "" : "s"}`;
  const evidence = `${reqs} made this call ${REPEATED_CALL_MIN} times or more; the worst made it ${r.max_calls} times, ${totalMs(r.max_total_ms)} in total.`;
  if (r.kind === "database") {
    return {
      title: `N+1 queries: ${r.name} (${r.system})`,
      evidence,
      steps: [
        "Load the rows in one query (a join, or WHERE … IN with every id) instead of one query per item.",
        "If an ORM runs it, turn on eager loading for that relation.",
        "Open the example request to see the queries in order.",
      ],
    };
  }
  const target = r.system ? `${r.name} on ${r.system}` : r.name;
  return {
    title: `Repeated calls: ${target}`,
    evidence,
    steps: [
      "Send the items in one batched call, or keep the answer for the length of the request.",
      "Check whether the calls depend on each other; independent ones can run in parallel.",
      "Open the example request to see the calls in order.",
    ],
  };
}

type TraceSpan = Pick<ObsSpan, "id" | "parent_id" | "service" | "name" | "kind" | "duration_ms" | "attributes">;

/** A call one request in a trace made REPEATED_CALL_MIN times or more. */
export interface RepeatedInTrace {
  /** The server span (request) that made the calls. */
  requestId: string;
  service: string;
  name: string;
  kind: "database" | "queue" | "service" | "http";
  system: string;
  count: number;
  totalMs: number;
  /** The first of the calls, to select. */
  firstId: string;
}

const isServer = (kind: string) => kind === "server" || kind === "consumer";
const isClient = (kind: string) => kind === "client" || kind === "producer";

/**
 * Calls each request in a trace repeats, as core-api's breakdown counts them:
 * a request's own client spans down to the next server span, grouped by the
 * callee a joined server span names, else the database or queue system, else
 * the call's name. Worst first.
 */
/** The table a statement reads, added to a span named only "SELECT <database>" (as the API's breakdown does). */
export function dbCallName(name: string, attributes: Readonly<Record<string, string>>): string {
  const table = attributes["db.collection.name"] || attributes["db.sql.table"] || attributes["db.mongodb.collection"] || attributes["db.cassandra.table"]
    || /\b(?:from|into|update|join)\s+[`"[]?([A-Za-z_][\w.$]*)/i.exec(attributes["db.query.text"] || attributes["db.statement"] || "")?.[1] || "";
  return !table || name.toLowerCase().includes(table.toLowerCase()) ? name : withTable(name, table);
}

const SQL_VERB = /^(?:select|insert|update|delete|upsert|merge|with|call|exec|find|aggregate)$/i;

/** The table added as instrumentations that know it name the span ("SELECT shop.prices"), as the API does. */
function withTable(name: string, table: string): string {
  const fields = name.trim().split(/\s+/);
  if (fields.length === 1 && SQL_VERB.test(name.trim())) return `${name} ${table}`;
  if ((fields.length === 1 && !name.includes(".")) || (fields.length === 2 && !fields[1].includes("."))) return `${name}.${table}`;
  return `${name} · ${table}`;
}

export function repeatedInTrace(spans: ReadonlyArray<TraceSpan>): RepeatedInTrace[] {
  const children = new Map<string, TraceSpan[]>();
  for (const s of spans) {
    if (!s.parent_id) continue;
    const list = children.get(s.parent_id);
    if (list) list.push(s); else children.set(s.parent_id, [s]);
  }
  const out: RepeatedInTrace[] = [];
  for (const request of spans) {
    if (!isServer(request.kind)) continue;
    const groups = new Map<string, RepeatedInTrace>();
    const walk = (id: string) => {
      for (const s of children.get(id) ?? []) {
        if (s.service !== request.service || isServer(s.kind)) continue;
        if (isClient(s.kind)) {
          const callee = (children.get(s.id) ?? []).find((c) => isServer(c.kind));
          const db = s.attributes["db.system.name"] || s.attributes["db.system"] || "";
          const queue = s.attributes["messaging.system"] || "";
          const call = callee ? { kind: "service" as const, system: callee.service, name: callee.name }
            : db ? { kind: "database" as const, system: db, name: dbCallName(s.name, s.attributes) }
            : queue ? { kind: "queue" as const, system: queue, name: s.name }
            : { kind: "http" as const, system: "", name: s.name };
          const key = `${call.kind}\u0000${call.system}\u0000${call.name}`;
          const g = groups.get(key);
          if (g) { g.count++; g.totalMs += s.duration_ms; }
          else groups.set(key, { requestId: request.id, service: request.service, ...call, count: 1, totalMs: s.duration_ms, firstId: s.id });
        }
        walk(s.id);
      }
    };
    walk(request.id);
    for (const g of groups.values()) if (g.count >= REPEATED_CALL_MIN) out.push(g);
  }
  return out.sort((a, b) => b.totalMs - a.totalMs || a.name.localeCompare(b.name));
}

/** What a dependency is called on the page: a service by name, anything else by its peer name or system. */
export function dependencyLabel(c: { kind: string; system: string; peer: string; peer_id: string }): string {
  if (c.kind === "service") return c.peer_id || c.system;
  return c.peer || c.system || "Unnamed endpoint";
}

/** The note under the calls-per-endpoint table: what was read and what is still joining. */
export function serviceCallsNote(c: { endpoints: number; pending: number; unjoined: string[] }): string {
  const parts = [`From the joined requests of the ${c.endpoints} busiest endpoint${c.endpoints === 1 ? "" : "s"} in the last hour.`];
  if (c.pending) parts.push(`${c.pending} ${c.pending === 1 ? "is" : "are"} still being joined and will appear at the next refresh.`);
  if (c.unjoined.length) parts.push(`${c.unjoined.length} had requests that could not be joined to calls (${c.unjoined.slice(0, 3).join(", ")}${c.unjoined.length > 3 ? ", …" : ""}).`);
  return parts.join(" ");
}
