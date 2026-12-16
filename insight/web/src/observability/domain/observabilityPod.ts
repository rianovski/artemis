// Observability phase 13.1: what a pod's state means and what to do about it.
// Deterministic: the same numbers always give the same findings, and each
// finding names the evidence it came from.

export interface PodContainerLike {
  name: string;
  state: string;
  reason: string;
  ready: boolean;
  restarts: number;
  last_reason: string;
  last_exit_code: number | null;
  cpu_request_cores: number | null;
  cpu_limit_cores: number | null;
  memory_request_bytes: number | null;
  memory_limit_bytes: number | null;
  cpu_cores: number | null;
  cpu_peak_cores: number | null;
  memory_bytes: number | null;
  memory_peak_bytes: number | null;
  throttled_pct: number | null;
  /** Memory kills inside the container in the range; absent until the agent sends them. */
  oom_kills?: number | null;
}

/** A pod's DNS use over the last 5 minutes, as core-api reads it. */
export interface PodDnsLike { requests_per_sec: number | null; error_pct: number | null; nxdomain_pct?: number | null; timeouts_per_sec: number | null }

/** Share of queries (resolver failures or no answer) from which DNS counts as failing, and the rate below which it is too quiet to judge. */
export const DNS_FAILURE_PCT = 5;
export const DNS_MIN_RPS = 0.2;

/** Failing when resolver failures or unanswered queries reach 5% of the queries, at 0.2 a second or more. Unanswered queries carry no answer code, so they count beside the answered ones. */
export function dnsFailing(d: PodDnsLike): { failing: boolean; errorPct: number; timeoutPct: number } {
  const requests = d.requests_per_sec ?? 0, timeouts = d.timeouts_per_sec ?? 0, errorPct = d.error_pct ?? 0;
  const total = requests + timeouts;
  if (total < DNS_MIN_RPS) return { failing: false, errorPct, timeoutPct: 0 };
  const timeoutPct = (100 * timeouts) / total;
  return { failing: errorPct >= DNS_FAILURE_PCT || timeoutPct >= DNS_FAILURE_PCT, errorPct, timeoutPct };
}

export interface PodFinding {
  severity: "bad" | "warn" | "info";
  container: string;
  title: string;
  evidence: string;
  steps: string[];
}

const SIGNALS: Record<number, string> = { 1: "SIGHUP", 2: "SIGINT", 6: "SIGABRT", 9: "SIGKILL", 11: "SIGSEGV", 13: "SIGPIPE", 15: "SIGTERM" };

/** What an exit code says about how the process ended. */
export function explainExit(code: number | null | undefined, reason = ""): string {
  if (code === null || code === undefined) return "";
  if (reason === "OOMKilled") return "Killed by the kernel for using more memory than its limit (OOMKilled).";
  if (code === 0) return "Exited normally (0): the process finished on its own.";
  if (code === 1) return "Application error (1): the process exited with a generic failure; its last log lines say why.";
  if (code === 2) return "Misuse (2): a wrong argument or shell builtin usage, usually a bad command or flag.";
  if (code === 126) return "Not executable (126): the entrypoint exists but cannot be run (permissions or wrong architecture).";
  if (code === 127) return "Command not found (127): the entrypoint or a binary it calls is missing from the image.";
  if (code === 137) return "Killed (137 = SIGKILL): by the OOM killer, or because it did not stop within the grace period after SIGTERM.";
  if (code === 143) return "Terminated (143 = SIGTERM): asked to stop, for example by a rollout, scale-down, eviction or a failed liveness probe.";
  if (code === 139) return "Segmentation fault (139 = SIGSEGV): the process read invalid memory, a native-code or runtime bug.";
  if (code === 134) return "Aborted (134 = SIGABRT): the process aborted itself, often a failed assertion or a fatal runtime error.";
  if (code > 128 && code < 160) return `Ended by signal ${code - 128}${SIGNALS[code - 128] ? ` (${SIGNALS[code - 128]})` : ""}.`;
  return `Exited with code ${code}: a value the application chose; its logs and documentation say what it means.`;
}

