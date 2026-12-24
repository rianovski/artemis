// Observability phase 14.0: Home, what needs attention in a workspace.
// core-api joins the pages into issues (one per entity); this file turns an
// issue into what the page shows: which entity its name opens, why it
// happened (phase 13's deterministic rules, reused, never a second copy) and
// one sentence on what was checked.

import type { ObsEntity } from "./observabilityEntity.ts";
import { diagnoseError } from "./observabilityDiagnose.ts";
import { explainAnomaly, explainEvent, explainMonitor, type Explanation, type Step } from "./observabilityExplain.ts";

export interface HealthEntityLike { kind: string; namespace?: string; name: string }
export interface HealthSignalLike { source: string; severity: string; title: string; detail: string; reason?: string; value?: number; change_pct?: number; view: string; ref?: string }
export interface HealthIssueLike { id: string; severity: string; entity: HealthEntityLike; title: string; since?: string; sources: string[]; signals: HealthSignalLike[] }
export interface HealthSourceLike { key: string; label: string; status: string; checked: number; unit: string; found: number }

export const ENTITY_KIND_LABELS: Record<string, string> = { service: "Service", workload: "Workload", pod: "Pod", node: "Host", volume: "Volume", check: "Synthetic check", azure: "Azure resource", workspace: "Workspace", database: "Database", queue: "Queue" };

export const SOURCE_LABELS: Record<string, string> = {
  monitor: "Monitor", error_rate: "Error rate", slo: "SLO", new_error: "New error", anomaly: "Anomaly Radar", workload: "Replicas",
  container: "Container", deployment: "Deployment", network: "Network", node: "Node", volume: "Volume", host: "Host", synthetic: "Uptime Checks", security: "Security signal", database: "Database", queue: "Queue", app: "Web or mobile app",
};

/** What an issue's name opens. A volume opens its namespace; a check has no panel. */
export function healthEntity(e: HealthEntityLike): ObsEntity | null {
  switch (e.kind) {
    case "service": return { kind: "service", name: e.name };
    case "workload": return e.namespace ? { kind: "workload", namespace: e.namespace, name: e.name } : null;
    case "pod": return e.namespace ? { kind: "pod", namespace: e.namespace, name: e.name } : null;
    case "node": return { kind: "node", name: e.name };
    case "volume": return e.namespace ? { kind: "namespace", name: e.namespace } : null;
    default: return null;
  }
}

const SIDE_CAUSE: Record<string, string> = {
  "this service": "The fault is most likely in this service's own code or configuration.",
  "a dependency": "The fault is most likely in something this service calls.",
  "the caller": "The fault is most likely in the caller: its credentials, its input or its timeout.",
  "the platform": "The fault is most likely in the platform under the service (network, DNS, disk).",
};

const volumeSteps = (e: HealthEntityLike): Step[] => [
  { text: "Check the claim's status, size and storage class.", go: { view: "kubernetes" }, label: "Kubernetes › PVCs" },
  ...(e.namespace ? [{ text: "Check the pods in the namespace that use the claim.", go: { entity: { kind: "namespace" as const, name: e.namespace } }, label: "Open the namespace" }] : []),
];

