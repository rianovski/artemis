// Phase 11.7: grouping network flows the way Datadog's Network page does —
// by workload (a pod named after its Deployment, StatefulSet or DaemonSet,
// which then lines up with the Service of the same name), by pod or by
// namespace — and summing the pairs that land on the same two ends.

export type FlowGroup = "workload" | "pod" | "namespace";

export interface FlowEnd { name: string; kind: string; namespace: string }
export interface FlowLike {
  source: string; source_kind: string; source_namespace: string;
  destination: string; destination_kind: string; destination_namespace: string;
  sent_bytes_per_sec: number | null; recv_bytes_per_sec: number | null; connections: number | null;
  requests_per_sec?: number | null; latency_ms?: number | null; retransmits_per_sec?: number | null; connect_failed_per_sec?: number | null;
}
/** latency is the request-weighted mean of the pairs; null when none had requests. retransmits and connectFailed sum the pairs that report them, null when none does. */
export interface GroupedFlow { source: FlowEnd; destination: FlowEnd; sent: number; recv: number; connections: number; pairs: number; requests: number; latency: number | null; retransmits: number | null; connectFailed: number | null }

/** "ns/orders-5c797bb798-zzzth" → "ns/orders"; "ns/kafka-0" → "ns/kafka"; "ns/agent-p4ggz" → "ns/agent".
 * Kubernetes writes its random parts without vowels, 0, 1 and 3, which tells "-gateway-" and "-proxy" in a name from a hash. */
export function workloadOf(pod: string): string {
  return pod.replace(/-(?:[b-df-hj-np-tv-xz2456789]{6,10}|\d{6,10})-[a-z0-9]{5}$/, "").replace(/-(?:[b-df-hj-np-tv-xz2456789]{5}|(?=[a-z]*\d)[a-z0-9]{5})$/, "").replace(/-\d+$/, "");
}

export function endOf(name: string, kind: string, namespace: string, group: FlowGroup): FlowEnd {
  if (kind !== "pod" && kind !== "service") return { name: kind, kind, namespace: "" };
  if (group === "namespace") return { name: namespace || name.split("/")[0], kind: "namespace", namespace };
  if (group === "workload") return { name: kind === "pod" ? workloadOf(name) : name, kind: "workload", namespace };
  return { name, kind, namespace };
}

export function groupFlows(flows: FlowLike[], group: FlowGroup): GroupedFlow[] {
  const byKey = new Map<string, GroupedFlow>();
  for (const f of flows) {
    const source = endOf(f.source, f.source_kind, f.source_namespace, group);
    const destination = endOf(f.destination, f.destination_kind, f.destination_namespace, group);
    if (source.name === destination.name) continue;
    const key = `${source.kind}:${source.name}→${destination.kind}:${destination.name}`;
    const g = byKey.get(key) ?? { source, destination, sent: 0, recv: 0, connections: 0, pairs: 0, requests: 0, latency: null, retransmits: null, connectFailed: null };
    g.sent += f.sent_bytes_per_sec ?? 0;
    g.recv += f.recv_bytes_per_sec ?? 0;
    g.connections += f.connections ?? 0;
    g.pairs += 1;
    if (f.retransmits_per_sec !== null && f.retransmits_per_sec !== undefined) g.retransmits = (g.retransmits ?? 0) + f.retransmits_per_sec;
    if (f.connect_failed_per_sec !== null && f.connect_failed_per_sec !== undefined) g.connectFailed = (g.connectFailed ?? 0) + f.connect_failed_per_sec;
    const requests = f.requests_per_sec ?? 0;
    if (requests > 0 && f.latency_ms !== null && f.latency_ms !== undefined) {
      g.latency = ((g.latency ?? 0) * g.requests + f.latency_ms * requests) / (g.requests + requests);
      g.requests += requests;
    }
    byKey.set(key, g);
  }
  return [...byKey.values()].sort((a, b) => b.sent + b.recv - (a.sent + a.recv) || a.source.name.localeCompare(b.source.name));
}
