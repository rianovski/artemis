// Observability phase 13.7: what a host's numbers mean. Deterministic: the
// same numbers always give the same findings, each naming the evidence.

export interface HostLike {
  cores: number | null; cpu_pct: number | null; iowait_pct: number | null; steal_pct: number | null; cpu_pressure_pct: number | null;
  memory_pressure_pct?: number | null; io_pressure_pct?: number | null; conntrack_pct?: number | null;
  load15: number | null; memory_total_bytes: number | null; memory_used_bytes: number | null; swap_used_bytes: number | null;
  oom_kills: number | null; retrans_pct: number | null; files_open: number | null; files_max: number | null;
  filesystems: Array<{ mountpoint: string; used_pct: number | null; inodes_used_pct: number | null; days_to_full: number | null; read_only: boolean }>;
  interfaces: Array<{ device: string; rx_errors_per_sec: number | null; tx_errors_per_sec: number | null; rx_drops_per_sec: number | null; tx_drops_per_sec: number | null }>;
  disks: Array<{ device: string; busy_pct: number | null }>;
  // Phase 18: Windows Servers (services, IIS) and Docker on VMs.
  services?: Array<{ name: string; state: string }>;
  iis?: { pools: Array<{ app: string; state: string; failures: number | null }> } | null;
  containers?: Array<{ name: string; oom_kills: number | null }>;
}

export interface HostFinding { severity: "bad" | "warn" | "info"; title: string; evidence: string; steps: string[]; tab?: HostTab }

export type HostTab = "overview" | "metrics" | "storage" | "network" | "processes" | "pods" | "iis" | "services" | "containers";

const r1 = (v: number) => (v >= 10 ? Math.round(v).toString() : v.toFixed(1));

/** Everything worth a look on a host, worst first. */
/** A disk full within this many days is flagged; the Hosts list draws the same line. */
export const FULL_SOON_DAYS = 14;

