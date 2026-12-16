import type { ObsServiceMap, ObsWorkloads, ObservabilityApi, ObsWorkspace } from "../api/observability.ts";
import { rps, usePageData } from "./observabilityShared.tsx";

// An empty integration page still knows something: what this workspace runs
// (pod names) and what its services call (the service map). Listing that turns
// "nothing configured" into "these are the ones to add".

export type DetectedKind = "database" | "queue" | "external";

// Matched against a name's parts ("csi-azuredisk-node" is not Redis), with a digit suffix allowed ("redis6").
const part = (...names: string[]) => new RegExp(`(^|[-_./])(${names.join("|")})\\d*($|[-_./])`, "i");

const ENGINES: Array<{ kind: DetectedKind; engine: string; match: RegExp }> = [
  { kind: "database", engine: "PostgreSQL", match: part("postgres", "postgresql", "pg", "patroni", "pgbouncer", "cnpg", "timescaledb") },
  { kind: "database", engine: "Redis", match: part("redis", "valkey", "keydb") },
  { kind: "database", engine: "MySQL", match: part("mysql", "mariadb", "percona") },
  { kind: "database", engine: "MongoDB", match: part("mongo", "mongodb") },
  { kind: "database", engine: "Elasticsearch", match: part("elasticsearch", "opensearch") },
  { kind: "queue", engine: "Kafka", match: part("kafka", "redpanda", "strimzi") },
  { kind: "queue", engine: "RabbitMQ", match: part("rabbit", "rabbitmq") },
  { kind: "queue", engine: "NATS", match: part("nats") },
];

const engineOf = (kind: DetectedKind, name: string) => ENGINES.find((e) => e.kind === kind && e.match.test(name))?.engine;

/** Addresses are not names a reader can act on. */
const isAddress = (id: string) => /^\d{1,3}(\.\d{1,3}){3}(:\d+)?$/.test(id) || id.includes("::");

const isPublicHost = (id: string) => /^[a-z0-9-]+(\.[a-z0-9-]+)*\.[a-z]{2,}(:\d+)?$/i.test(id) && !/\.(svc|local|internal|cluster)(\.|:|$)/i.test(id);

type Row = { name: string; engine: string; detail: string };

function detected(kind: DetectedKind, map: ObsServiceMap | null, workloads: ObsWorkloads | null): { traffic: Row[]; running: Row[] } {
  const traffic: Row[] = [];
  const nodeName = new Map((map?.nodes ?? []).map((n) => [n.id, n.name]));
  for (const node of map?.nodes ?? []) {
    // core-api names peers (phase 15.2): a cache is listed with the databases, the internet is "Internet (…)".
    const nodeKind = node.kind === "cache" ? "database" : node.kind;
    if (nodeKind !== kind || isAddress(node.id)) continue;
    if (kind === "external" && !node.name.startsWith("Internet") && !isPublicHost(node.name)) continue;
    const callers = (map?.edges ?? []).filter((e) => e.target === node.id);
    const rate = callers.reduce((sum, e) => sum + (e.rps ?? 0), 0);
    // No technology in the spans: say so, rather than repeat the page's own kind.
    const engine = kind === "external" ? "HTTP" : node.system ? node.system : engineOf(kind, node.name) ?? "Engine unknown";
    // Who calls it is how a reader finds which database this is.
    const names = callers.map((e) => nodeName.get(e.source) ?? e.source).sort();
    const from = names.length > 3 ? `${names.slice(0, 3).join(", ")} +${names.length - 3}` : names.join(", ");
    const calls = `${from ? `from ${from}` : "no callers"}${rate ? ` · ${rps(rate)} req/s` : ""}`;
    // "Internet" is public addresses called without a host name: no check can
    // target that until someone names the API behind it.
    const unnamed = kind === "external" && node.name.startsWith("Internet");
    traffic.push(unnamed
      ? { name: `Public addresses without a host name${node.name.slice("Internet".length)}`, engine, detail: `${calls} · find the API's URL to check it` }
      : { name: node.name, engine, detail: calls });
  }
  traffic.sort((a, b) => a.name.localeCompare(b.name));
  const owners = new Map<string, Row & { pods: number }>();
  if (kind !== "external") for (const pod of workloads?.pods ?? []) {
    const owner = pod.owner || pod.pod;
    const engine = engineOf(kind, owner);
    if (!engine) continue;
    const key = `${pod.namespace}/${owner}`;
    const row = owners.get(key) ?? { name: key, engine, detail: "", pods: 0 };
    row.pods++;
    row.detail = `${row.pods} pod${row.pods === 1 ? "" : "s"}`;
    owners.set(key, row);
  }
  const running = [...owners.values()].sort((a, b) => a.name.localeCompare(b.name)).map(({ name, engine, detail }) => ({ name, engine, detail }));
  return { traffic, running };
}

const LIMIT = 12;

function List({ title, rows }: { title: string; rows: Row[] }) {
  if (!rows.length) return null;
  return <div className="obs-detected-list">
    <h5>{title}</h5>
    <ul>{rows.slice(0, LIMIT).map((r) => <li key={r.name}><span className="obs-chip">{r.engine}</span><code title={r.name}>{r.name}</code><small className="muted">{r.detail}</small></li>)}</ul>
    {rows.length > LIMIT && <small className="muted">and {rows.length - LIMIT} more</small>}
  </div>;
}

const COPY: Record<DetectedKind, { title: string; empty: string; next: string }> = {
  database: { title: "Detected in this workspace", empty: "No database pods or database calls seen in this range.", next: "An administrator can add them under Add database to see their connections, load, latency, slow queries and plans." },
  queue: { title: "Detected in this workspace", empty: "No queue pods or queue calls seen in this range.", next: "Add these to the agent's integration configuration to see depth, consumers and lag." },
  external: { title: "Worth a synthetic check", empty: "No outside dependencies seen in this range.", next: "Services here call these outside dependencies; a check on each tells you when one is down before your users do." },
};

/** What this workspace runs or calls of one kind, for an integration page that has nothing configured yet. */
export function DetectedCard({ api, workspace, range, tick, kind }: { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number; kind: DetectedKind }) {
  const map = usePageData<ObsServiceMap>(() => api.serviceMap(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const pods = usePageData<ObsWorkloads | null>(() => (kind === "external" ? Promise.resolve(null) : api.workloads(workspace.cluster, workspace.project, range)), [api, workspace.cluster, workspace.project, range, tick, kind]);
  if (!map.data && !pods.data) return null;
  const { traffic, running } = detected(kind, map.data ?? null, pods.data ?? null);
  const copy = COPY[kind];
  return <section className="card obs-detected" aria-label={copy.title}>
    <h4>{copy.title}</h4>
    {!traffic.length && !running.length ? <p className="muted">{copy.empty}</p> : <>
      <p className="muted">{copy.next}</p>
      <div className="obs-detected-cols">
        <List title="Called by your services" rows={traffic} />
        <List title="Running as pods" rows={running} />
      </div>
    </>}
  </section>;
}