const WAITING: Record<string, [string, string[]]> = {
  CrashLoopBackOff: ["The container keeps exiting and Kubernetes waits longer before each restart.", ["Read the previous run's last log lines (Logs tab).", "Check the last exit code and reason below.", "Look for a missing config, secret or dependency it needs at start."]],
  ImagePullBackOff: ["The image cannot be pulled, and Kubernetes keeps retrying.", ["Check the image name and tag exist in the registry.", "Check the pull secret and that the node can reach the registry."]],
  ErrImagePull: ["The last image pull failed.", ["Check the image name and tag exist in the registry.", "Check the pull secret and that the node can reach the registry."]],
  InvalidImageName: ["The image reference is not valid.", ["Fix the image field in the workload's spec."]],
  CreateContainerConfigError: ["The container's configuration cannot be built, usually a missing ConfigMap or Secret key.", ["Check every ConfigMap and Secret the spec references exists in the namespace, with the keys it names."]],
  CreateContainerError: ["The runtime could not create the container.", ["Read the pod's events (Events tab) for the runtime's message."]],
  ContainerCreating: ["The container is being created: pulling the image or mounting volumes.", ["If this lasts, check the events for volume mount or image pull problems."]],
  PodInitializing: ["Init containers are still running.", ["Check the init containers' logs if this lasts."]],
};

/** What a waiting reason means and what to check. */
export function explainWaiting(reason: string): { meaning: string; steps: string[] } | null {
  const hit = WAITING[reason];
  return hit ? { meaning: hit[0], steps: hit[1] } : null;
}

const pctOf = (part: number | null, whole: number | null) => (part === null || whole === null || whole <= 0 ? null : (part / whole) * 100);
const mib = (b: number) => `${Math.round(b / 1048576)} MiB`;
// Matches the panel's figures: below 10m one decimal, so advice and stat agree (1.5m, not 2m).
const cores = (c: number) => {
  if (c >= 1) return `${c.toFixed(2)} cores`;
  const m = c * 1000;
  return `${m > 0 && m < 10 ? Math.round(m * 10) / 10 : Math.round(m)}m`;
};
const order = { bad: 0, warn: 1, info: 2 };

