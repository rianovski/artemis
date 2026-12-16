import assert from "node:assert/strict";
import { dnsFailing, explainExit, explainWaiting, podFindings, type PodContainerLike } from "./observabilityPod.ts";

const base: PodContainerLike = { name: "app", state: "running", reason: "", ready: true, restarts: 0, last_reason: "", last_exit_code: null,
  cpu_request_cores: 0.1, cpu_limit_cores: 0.5, memory_request_bytes: 1e8, memory_limit_bytes: 256 * 1048576, cpu_cores: 0.05, cpu_peak_cores: 0.08,
  memory_bytes: 1e8, memory_peak_bytes: 1.2e8, throttled_pct: null };

assert.match(explainExit(137), /SIGKILL/);
assert.match(explainExit(137, "OOMKilled"), /memory/);
assert.match(explainExit(143), /SIGTERM/);
assert.match(explainExit(42), /code 42/);
assert.equal(explainExit(null), "");
assert.ok(explainWaiting("CrashLoopBackOff")?.steps.length);
assert.equal(explainWaiting("Whatever"), null);

// A healthy container has nothing to say.
assert.deepEqual(podFindings([base]), []);

// OOM comes first, with the limit and a bigger one to set.
const oom = podFindings([{ ...base, restarts: 4, last_reason: "OOMKilled", last_exit_code: 137, memory_peak_bytes: 250 * 1048576 }, { ...base, name: "side", throttled_pct: 60 }]);
assert.equal(oom[0].title, "Out of memory (OOMKilled)");
assert.match(oom[0].evidence, /256 MiB/);
assert.ok(oom.some((f) => f.container === "side" && f.severity === "bad" && /throttled 60%/.test(f.title)));

// Crash looping is bad; creating is only information.
assert.equal(podFindings([{ ...base, state: "waiting", reason: "CrashLoopBackOff" }])[0].severity, "bad");
assert.equal(podFindings([{ ...base, state: "waiting", reason: "ContainerCreating" }])[0].severity, "info");

// Missing limits and idle requests are pointed out.
const loose = podFindings([{ ...base, memory_limit_bytes: null, cpu_request_cores: 1, cpu_peak_cores: 0.01 }]);
assert.ok(loose.some((f) => f.title === "No memory limit"));
assert.ok(loose.some((f) => f.title === "CPU request far above use"));

// A pod that is not ready, with nothing worse, says so.
assert.equal(podFindings([base], false)[0].title, "Pod not ready");

// A process killed for memory in a container that kept running is reported; one that was itself OOMKilled is not reported twice.
const killed = podFindings([{ ...base, oom_kills: 2 }]);
assert.equal(killed.length, 1);
assert.equal(killed[0].severity, "warn");
assert.equal(killed[0].title, "2 processes killed for memory");
assert.match(killed[0].evidence, /container kept running, so restarts do not show it/);
assert.equal(podFindings([{ ...base, oom_kills: 1 }])[0].title, "1 process killed for memory");
assert.deepEqual(podFindings([{ ...base, oom_kills: 0 }]), []);
assert.deepEqual(podFindings([{ ...base, oom_kills: null }]), []);
assert.equal(podFindings([{ ...base, oom_kills: 3, restarts: 1, last_reason: "OOMKilled", last_exit_code: 137 }]).filter((f) => /killed for memory/.test(f.title)).length, 0);

// DNS: failures or unanswered queries from 5% of the queries, at 0.2 a second or more.
assert.deepEqual(podFindings([base], true, { requests_per_sec: 5, error_pct: 1, timeouts_per_sec: 0 }), []);
assert.deepEqual(podFindings([base], true, { requests_per_sec: 0.1, error_pct: 100, timeouts_per_sec: 0 }), [], "too quiet to judge");
assert.deepEqual(podFindings([base], true, { requests_per_sec: 20, error_pct: 0, nxdomain_pct: 90, timeouts_per_sec: 0 }), [], "NXDOMAIN alone is not a failure");
const servfail = podFindings([base], true, { requests_per_sec: 5, error_pct: 12, timeouts_per_sec: 0 });
assert.equal(servfail[0].title, "DNS lookups failing");
assert.match(servfail[0].evidence, /12\.0% of its queries got a resolver failure/);
const silent = podFindings([base], true, { requests_per_sec: 1, error_pct: 0, timeouts_per_sec: 0.5 });
assert.equal(silent[0].title, "DNS queries unanswered");
assert.deepEqual(dnsFailing({ requests_per_sec: null, error_pct: null, timeouts_per_sec: 1 }), { failing: true, errorPct: 0, timeoutPct: 100 });
assert.equal(dnsFailing({ requests_per_sec: 4.5, error_pct: 4.9, timeouts_per_sec: 0 }).failing, false);

console.log("Observability pod findings: PASS");