/** Workload and pod phase, replica and job signals that no Kubernetes event rule covers. */
function explainWorkloadSignal(s: HealthSignalLike, e: HealthEntityLike): Explanation | null {
  const reason = s.reason ?? "";
  const pod: Step[] = s.ref && e.namespace ? [{ text: "Open the pod: its Overview names the state it is in and its events say why.", go: { entity: { kind: "pod", namespace: e.namespace, name: s.ref } }, label: "Open the pod" }] : [];
  const workloadStep: Step[] = e.namespace ? [{ text: "Open the workload: its pods show how it is coping.", go: { entity: { kind: "workload" as const, namespace: e.namespace, name: e.name } }, label: "Open the workload" }] : [];
  const hpaStep: Step = { text: "Check the autoscaler's pods, limits and status.", go: { view: "kubernetes" }, label: "Kubernetes › HPA" };
  const events: Step = { text: "Read the events around the time it started.", go: { view: "events" }, label: "Events" };
  switch (reason) {
    case "replicas": return { title: "Fewer replicas running than wanted", severity: "warn", evidence: s.detail || reason,
      meaning: "The controller wants more copies than are ready, so the workload serves with less capacity than planned, or nothing at all.",
      causes: ["New pods fail to start: a crash at start-up, an image that cannot be pulled or a failing readiness probe.", "No node has room for the pods, so they wait Pending.", "A rollout is still in progress (normal for a few minutes).", "A node went down and its pods are being replaced."],
      steps: [...(e.namespace ? [{ text: "Open the workload: its pods show which ones are not ready and why.", go: { entity: { kind: "workload" as const, namespace: e.namespace, name: e.name } }, label: "Open the workload" }] : []),
        events, { text: "If pods are Pending, compare the requests with what the nodes have left.", go: { view: "kubernetes" }, label: "Kubernetes › Nodes" }] };
    case "job_failed": return { title: "Job failed", severity: "bad", evidence: s.detail || reason,
      meaning: "The Job's pods failed more often than it allows, so it stopped retrying and its work did not finish.",
      causes: ["The task itself fails: read the exit code and last log lines of its pods.", "A setting, secret or dependency the task needs is missing or unreachable.", "The task ran past its deadline or ran out of memory."],
      steps: [{ text: "Open the job's pods and read their exit codes and logs.", go: { view: "kubernetes" }, label: "Kubernetes › Jobs" }, events,
        { text: "Fix the cause, then delete the failed Job so its schedule or pipeline creates a fresh one." }] };
    case "pdb_blocking": return { title: "Disruption budget blocks evictions", severity: "warn", evidence: s.detail || reason,
      meaning: "The budget allows no pod of this workload to be taken down, so a node drain or a rolling upgrade of the cluster waits on it until the workload has a spare pod.",
      causes: ["Fewer pods are healthy than the budget needs, so no spare one can go: some are not ready or are crashing.", "The budget needs every replica (minAvailable equals the replica count, or a percentage that rounds up to all of them).", "The workload runs a single replica."],
      steps: [...(e.namespace ? [{ text: "Open the workload: its pods show which ones are not ready.", go: { entity: { kind: "workload" as const, namespace: e.namespace, name: e.name } }, label: "Open the workload" }] : []),
        { text: "Check the budget's healthy and wanted counts.", go: { view: "kubernetes" }, label: "Kubernetes › PDB" },
        { text: "Add a replica, or lower minAvailable so one pod may be taken down." }] };
    case "hpa_at_max": return { title: "Autoscaler at its maximum", severity: "warn", evidence: s.detail || reason,
      meaning: "The autoscaler already runs as many pods as it is allowed, so traffic above this cannot get more pods and requests may slow down or fail.",
      causes: ["Real growth in traffic or work.", "The maximum was set too low for the load.", "Each pod handles less than it should, so the autoscaler keeps asking for more."],
      steps: [...workloadStep, hpaStep, { text: "Raise the maximum, or lower each pod's CPU or memory use, then check the nodes have room for more pods." }] };
    case "hpa_metrics_unavailable": return { title: "Autoscaler cannot read its metrics", severity: "warn", evidence: s.detail || reason,
      meaning: "Scaling is switched off for this autoscaler because it has no metric to decide on, so the workload stays at its current size however busy it gets.",
      causes: ["The metrics server or custom metrics adapter is down or not installed.", "The pods have no CPU or memory request, so utilization cannot be computed.", "The metric it scales on is not being reported."],
      steps: [hpaStep, ...workloadStep, { text: "Make sure the pods set resource requests and the metrics source is running." }] };
    case "hpa_cannot_scale": return { title: "Autoscaler cannot scale", severity: "warn", evidence: s.detail || reason,
      meaning: "The autoscaler reports it cannot change the number of pods, so the workload will not follow load up or down.",
      causes: ["The workload it points at no longer exists or was renamed.", "The autoscaler is not allowed to change the workload.", "The workload's scale setting is rejected."],
      steps: [hpaStep, ...workloadStep, { text: "Check the autoscaler's target and its events." }] };
    case "phase_Pending": return { title: "Pod is waiting to start", severity: "warn", evidence: s.detail || reason,
      meaning: "The pod was accepted but no container is running yet. It stays Pending until it is placed on a node and its volumes and images are ready.",
      causes: ["No node has enough free CPU or memory for its requests.", "Its volume claim is not bound yet.", "Its nodeSelector, affinity or taints match no node.", "The image is still being pulled, or the pull is failing."],
      steps: [...pod, events, { text: "Compare the pod's requests with what each node has left.", go: { view: "kubernetes" }, label: "Kubernetes › Nodes" }] };
    case "phase_Failed": return { title: "Pod ended in failure", severity: "bad", evidence: s.detail || reason,
      meaning: "Every container in the pod has stopped and at least one failed, and Kubernetes will not restart this pod.",
      causes: ["The pod was evicted because its node ran short of memory or disk.", "A container of a Job or a pod with restartPolicy Never exited with an error.", "The node shut down or was drained."],
      steps: [...pod, events, { text: "Check the node's memory and disk around that time.", go: { view: "hosts" }, label: "Hosts" }] };
    case "phase_Unknown": return { title: "Pod state is not known", severity: "bad", evidence: s.detail || reason,
      meaning: "The control plane cannot get the pod's state because its node stopped reporting. The pod may still be running there.",
      causes: ["The node is down or lost its network.", "The kubelet on the node stopped."],
      steps: [{ text: "Check whether the node is still reporting.", go: { view: "hosts" }, label: "Hosts" }, ...pod, events] };
    default: return null;
  }
}

