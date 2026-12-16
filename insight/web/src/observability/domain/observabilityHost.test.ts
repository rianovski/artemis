import assert from "node:assert/strict";
import { poolApmLine, hostFindings, type HostLike } from "./observabilityHost.ts";

const healthy: HostLike = { cores: 4, cpu_pct: 8, iowait_pct: 0.6, steal_pct: 0, cpu_pressure_pct: 3, load15: 0.3, memory_total_bytes: 16e9, memory_used_bytes: 8e9, swap_used_bytes: null,
  oom_kills: 0, retrans_pct: 0, files_open: 4000, files_max: null,
  filesystems: [{ mountpoint: "/", used_pct: 11.7, inodes_used_pct: 2, days_to_full: null, read_only: false }],
  interfaces: [{ device: "ens5", rx_errors_per_sec: 0, tx_errors_per_sec: 0, rx_drops_per_sec: 0, tx_drops_per_sec: 0 }], disks: [{ device: "nvme0n1", busy_pct: 3 }] };
assert.deepEqual(hostFindings(healthy), [], "a healthy host has nothing to say");

// The live daicast node: 41 OOM kills in an hour and CPU pressure.
const live = hostFindings({ ...healthy, oom_kills: 41, cpu_pressure_pct: 14.8 });
assert.equal(live.length, 1);
assert.equal(live[0].title, "Processes killed for memory");
assert.match(live[0].evidence, /41 processes/);

const sick = hostFindings({ ...healthy, cpu_pressure_pct: 60, steal_pct: 9, iowait_pct: 15, retrans_pct: 6,
  filesystems: [{ mountpoint: "/", used_pct: 96, inodes_used_pct: 90, days_to_full: 0.2, read_only: false }, { mountpoint: "/data", used_pct: 40, inodes_used_pct: 1, days_to_full: 3, read_only: true }],
  interfaces: [{ device: "ens5", rx_errors_per_sec: 0.5, tx_errors_per_sec: 0, rx_drops_per_sec: 4, tx_drops_per_sec: 0 }] });
assert.equal(sick[0].severity, "bad", "worst first");
assert.ok(sick.some((f) => f.title === "/ 96% full" && /5 hours/.test(f.evidence)), "a disk filling within a day says hours");
assert.ok(sick.some((f) => f.title === "/data fills in 3 days"), "a volume filling within a week is named");
assert.ok(sick.some((f) => f.title === "/data is read-only"));
assert.ok(sick.some((f) => /inodes/.test(f.title)));
assert.ok(sick.some((f) => f.title === "TCP retransmits" && f.severity === "bad"));
assert.ok(sick.some((f) => f.title === "Errors on ens5") && sick.some((f) => f.title === "Packets dropped on ens5"));
const psi = (over: Partial<HostLike>) => hostFindings({ ...healthy, ...over });
assert.deepEqual(psi({ memory_pressure_pct: 9.9, io_pressure_pct: 19.9, conntrack_pct: 74 }), [], "under every warning level");
assert.deepEqual(psi({}), [], "older payloads without the new fields");
const memPsi = psi({ memory_pressure_pct: 12 })[0], memPsiBad = psi({ memory_pressure_pct: 25 })[0];
assert.deepEqual([memPsi.title, memPsi.severity, memPsiBad.severity, memPsi.tab], ["Tasks waiting for memory", "warn", "bad", "pods"]);
const ioPsi = psi({ io_pressure_pct: 20 })[0], ioPsiBad = psi({ io_pressure_pct: 50 })[0];
assert.deepEqual([ioPsi.title, ioPsi.severity, ioPsiBad.severity, ioPsi.tab], ["Tasks waiting for disk", "warn", "bad", "storage"]);
const ct = psi({ conntrack_pct: 75 })[0], ctBad = psi({ conntrack_pct: 90 })[0];
assert.deepEqual([ct.title, ct.severity, ctBad.severity, ct.tab], ["Connection tracking table filling", "warn", "bad", "network"]);
assert.match(ctBad.evidence, /drops new connections/);
assert.ok(sick.every((f) => f.tab), "every finding points at the tab that shows its evidence");
console.log("Observability host test: PASS");

// Phase 18: a Windows Server with a stopped pool and service, a VM whose container was killed.
const iis = psi({ iis: { pools: [{ app: "DefaultAppPool", state: "Running", failures: 0 }, { app: "api", state: "Stopped", failures: 5 }, { app: "jobs", state: "Running", failures: 2 }] },
  services: [{ name: "w3svc", state: "running" }, { name: "was", state: "stopped" }] });
assert.deepEqual(iis.map((f) => [f.severity, f.tab, f.title]), [
  ["bad", "iis", "Application pool api is stopped"],
  ["bad", "services", "1 watched service not running"],
  ["warn", "iis", "Worker process of jobs failing"],
]);
assert.match(iis[1]!.evidence, /was is stopped/);
const docker = psi({ containers: [{ name: "nginx", oom_kills: 0 }, { name: "worker", oom_kills: 3 }] });
assert.deepEqual(docker.map((f) => [f.tab, f.title]), [["containers", "Container worker killed for memory"]]);

{ // a VM or Windows Server gets advice without pods or the kubelet
  const vm = hostFindings({ ...healthy, cpu_pct: 90, swap_used_bytes: 2 ** 28, filesystems: [{ mountpoint: "C:", used_pct: 91, inodes_used_pct: null, days_to_full: 9, read_only: false }] }, false);
  const text = JSON.stringify(vm);
  assert.ok(vm.length >= 3);
  assert.ok(!/pod|kubelet/i.test(text), text);
  assert.ok(/pod|kubelet/i.test(JSON.stringify(hostFindings({ ...healthy, cpu_pct: 90 }))), "a Kubernetes node keeps its advice");
}

assert.equal(poolApmLine("TelephonyApi"), '& "C:\\ProgramData\\Artemis\\bin\\artemis-sensor.exe" host-apm enable --pool "TelephonyApi" --recycle');