export function hostFindings(h: HostLike, kube = true, windows = false): HostFinding[] {
  const out: HostFinding[] = [];
  // A VM or Windows Server has no pods or kubelet: its advice names processes and services instead.
  const work = kube ? "pods" : "processes";
  if (h.oom_kills && h.oom_kills > 0) out.push({ severity: "bad", tab: "pods", title: "Processes killed for memory",
    evidence: `The kernel killed ${h.oom_kills} process${h.oom_kills > 1 ? "es" : ""} for memory in this range (node_vmstat_oom_kill). Most often a container hitting its own memory limit; sometimes the node itself running out.`,
    steps: kube ? ["Open the pods on this host and look for OOMKilled restarts.", "Raise the limit of the container that is killed, or find its leak with a heap profile.", "If no container shows OOMKilled, the node ran out: requests are set below real use."]
      : ["Look in the system log (journalctl -k) for which process the kernel killed.", "Find its leak, or add memory to the machine."] });
  const memPct = h.memory_total_bytes && h.memory_used_bytes !== null ? (100 * h.memory_used_bytes) / h.memory_total_bytes : null;
  if (memPct !== null && memPct >= 90) out.push({ severity: memPct >= 95 ? "bad" : "warn", tab: "pods", title: "Memory almost full",
    evidence: `${r1(memPct)}% of memory is in use (not counting reclaimable cache). ${kube ? "Above about 95% the kubelet evicts pods and the kernel kills processes." : "Near 100% the system starts paging to disk and processes fail to allocate."}`,
    steps: kube ? ["Find the largest pods on this host.", "Compare their memory requests with real use: pods using far more than they request overcommit the node."] : ["Find the processes using the most memory.", "Restart a process that keeps growing (a leak), or add memory to the machine."] });
  if (h.swap_used_bytes && h.swap_used_bytes > 64 * 1048576) out.push({ severity: "warn", tab: "metrics", title: windows ? "Paging to disk" : "Swapping",
    evidence: `${Math.round(h.swap_used_bytes / 1048576)} MiB of ${windows ? "the page file" : "swap"} is in use: memory pages went to disk, which makes everything that touches them slow.`, steps: [kube ? "Lower memory use on the host or move pods off it." : "Lower memory use on the machine or add memory."] });
  if (h.cpu_pct !== null && h.cpu_pct >= 85) out.push({ severity: h.cpu_pct >= 95 ? "bad" : "warn", tab: "processes", title: "CPU saturated",
    evidence: `CPU is ${r1(h.cpu_pct)}% busy.`, steps: kube ? ["Find the busiest processes and pods.", "Check whether a single pod without a CPU limit takes most of it."] : ["Find the busiest processes.", "If the load is expected, add CPUs or spread the work across machines."] });
  if (h.cpu_pressure_pct !== null && h.cpu_pressure_pct >= 20) out.push({ severity: h.cpu_pressure_pct >= 50 ? "bad" : "warn", tab: "processes", title: "Tasks waiting for CPU",
    evidence: `Runnable tasks waited for a CPU ${r1(h.cpu_pressure_pct)}% of the time (pressure stall information). Requests on this host take longer than their code needs.`,
    steps: ["Find the busiest processes.", kube ? "Spread the workloads: more replicas on other nodes, or a bigger node." : "Spread the work across machines, or add CPUs."] });
  const memPsi = h.memory_pressure_pct ?? null, ioPsi = h.io_pressure_pct ?? null, conntrack = h.conntrack_pct ?? null;
  if (memPsi !== null && memPsi >= 10) out.push({ severity: memPsi >= 25 ? "bad" : "warn", tab: "pods", title: "Tasks waiting for memory",
    evidence: `Tasks stalled waiting for memory ${r1(memPsi)}% of the time (pressure stall information). The kernel is reclaiming pages or swapping, which slows every request on this host before anything is killed.`,
    steps: kube ? ["Find the largest pods on this host.", "Compare their memory requests with real use, or move pods to a bigger node."] : ["Find the processes using the most memory.", "Add memory, or move a process to another machine."] });
  if (ioPsi !== null && ioPsi >= 20) out.push({ severity: ioPsi >= 50 ? "bad" : "warn", tab: "storage", title: "Tasks waiting for disk",
    evidence: `Tasks stalled waiting for disk I/O ${r1(ioPsi)}% of the time (pressure stall information). Reads and writes queue behind a slow or busy disk.`,
    steps: ["Check which disk is busy.", kube ? "Look for a pod writing heavily, or use a faster volume class." : "Look for a process writing heavily, or move it to a faster disk."] });
  if (conntrack !== null && conntrack >= 75) out.push({ severity: conntrack >= 90 ? "bad" : "warn", tab: "network", title: "Connection tracking table filling",
    evidence: `${r1(conntrack)}% of the kernel's connection tracking table is in use. When it is full the kernel drops new connections.`,
    steps: [`Find the ${work} that open the most connections (often a client without connection reuse).`, "Raise the host's connection tracking limit if the load is expected."] });
  if (h.load15 !== null && h.cores && h.load15 > h.cores * 1.5) out.push({ severity: "warn", tab: "processes", title: "Load above the core count",
    evidence: `The 15-minute load is ${h.load15.toFixed(2)} on ${h.cores} cores: more work is queued than the CPUs (or disks) serve.`, steps: ["Check CPU and I/O wait together: high load with low CPU is a disk or network wait."] });
  if (h.iowait_pct !== null && h.iowait_pct >= 10) out.push({ severity: "warn", tab: "storage", title: "CPUs waiting for disk",
    evidence: `${r1(h.iowait_pct)}% of CPU time is I/O wait: processes are blocked on the disk.`, steps: ["Check which disk is busy.", kube ? "Look for a pod writing heavily (logs, a database without its own volume)." : "Look for a process writing heavily (logs, a database on the system disk)."] });
  if (h.steal_pct !== null && h.steal_pct >= 5) out.push({ severity: "warn", tab: "metrics", title: "CPU taken by the hypervisor",
    evidence: `${r1(h.steal_pct)}% of CPU time was stolen by other machines on the same physical host (or a burstable instance out of CPU credits).`, steps: ["For burstable instance types, check the CPU credit balance in the cloud console.", "Move to a non-burstable or larger instance type."] });
  for (const f of h.filesystems) {
    if (f.read_only) out.push({ severity: "bad", tab: "storage", title: `${f.mountpoint} is read-only`, evidence: "The filesystem is mounted read-only, usually remounted that way by the kernel after a disk error.", steps: ["Check the machine's kernel log for I/O errors.", "Drain the node and replace the disk or the machine."] });
    if (f.used_pct !== null && f.used_pct >= 85) out.push({ severity: f.used_pct >= 95 ? "bad" : "warn", tab: "storage", title: `${f.mountpoint} ${Math.round(f.used_pct)}% full`,
      evidence: `${f.mountpoint} is ${r1(f.used_pct)}% used${f.days_to_full !== null ? `, full in about ${f.days_to_full < 1 ? `${Math.max(1, Math.round(f.days_to_full * 24))} hours` : `${Math.round(f.days_to_full)} days`} at the last 6 hours' rate` : ""}. ${kube ? "Above 85% the kubelet starts removing images, above 90% it evicts pods." : "When it is full, writes fail: logs stop, databases and services crash."}`,
      steps: kube ? ["Clean up unused images and old logs.", "Expand the disk."] : [h.containers?.length ? "Clean up old logs and unused Docker images (docker system prune)." : "Clean up old logs and temporary files.", "Expand the disk."] });
    else if (f.days_to_full !== null && f.days_to_full < FULL_SOON_DAYS) out.push({ severity: "warn", tab: "storage", title: `${f.mountpoint} fills in ${Math.max(1, Math.round(f.days_to_full))} day${Math.round(f.days_to_full) === 1 ? "" : "s"}`,
      evidence: `At the last 6 hours' rate ${f.mountpoint} runs out of space in about ${r1(f.days_to_full)} days.`, steps: [kube ? "Find what grows: logs, images, data in emptyDir volumes." : "Find what grows: logs, temporary files, database files."] });
    if (f.inodes_used_pct !== null && f.inodes_used_pct >= 85) out.push({ severity: "warn", tab: "storage", title: `${f.mountpoint} running out of inodes`,
      evidence: `${r1(f.inodes_used_pct)}% of inodes are used: no new files can be created when they run out, even with free space.`, steps: ["Look for directories with millions of small files (caches, sessions)."] });
  }
  for (const d of h.disks) if (d.busy_pct !== null && d.busy_pct >= 80) out.push({ severity: d.busy_pct >= 95 ? "bad" : "warn", tab: "storage", title: `Disk ${d.device} saturated`,
    evidence: `${d.device} is busy ${r1(d.busy_pct)}% of the time: requests queue behind it.`, steps: kube ? ["Find the pod doing the I/O.", "Use a faster volume class or spread the writes."] : ["Find the process doing the I/O.", "Move it to a faster disk or spread the writes."] });
  for (const i of h.interfaces) {
    const errs = (i.rx_errors_per_sec ?? 0) + (i.tx_errors_per_sec ?? 0), drops = (i.rx_drops_per_sec ?? 0) + (i.tx_drops_per_sec ?? 0);
    if (errs > 0.01) out.push({ severity: "warn", tab: "network", title: `Errors on ${i.device}`, evidence: `${errs.toFixed(2)} errors per second on ${i.device}: damaged frames or a driver problem.`, steps: ["Check the interface's driver and the machine's network health in the cloud console."] });
    if (drops > 1) out.push({ severity: "warn", tab: "network", title: `Packets dropped on ${i.device}`, evidence: `${drops.toFixed(1)} packets dropped per second on ${i.device}: buffers overflow or traffic is filtered.`, steps: ["Check whether drops follow traffic peaks.", "Check the instance type's network limits."] });
  }
  if (h.retrans_pct !== null && h.retrans_pct >= 2) out.push({ severity: h.retrans_pct >= 5 ? "bad" : "warn", tab: "network", title: "TCP retransmits",
    evidence: `${r1(h.retrans_pct)}% of TCP segments were sent again: packets are lost on the way, which adds latency to every call.`, steps: ["Check drops and errors on the interfaces.", `Check the network between this ${kube ? "node" : "machine"} and its busiest peers.`] });
  if (h.files_open !== null && h.files_max && h.files_open / h.files_max >= 0.8) out.push({ severity: "warn", tab: "processes", title: "Open files near the limit",
    evidence: `${h.files_open} of ${h.files_max} file handles are open.`, steps: ["Find the process holding most of them (often a connection leak)."] });
  for (const p of h.iis?.pools ?? []) {
    if (p.state && p.state !== "Running") out.push({ severity: "bad", tab: "iis", title: `Application pool ${p.app} is ${p.state.toLowerCase()}`,
      evidence: `IIS reports the pool ${p.app} as ${p.state}: its sites answer 503 Service Unavailable.`,
      steps: ["Look at the Windows Event Log (source WAS) on this host for why it stopped: rapid-fail protection stops a pool whose worker crashes 5 times in 5 minutes.", "Start it again in IIS Manager once the cause is fixed."] });
    else if (p.failures && p.failures > 0) out.push({ severity: "warn", tab: "iis", title: `Worker process of ${p.app} failing`,
      evidence: `${p.failures} worker process failure${p.failures > 1 ? "s" : ""} of ${p.app} in this range.`, steps: ["Look at the Application log for the crash (source .NET Runtime or Application Error)."] });
  }
  const stopped = (h.services ?? []).filter((v) => v.state !== "running");
  if (stopped.length) out.push({ severity: "bad", tab: "services", title: `${stopped.length} watched service${stopped.length > 1 ? "s" : ""} not running`,
    evidence: stopped.map((v) => `${v.name} is ${v.state.replace("_", " ")}`).join("; ") + ".",
    steps: ["Check the System log (source Service Control Manager) for why it stopped.", "Start it again, or remove it from the agent's ARTEMIS_WINDOWS_SERVICES if it is meant to be off."] });
  for (const c of h.containers ?? []) if (c.oom_kills && c.oom_kills > 0) out.push({ severity: "bad", tab: "containers", title: `Container ${c.name} killed for memory`,
    evidence: `${c.oom_kills} memory kill${c.oom_kills > 1 ? "s" : ""} inside the Docker container ${c.name} in this range.`, steps: ["Raise the container's memory limit (mem_limit in its compose file) or find its leak."] });
  const rank = { bad: 0, warn: 1, info: 2 };
  return out.sort((a, b) => rank[a.severity] - rank[b.severity]);
}

/** The line that turns APM on for one IIS pool (agent 0.19.7+), run on the server in PowerShell as administrator. */
export function poolApmLine(pool: string): string {
  return `& "C:\\ProgramData\\Artemis\\bin\\artemis-sensor.exe" host-apm enable --pool "${pool.replace(/"/g, "")}" --recycle`;
}