function explainDiskBusy(s: HealthSignalLike, e: HealthEntityLike): Explanation {
  return { title: "Host disk saturated", severity: s.severity === "critical" ? "bad" : "warn", evidence: s.detail || s.title,
    meaning: "The busiest block device on this host is busy almost all the time, so reads and writes queue behind it and everything waiting on disk slows down.",
    causes: ["One pod writing or reading heavily (logs, a database without its own volume, image pulls).", "A disk or volume class too slow for the load.", "A cloud volume that reached its throughput or IOPS limit."],
    steps: [{ text: "Open the host: its Storage tab shows which disk is busy.", go: { entity: { kind: "node", name: e.name } }, label: "Open the host" },
      { text: "Find the process doing the I/O.", go: { view: "processes" }, label: "Processes" },
      { text: "Use a faster volume class or spread the writes over more disks." }] };
}

const openPod = (s: HealthSignalLike, e: HealthEntityLike, text: string): Step[] =>
  (s.ref && e.namespace ? [{ text, go: { entity: { kind: "pod" as const, namespace: e.namespace, name: s.ref } }, label: "Open the pod" }] : []);

/** A process inside a running container was killed for memory: no restart, no OOMKilled reason. */
function explainOomProcess(s: HealthSignalLike, e: HealthEntityLike): Explanation {
  return { title: "Process killed for memory", severity: "warn", evidence: s.detail || s.title,
    meaning: "The container's memory limit was exceeded and the kernel killed one process inside it. The container itself kept running, so its restart count and OOMKilled reason stay clean, but requests handled by that process failed or were cut short.",
    causes: ["A worker or child process (nginx, php-fpm or gunicorn workers, a build or batch child) grew past what the limit leaves for the whole container.", "Too many workers for the memory limit: each one is small, together they exceed it.", "Memory a JVM or runtime uses outside its heap (native memory, thread stacks, buffers) is not counted in the heap setting.", "A leak or a large request in one process."],
    steps: [...openPod(s, e, "Open the pod: the container's memory against its limit is on the Metrics tab."),
      { text: "Check memory per process on the pod's host to see which process is large.", go: { view: "processes" }, label: "Processes" },
      { text: "Raise the memory limit, or lower the worker count or per-process memory settings so the total fits under the limit." }] };
}