/** Every finding for a pod's containers, worst first. */
export function podFindings(containers: PodContainerLike[], podReady = true, dns?: PodDnsLike | null): PodFinding[] {
  const out: PodFinding[] = [];
  for (const c of containers) {
    const waiting = c.state === "waiting" ? explainWaiting(c.reason) : null;
    if (c.state === "waiting" && c.reason) {
      out.push({ severity: c.reason === "ContainerCreating" || c.reason === "PodInitializing" ? "info" : "bad", container: c.name, title: `Waiting: ${c.reason}`,
        evidence: waiting?.meaning ?? `The container is waiting (${c.reason}).`, steps: waiting?.steps ?? ["Read the pod's events (Events tab)."] });
    }
    if (c.state === "terminated" && c.reason && c.reason !== "Completed") {
      out.push({ severity: "bad", container: c.name, title: `Terminated: ${c.reason}`, evidence: explainExit(c.last_exit_code, c.reason) || `The container stopped (${c.reason}).`, steps: ["Read its last log lines (Logs tab)."] });
    }
    const oom = c.last_reason === "OOMKilled";
    if (oom) {
      const peak = c.memory_peak_bytes, limit = c.memory_limit_bytes;
      out.push({ severity: "bad", container: c.name, title: "Out of memory (OOMKilled)",
        evidence: `The last run was killed for exceeding its memory limit${limit ? ` of ${mib(limit)}` : ""}${peak ? `; the highest working set seen in this range is ${mib(peak)}` : ""}.`,
        steps: ["Compare memory use with the limit on the Metrics tab: a steady climb is a leak, a sudden jump is a large request or batch.",
          limit ? `If the usage is legitimate, raise the memory limit above ${mib(Math.max(limit * 1.5, peak ?? 0))}.` : "Set a memory request and limit that fit its real use.",
          "For a JVM or Node.js process, make its heap limit smaller than the container limit."] });
    } else if (c.restarts > 0 && c.last_reason) {
      out.push({ severity: c.last_reason === "Completed" ? "info" : "warn", container: c.name, title: `Restarted ${c.restarts}× (last: ${c.last_reason}${c.last_exit_code !== null ? `, exit ${c.last_exit_code}` : ""})`,
        evidence: explainExit(c.last_exit_code, c.last_reason), steps: ["Open the logs around the last restart time (Logs tab).", "Check the Events tab for probe failures or evictions."] });
    }
    // A process killed while the container lives on leaves no OOMKilled reason and no restart.
    if (!oom && c.reason !== "OOMKilled" && c.oom_kills != null && c.oom_kills > 0) {
      const n = Math.round(c.oom_kills);
      out.push({ severity: "warn", container: c.name, title: `${n} process${n === 1 ? "" : "es"} killed for memory`,
        evidence: "A process in this container was killed for memory; the container kept running, so restarts do not show it.",
        steps: ["Compare memory use with the limit on the Metrics tab.", "Find the large process: worker and child processes (nginx, php-fpm, gunicorn) and a JVM's native memory count toward the limit.", "Raise the memory limit, or lower the worker count so the total fits under it."] });
    }
    const memPct = pctOf(c.memory_peak_bytes ?? c.memory_bytes, c.memory_limit_bytes);
    if (!oom && memPct !== null && memPct >= 90) {
      out.push({ severity: "warn", container: c.name, title: `Memory at ${Math.round(memPct)}% of its limit`, evidence: `Peak ${mib(c.memory_peak_bytes ?? c.memory_bytes ?? 0)} of ${mib(c.memory_limit_bytes ?? 0)}: close to being OOMKilled.`,
        steps: ["Raise the memory limit, or find what holds memory (the Profiling view shows allocations where the app sends them)."] });
    }
    if (c.throttled_pct !== null && c.throttled_pct >= 25) {
      out.push({ severity: c.throttled_pct >= 50 ? "bad" : "warn", container: c.name, title: `CPU throttled ${Math.round(c.throttled_pct)}% of the time`,
        evidence: `The container reached its CPU limit${c.cpu_limit_cores ? ` of ${cores(c.cpu_limit_cores)}` : ""} in ${Math.round(c.throttled_pct)}% of scheduling periods, so requests wait for CPU and latency rises.`,
        steps: ["Raise or remove the CPU limit (keep a request).", "Check the service's p95 latency for the same time on its page."] });
    }
    if (c.memory_limit_bytes === null) {
      out.push({ severity: "info", container: c.name, title: "No memory limit", evidence: "Without a limit the container can use all of the node's memory and push other pods out.", steps: ["Set a memory limit near its peak plus headroom."] });
    }
    if (c.cpu_request_cores === null) {
      out.push({ severity: "info", container: c.name, title: "No CPU request", evidence: "The scheduler places it as if it needed no CPU, so it gets the least under contention (BestEffort or Burstable).", steps: [`Set a CPU request near its typical use${c.cpu_cores ? ` (now ${cores(c.cpu_cores)})` : ""}.`] });
    } else if (c.cpu_peak_cores !== null && c.cpu_request_cores >= 0.1 && c.cpu_peak_cores < c.cpu_request_cores * 0.1) {
      out.push({ severity: "info", container: c.name, title: "CPU request far above use", evidence: `Requests ${cores(c.cpu_request_cores)} but peaked at ${cores(c.cpu_peak_cores)} in this range: reserved capacity no one uses.`, steps: [`Lower the CPU request towards ${cores(Math.max(c.cpu_peak_cores * 2, 0.01))}.`] });
    }
  }
  if (dns) {
    const d = dnsFailing(dns);
    if (d.failing) {
      const parts = [d.errorPct >= DNS_FAILURE_PCT ? `${d.errorPct.toFixed(1)}% of its queries got a resolver failure (SERVFAIL, REFUSED, FORMERR or NOTIMP)` : "", d.timeoutPct >= DNS_FAILURE_PCT ? `${d.timeoutPct.toFixed(1)}% got no answer within 5 seconds` : ""].filter(Boolean);
      out.push({ severity: "warn", container: "", title: d.timeoutPct >= DNS_FAILURE_PCT && d.errorPct < DNS_FAILURE_PCT ? "DNS queries unanswered" : "DNS lookups failing",
        evidence: `${parts.join(" and ")}, at ${((dns.requests_per_sec ?? 0) + (dns.timeouts_per_sec ?? 0)).toFixed(2)} queries a second over the last 5 minutes. Connections to anything it reaches by name can fail or start slowly.`,
        steps: ["Failures point at the cluster DNS (overloaded or restarting); unanswered queries point at the upstream resolver or a blocked path.", "Check the Network tab and the Network › DNS view for the other pods.", "Lower ndots for the pod, or use fully qualified names, so each lookup sends fewer queries."] });
    }
  }
  if (!podReady && !out.some((f) => f.severity === "bad")) {
    out.push({ severity: "warn", container: "", title: "Pod not ready", evidence: "At least one container fails its readiness check, so the pod gets no traffic from its Service.", steps: ["Check the Events tab for readiness probe failures.", "Check the container's logs at start."] });
  }
  return out.sort((a, b) => order[a.severity] - order[b.severity]);
}
