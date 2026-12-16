// Observability phase 13.7: a workload summed up without YAML. What it is,
// whether it has what it asked for, how it would survive a node failing,
// and whether its pods are sized right. Deterministic rules; each finding
// names its evidence.

import { explainWaiting } from "./observabilityPod.ts";

export interface WorkloadPodLike { pod: string; phase: string; node?: string; restarts: number; memory_bytes: number | null; memory_limit_bytes: number | null }
export interface WorkloadIssueLike { pod: string; container: string; state: string; reason: string; exit_code: number | null }
export interface WorkloadSizeLike { pod: string; container: string; cpu_advice: string; memory_advice: string; cpu_request: number | null; cpu_peak: number | null; memory_request_bytes: number | null; memory_limit_bytes: number | null; memory_peak_bytes: number | null }

export interface WorkloadInput {
  kind: string;
  pods: WorkloadPodLike[];
  replicas?: { desired: number; ready: number } | null;
  issues: WorkloadIssueLike[];
  sizing: WorkloadSizeLike[];
  vulnerabilities?: { critical: number; high: number } | null;
  failedControls?: number;
}

export interface WorkloadFinding { severity: "bad" | "warn" | "info"; title: string; evidence: string; steps: string[] }

const mib = (b: number) => `${Math.round(b / 1048576)} MiB`;
const cores = (c: number) => (c < 1 ? `${Math.round(c * 1000)}m` : `${c.toFixed(2)} cores`);