/** DNS lookups from a pod fail or go unanswered. */
function explainDnsFailing(s: HealthSignalLike, e: HealthEntityLike): Explanation {
  return { title: "DNS lookups failing", severity: "warn", evidence: s.detail || s.title,
    meaning: "A share of the pod's DNS queries get a resolver failure or no answer, so connections to anything it reaches by name can fail or start slowly.",
    causes: ["The cluster DNS (CoreDNS) is overloaded, restarting or failing: SERVFAIL answers.", "The upstream resolver is unreachable or slow: queries time out with no answer.", "A search-list (ndots) amplification: each name is tried with several suffixes, multiplying the queries the resolver must answer.", "A wrong service name or namespace in the app's configuration; that shows as NXDOMAIN, which is counted separately and is not part of this signal."],
    steps: [...openPod(s, e, "Open the pod: its Network tab shows the DNS numbers and who it talks to."),
      { text: "Look for DNS-heavy pods and failure shares across the workspace.", go: { view: "network" }, label: "Network › DNS" },
      { text: "Check the cluster DNS pods for restarts and load.", go: { view: "kubernetes" }, label: "Kubernetes" },
      { text: "Lower ndots for the pod, or use fully qualified names ending in a dot for names it looks up often." }] };
}

/** A new version after which the service fails more or answers slower (phase 15.5). */
function explainFaultyDeployment(s: HealthSignalLike, e: HealthEntityLike): Explanation {
  return { title: "A new version made the service worse", severity: "bad", evidence: s.detail || s.title,
    meaning: "The service's error rate or p95 is clearly worse in the half hour after this version started running than in the half hour before it. Nothing else in these figures changed with it, so the version is the first suspect.",
    causes: ["A code change in the version introduced the failures or the slowness.",
      "The version needs configuration, a secret or a database change that is not in place yet.",
      "A dependency the version calls differently is failing or slow.",
      "During a rolling update, pods of the old and the new version run together and the new ones are not ready for the traffic they get."],
    steps: [{ text: "Open the service's Deployments: the version's own figures and the half hours it was judged on are there.", go: { entity: { kind: "service", name: e.name } }, label: "Open the service" },
      { text: "Read the new errors the version brought and the traces that fail.", go: { view: "errors" }, label: "Error Inbox" },
      { text: "Roll back to the version before it if users are affected, then fix it and deploy again." }] };
}

/** A database or cache that does not answer, or a Redis short of memory. */
function explainDatabase(s: HealthSignalLike, e: HealthEntityLike): Explanation | null {
  const reason = s.reason ?? "";
  const page: Step = { text: "Open its row: memory, clients and load of the last hours.", go: { view: "databases" }, label: "Database" };
  const base = { severity: s.severity === "critical" ? "bad" as const : "warn" as const, evidence: s.detail || s.title };
  if (reason.endsWith("_down")) {
    const x = explainMonitor("database_down", [{ group: e.name, status: s.severity === "critical" ? "critical" : "warn" }]);
    return x && { ...x, evidence: s.detail || x.evidence };
  }
  if (reason === "redis_memory") return { ...base, title: "Redis almost out of memory",
    meaning: "At its limit Redis either removes keys to make room or refuses every write, depending on maxmemory-policy. With noeviction the applications start to see errors.",
    causes: ["Keys written without an expiry, so the data only grows.", "A few very large keys (lists, sets or hashes that are never trimmed).", "More traffic or data than the limit was set for."],
    steps: [page, { text: "Find the largest keys (redis-cli --bigkeys) and those without an expiry." }, { text: "Give keys an expiry, or raise maxmemory. Check maxmemory-policy: noeviction refuses writes when full." }] };
  if (reason === "redis_evicting") return { ...base, title: "Cache too small for its data",
    meaning: "Keys are removed before they are read again, so most reads miss and go to the database behind the cache.",
    causes: ["The data people read no longer fits in maxmemory.", "Many keys are written once and never read.", "Keys that change with every request, so nothing is ever found again."],
    steps: [page, { text: "Raise maxmemory, or stop caching what is rarely read." }, { text: "Check whether the database behind it got busier at the same time.", go: { view: "db-queries" }, label: "Query Metrics" }] };
  return null;
}

/** A queue nobody reads, one whose readers take nothing, or a backlog that keeps growing. */
function explainQueue(s: HealthSignalLike, e: HealthEntityLike): Explanation | null {
  const kafka = e.name.includes(" on ");
  const page: Step = { text: "Compare what arrives with what is read, and since when the backlog grows.", go: { view: "queues" }, label: "Queue" };
  const base = { severity: s.severity === "critical" ? "bad" as const : "warn" as const, evidence: s.detail || s.title };
  switch (s.reason) {
    case "queue_unread": return { ...base, title: kafka ? "No member reads the topic" : "Nobody reads the queue",
      meaning: "Messages keep arriving and nothing takes them, so the work they stand for does not happen until a consumer is back.",
      causes: ["The consuming service is down, crashing or scaled to zero.", kafka ? "Its members lost the connection to Kafka, or their credentials were changed." : "It lost its connection to RabbitMQ, or its credentials were changed.",
        kafka ? "The group is no longer used and only its offsets are left: delete it then." : "The queue is no longer used, but something still publishes to it."],
      steps: [{ text: "Check that the consuming service runs: its pods, restarts and last logs.", go: { view: "workloads" }, label: "Containers" },
        { text: "Look for connection or sign-in errors to the broker in its logs.", go: { view: "logs" }, label: "Logs" }, page] };
    case "queue_stuck": return { ...base, title: "Consumers are connected but read nothing",
      meaning: "The readers hold their connection and still take no message, so they hang or wait on something. Restarting them often helps for a while and hides the cause.",
      causes: ["Every worker waits on a slow or blocked call: a database lock, an HTTP call without a timeout.", kafka ? "The group keeps rebalancing, or one bad message is retried forever." : "Consumers reached their prefetch limit with messages they never acknowledge."],
      steps: [{ text: "Open the consumer's traces and find the call it waits in.", go: { view: "traces" }, label: "Traces" }, { text: "Check the database it writes to for blocked sessions.", go: { view: "databases" }, label: "Database" }, page] };
    case "queue_behind": return { ...base, title: "Backlog keeps growing",
      meaning: "More arrives than is read, so every new message waits longer than the one before, and whatever depends on it is late.",
      causes: ["Each message takes longer to process than before: a slower database or dependency, or a new version.", "More messages arrive than usual.", kafka ? "Too few members, or fewer partitions than members can share." : "Too few consumers, or a prefetch limit that is too low."],
      steps: [page, { text: "Check whether the consumer's own calls got slower.", go: { view: "traces" }, label: "Traces" }, { text: "Look for a release of the consumer at the time it started.", go: { view: "deployments" }, label: "Deployments" },
        { text: kafka ? "Add members, up to the topic's partition count." : "Add consumers or raise their prefetch." }] };
    default: return null;
  }
}