/** Everything worth a look on a workload, worst first. */
export function workloadFindings(w: WorkloadInput): WorkloadFinding[] {
  const out: WorkloadFinding[] = [];
  const r = w.replicas;
  if (r && r.ready < r.desired) out.push({ severity: r.ready === 0 ? "bad" : "warn", title: `${r.ready} of ${r.desired} replicas ready`,
    evidence: r.ready === 0 ? "No replica is ready: the workload serves nothing." : `${r.desired - r.ready} replica${r.desired - r.ready > 1 ? "s are" : " is"} not ready, so it runs with less capacity than asked for.`,
    steps: ["Open the pods that are not ready: their Overview names why.", "If a rollout is in progress, wait for it or check the new version's pods."] });
  const seen = new Set<string>();
  for (const i of w.issues) {
    const key = `${i.reason}|${i.container}`;
    if (seen.has(key)) continue;
    seen.add(key);
    const pods = w.issues.filter((x) => x.reason === i.reason && x.container === i.container).length;
    const why = explainWaiting(i.reason);
    out.push({ severity: "bad", title: `${i.container}: ${i.reason}`, evidence: `${pods} pod${pods > 1 ? "s" : ""}: ${why?.meaning ?? `the container is ${i.state} (${i.reason}${i.exit_code !== null ? `, exit ${i.exit_code}` : ""}).`}`,
      steps: why?.steps ?? ["Open the pod: its Overview explains the exit code, and its Logs show the last lines."] });
  }
  const restarts = w.pods.reduce((n, p) => n + p.restarts, 0);
  if (restarts > 0 && !w.issues.length) out.push({ severity: "warn", title: `${restarts} restart${restarts > 1 ? "s" : ""}`,
    evidence: `${w.pods.filter((p) => p.restarts > 0).length} of ${w.pods.length} pods restarted. Every restart drops in-flight requests.`, steps: ["Open the pod with the most restarts: its Overview names the last exit reason."] });
  for (const p of w.pods) {
    if (p.memory_bytes !== null && p.memory_limit_bytes && p.memory_bytes / p.memory_limit_bytes >= 0.9) {
      out.push({ severity: "warn", title: "Close to its memory limit", evidence: `${p.pod} uses ${mib(p.memory_bytes)} of its ${mib(p.memory_limit_bytes)} limit (${Math.round((100 * p.memory_bytes) / p.memory_limit_bytes)}%): the next spike is OOMKilled.`,
        steps: ["Raise the memory limit, or find what grows on a heap profile."] });
      break;
    }
  }
  const running = w.pods.filter((p) => p.phase === "Running");
  const nodes = new Set(running.map((p) => p.node).filter(Boolean));
  if (running.length >= 2 && nodes.size === 1 && w.kind !== "DaemonSet") out.push({ severity: "warn", title: "Every replica on one node",
    evidence: `All ${running.length} running pods sit on ${[...nodes][0]}: one node failing or draining takes the whole workload down.`,
    steps: ["Add a topologySpreadConstraint or pod anti-affinity on kubernetes.io/hostname."] });
  const desired = r?.desired ?? running.length;
  if (desired === 1 && (w.kind === "Deployment" || w.kind === "StatefulSet" || w.kind === "ReplicaSet")) out.push({ severity: "info", title: "A single replica",
    evidence: "Only one pod serves this workload: each restart, rollout or node drain is a short outage.", steps: ["Run at least two replicas and add a PodDisruptionBudget, if the application allows it."] });
  const under = w.sizing.filter((s) => s.memory_advice === "under");
  if (under.length) {
    const s = under[0];
    out.push({ severity: "warn", title: "Memory request below real use", evidence: `${s.container} peaked at ${s.memory_peak_bytes !== null ? mib(s.memory_peak_bytes) : "?"} against a request of ${s.memory_request_bytes !== null ? mib(s.memory_request_bytes) : "?"}${s.memory_limit_bytes ? ` and a limit of ${mib(s.memory_limit_bytes)}` : ""}${under.length > 1 ? ` (${under.length} containers like this)` : ""}. Pods using more than they request are evicted first when the node runs short.`,
      steps: ["Set the memory request near the observed peak.", "Keep the limit with headroom above it."] });
  }
  const cpuUnder = w.sizing.filter((s) => s.cpu_advice === "under");
  if (cpuUnder.length) {
    const s = cpuUnder[0];
    out.push({ severity: "info", title: "CPU request below real use", evidence: `${s.container} peaked at ${s.cpu_peak !== null ? cores(s.cpu_peak) : "?"} against a request of ${s.cpu_request !== null ? cores(s.cpu_request) : "?"}: the scheduler places it as if it needed less, so it competes for CPU on busy nodes.`,
      steps: ["Raise the CPU request toward the usual peak."] });
  }
  const missing = w.sizing.filter((s) => s.cpu_advice === "missing" || s.memory_advice === "missing");
  if (missing.length) out.push({ severity: "info", title: "Requests or limits not set", evidence: `${[...new Set(missing.map((s) => s.container))].join(", ")} run${missing.length === 1 ? "s" : ""} without a request or limit: the scheduler cannot plan for it and one container can starve its neighbours.`,
    steps: ["Set CPU and memory requests from the observed use, and a memory limit."] });
  const over = w.sizing.filter((s) => s.memory_advice === "over" || s.cpu_advice === "over");
  if (over.length) out.push({ severity: "info", title: "Requests far above use", evidence: `${[...new Set(over.map((s) => s.container))].join(", ")} use${over.length === 1 ? "s" : ""} under 30% of what ${over.length === 1 ? "it requests" : "they request"} at peak: the node keeps that room reserved for nothing.`,
    steps: ["Lower the requests toward the observed peak to free room and cost."] });
  if (w.vulnerabilities?.critical) out.push({ severity: "bad", title: `${w.vulnerabilities.critical} critical vulnerabilit${w.vulnerabilities.critical > 1 ? "ies" : "y"}`,
    evidence: "Images of this workload carry critical CVEs.", steps: ["Open each CVE below: it says how urgent it is and what to upgrade."] });
  if (w.failedControls) out.push({ severity: "info", title: `${w.failedControls} failed configuration check${w.failedControls > 1 ? "s" : ""}`,
    evidence: "The security scanner found settings that weaken this workload (privileges, capabilities, missing limits).", steps: ["Open the Security view for this workload to see each check and its fix."] });
  const rank = { bad: 0, warn: 1, info: 2 };
  return out.sort((a, b) => rank[a.severity] - rank[b.severity]);
}