/** Why one signal fired and what to check, from the rules the other pages use. */
export function explainSignal(s: HealthSignalLike, e: HealthEntityLike): Explanation | null {
  const reason = s.reason ?? "";
  const status = s.severity === "critical" ? "critical" : "warn";
  switch (s.source) {
    case "monitor": case "host": case "slo":
      if (s.source === "host" && reason === "host_disk_busy") return explainDiskBusy(s, e);
      return explainMonitor(reason, [{ group: e.name, status }]);
    case "app": {
      const x = explainMonitor(reason, [{ group: e.name, status }]);
      return x && { ...x, evidence: s.detail || x.evidence };
    }
    case "volume":
      if (reason === "pvc_Pending") return { title: "Volume claim not bound", severity: "warn", evidence: s.detail || reason,
        meaning: "The claim has no volume yet, so any pod that needs it cannot start.",
        causes: ["No storage class matches the claim, or the default one is missing.", "The storage provisioner failed to create the volume (out of capacity or quota).", "The claim waits for a pod to use it before a volume is created (normal when no pod uses it yet)."],
        steps: [...volumeSteps(e), { text: "Read the claim's events for the provisioner's error.", go: { view: "events" }, label: "Events" }] };
      if (reason === "pvc_Lost") return { title: "Volume behind the claim is gone", severity: "bad", evidence: s.detail || reason,
        meaning: "The claim was bound to a volume that no longer exists. The data on it may be lost, and pods using it cannot start.",
        causes: ["The volume was deleted outside Kubernetes (storage console or tooling).", "The storage backend lost the disk."],
        steps: [...volumeSteps(e), { text: "Check whether a backup or snapshot of the volume exists before changing the claim." }] };
      return reason === "pvc_full" ? explainMonitor("pvc_full", [{ group: `${e.namespace}/${e.name}`, status }]) : null;
    case "deployment":
      return reason === "faulty_deployment" ? explainFaultyDeployment(s, e) : null;
    case "error_rate":
      return explainMonitor("service_error_rate", [{ group: e.name, status }]);
    case "anomaly":
      return explainAnomaly({ service: e.name, signal: reason, change_pct: s.change_pct ?? 0 });
    case "synthetic":
      if (reason === "certificate_expiry") return { title: "Certificate about to expire", severity: s.severity === "critical" ? "bad" : "warn",
        evidence: s.title || reason,
        meaning: "The certificate this check sees will stop being valid soon. After that, browsers and clients refuse the connection and the check fails.",
        causes: ["Renewal was never scheduled or the renewal job is failing.", "The renewed certificate was issued but not installed where this check connects.", "A different certificate is served here than the one that was renewed."],
        steps: [{ text: "Open the check's history to see the certificate it receives.", go: { view: "synthetics" }, label: "Uptime Checks" },
          { text: "Renew the certificate and install it on whatever terminates TLS for this address, then confirm the check sees the new expiry." }] };
      return reason === "synthetic_down" ? explainEvent({ kind: "synthetic_down", severity: "bad", title: `${e.name} failed`, detail: s.detail }) : null;
    case "new_error": {
      const d = diagnoseError("", s.detail, s.reason ?? "");
      if (!d) return null;
      return { title: d.title, meaning: d.meaning, severity: "warn", evidence: d.evidence,
        causes: [SIDE_CAUSE[d.side] ?? "The cause is not clear from the message alone."],
        steps: [...d.steps.map((text): Step => ({ text })), { text: "Open the issue: it shows the failing line, the versions and pods affected and a sample request.", go: { view: "errors" }, label: "Error Inbox" }] };
    }
    case "container": {
      if (reason === "oom_kill_process") return explainOomProcess(s, e);
      // "waiting:CrashLoopBackOff", "init-waiting:ImagePullBackOff" or "terminated:OOMKilled"; the pod is the signal's ref.
      const at = reason.indexOf(":");
      const state = at < 0 ? "" : reason.slice(0, at), why = at < 0 ? reason : reason.slice(at + 1);
      const init = state === "init-waiting", waiting = init || state === "waiting";
      const detail = /ImagePull|InvalidImageName/.test(why) ? `${s.detail} (image pull)` : s.detail;
      const base = { severity: "warn", title: `${s.ref ?? e.name} ${why}`, detail, namespace: e.namespace, pod: s.ref ?? e.name, reason: why, object_kind: "Pod" };
      const x = explainEvent({ ...base, kind: state === "terminated" ? "terminated" : "k8s" }) ?? (waiting ? explainEvent({ ...base, kind: "k8s", reason: "BackOff" }) : null);
      return x && init ? { ...x, meaning: `An init container must finish before the pod's other containers start, so the pod stays stuck until it does. ${x.meaning}` } : x;
    }
    case "workload": {
      const own = explainWorkloadSignal(s, e);
      if (own) return own;
      return explainEvent({ kind: "k8s", severity: "warn", title: `${e.name} ${reason}`, detail: s.detail, namespace: e.namespace, reason, object_kind: "Deployment" });
    }
    case "network":
      if (reason === "connect_failing") {
        const x = explainMonitor("connect_failures", [{ group: e.name, status }]);
        return x && { ...x, evidence: `${s.title}: ${s.detail}` };
      }
      return reason === "dns_failing" ? explainDnsFailing(s, e) : null;
    case "queue": return explainQueue(s, e);
    case "database":
    {
      const own = explainDatabase(s, e);
      if (own) return own;
      const x = reason === "pg_long_transaction" ? explainMonitor("pg_long_transaction", [{ group: e.name, status }]) : null;
      return x && { ...x, evidence: s.detail || x.evidence };
    }
    case "node":
      return explainEvent({ kind: "k8s", severity: "warn", title: `${e.name} ${reason}`, detail: s.detail, namespace: e.namespace, reason, object_kind: "Node" });
    default: return null;
  }
}

export type EvidenceTarget = { entity: ObsEntity } | { view: string; filter?: object };

/** Where a signal's "Evidence" link lands: the exact issue or pod when the signal names one. */
export function evidenceTarget(s: HealthSignalLike, e: HealthEntityLike): EvidenceTarget {
  if (s.source === "new_error" && s.ref) return { view: "errors", filter: { issue: s.ref } };
  if ((s.source === "container" || s.source === "network") && s.ref && e.namespace) return { entity: { kind: "pod", namespace: e.namespace, name: s.ref } };
  return { view: s.view };
}

export interface HealthIncidentSeed { service: string; title: string; detail: string }

/** What "Create incident" and "Investigate" start from for one issue. */
export function issueSeed(issue: HealthIssueLike): HealthIncidentSeed {
  return { service: issue.entity.name, title: `${issue.entity.name}: ${issue.title}`.slice(0, 255),
    detail: issue.signals.map((s) => (s.detail ? `${s.title}: ${s.detail}` : s.title)).join("\n") };
}

/** The explanation of an issue's worst signal that has one. */
export function explainIssue(issue: HealthIssueLike): Explanation | null {
  for (const s of issue.signals) {
    const x = explainSignal(s, issue.entity);
    if (x) return x;
  }
  return null;
}

/** "1 monitor", "2 monitors": the sources name their unit in the plural. */
export const unitCount = (n: number, unit: string) => `${n.toLocaleString("en-GB")} ${n === 1 && unit.endsWith("s") ? unit.slice(0, -1) : unit}`;
const plural = unitCount;

/** What "nothing needs attention" covers, and what could not be read. */
export function coverage(sources: HealthSourceLike[]): { checked: string; unread: string[] } {
  const seen = new Set<string>();
  const parts: string[] = [];
  for (const s of sources) {
    // Two sources count the same things (services): say each unit once, with its largest count.
    if (s.status !== "ok" || seen.has(s.unit)) continue;
    seen.add(s.unit);
    const most = Math.max(...sources.filter((o) => o.status === "ok" && o.unit === s.unit).map((o) => o.checked));
    parts.push(plural(most, s.unit));
  }
  return { checked: parts.join(", "), unread: sources.filter((s) => s.status === "unavailable").map((s) => s.label) };
}

export interface HealthFilter { severity: string; kind: string; text: string }

export function filterIssues<T extends HealthIssueLike>(issues: T[], f: HealthFilter): T[] {
  const needle = f.text.trim().toLowerCase();
  return issues.filter((i) => (!f.severity || i.severity === f.severity) && (!f.kind || i.entity.kind === f.kind)
    && (!needle || [i.entity.name, i.entity.namespace ?? "", i.title, ...i.signals.map((s) => `${s.title} ${s.detail}`)].some((v) => v.toLowerCase().includes(needle))));
}

/** "12 min", "3 h", "2 d": how long ago, for "since". */
export function sinceText(iso: string | undefined, now: number): string {
  if (!iso) return "";
  const seconds = Math.max(0, (now - Date.parse(iso)) / 1000);
  if (!Number.isFinite(seconds)) return "";
  if (seconds < 90) return "just now";
  if (seconds < 5400) return `${Math.round(seconds / 60)} min ago`;
  if (seconds < 172800) return `${Math.round(seconds / 3600)} h ago`;
  return `${Math.round(seconds / 86400)} d ago`;
}

/** The one line under the page title. */
export function headline(counts: { critical: number; warning: number; info: number }): string {
  const parts = [counts.critical ? `${counts.critical} critical` : "", counts.warning ? `${counts.warning} warning${counts.warning === 1 ? "" : "s"}` : ""].filter(Boolean);
  if (!parts.length) return "Nothing needs attention";
  return `${parts.join(" and ")} need${counts.critical + counts.warning === 1 ? "s" : ""} attention`;
}

/**
 * How far a Home answer still being read is (0-100), from its parts; null
 * for a whole answer. A part done is read or given up on.
 */
export function readingPercent(answer: { pending?: boolean; progress?: { done: number; total: number } }): number | null {
  if (!answer.pending) return null;
  const done = answer.progress?.done ?? 0;
  const total = answer.progress?.total ?? 0;
  if (total <= 0) return 0;
  return Math.max(0, Math.min(99, Math.round((done / total) * 100)));
}

