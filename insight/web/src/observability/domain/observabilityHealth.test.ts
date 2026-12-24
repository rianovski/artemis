import assert from "node:assert/strict";
import { coverage, evidenceTarget, explainIssue, explainSignal, filterIssues, headline, healthEntity, issueSeed, readingPercent, sinceText } from "./observabilityHealth.ts";

const signal = (over: object) => ({ source: "monitor", severity: "critical", title: "t", detail: "d", view: "monitors", ...over });

{ // opens what an issue names
  assert.deepEqual(healthEntity({ kind: "service", name: "orders" }), { kind: "service", name: "orders" });
  assert.deepEqual(healthEntity({ kind: "workload", namespace: "shop", name: "api" }), { kind: "workload", namespace: "shop", name: "api" });
  assert.deepEqual(healthEntity({ kind: "volume", namespace: "db", name: "data" }), { kind: "namespace", name: "db" });
  assert.equal(healthEntity({ kind: "check", name: "site" }), null);
}

{ // explains signals with the rules the other pages use
  const service = { kind: "service", name: "orders" };
  assert.equal(explainSignal(signal({ reason: "host_disk", source: "host" }), { kind: "node", name: "n1" })?.title, "Host disk filling");
  assert.equal(explainSignal(signal({ source: "anomaly", reason: "errors", change_pct: 300 }), service)?.title, "Error rate up");
  assert.equal(explainSignal(signal({ source: "error_rate", reason: "error_rate" }), service)?.title, "Service failing requests");
  assert.equal(explainSignal(signal({ source: "slo", reason: "slo_burn" }), service)?.title, "Error budget burning fast");
  const oom = explainSignal(signal({ source: "container", reason: "terminated:OOMKilled", ref: "api-1" }), { kind: "workload", namespace: "shop", name: "api" });
  assert.equal(oom?.severity, "bad");
  assert.deepEqual(oom?.steps[0].go, { entity: { kind: "pod", namespace: "shop", name: "api-1" } });
  assert.notEqual(explainSignal(signal({ source: "container", reason: "waiting:CrashLoopBackOff", ref: "api-1" }), { kind: "workload", namespace: "shop", name: "api" }), null);
  assert.equal(explainSignal(signal({ source: "new_error" }), service), null);
}

{ // takes an issue's explanation from its first signal that has one
  const issue = { id: "x", severity: "critical", entity: { kind: "service", name: "orders" }, title: "t", sources: [],
    signals: [signal({ source: "new_error" }), signal({ source: "slo", reason: "slo_burn" })] };
  assert.equal(explainIssue(issue)?.title, "Error budget burning fast");
}

{ // says what was checked once per unit and names what was not read
  const got = coverage([
    { key: "services", label: "Service error rate", status: "ok", checked: 14, unit: "services", found: 0 },
    { key: "slo", label: "SLO burn", status: "ok", checked: 9, unit: "services", found: 0 },
    { key: "workloads", label: "Pods and deployments", status: "ok", checked: 1, unit: "pods", found: 0 },
    { key: "hosts", label: "Hosts", status: "unavailable", checked: 0, unit: "hosts", found: 0 },
    { key: "synthetics", label: "Synthetic checks", status: "none", checked: 0, unit: "checks", found: 0 },
  ]);
  assert.equal(got.checked, "14 services, 1 pod");
  assert.deepEqual(got.unread, ["Hosts"]);
}

{ // filters by severity, kind and text
  const issues = [
    { id: "a", severity: "critical", entity: { kind: "service", name: "orders" }, title: "Error rate 9%", sources: [], signals: [signal({ detail: "timeout" })] },
    { id: "b", severity: "warning", entity: { kind: "node", name: "n1" }, title: "Disk", sources: [], signals: [] },
  ];
  assert.deepEqual(filterIssues(issues, { severity: "warning", kind: "", text: "" }).map((i) => i.id), ["b"]);
  assert.deepEqual(filterIssues(issues, { severity: "", kind: "service", text: "" }).map((i) => i.id), ["a"]);
  assert.deepEqual(filterIssues(issues, { severity: "", kind: "", text: "TIMEOUT" }).map((i) => i.id), ["a"]);
}

{ // words the headline and the age
  assert.equal(headline({ critical: 0, warning: 0, info: 2 }), "Nothing needs attention");
  assert.equal(headline({ critical: 1, warning: 0, info: 0 }), "1 critical needs attention");
  assert.equal(headline({ critical: 2, warning: 3, info: 0 }), "2 critical and 3 warnings need attention");
  const now = Date.parse("2026-11-10T09:00:00Z");
  assert.equal(sinceText("2026-11-10T08:40:00Z", now), "20 min ago");
  assert.equal(sinceText("2026-11-10T03:00:00Z", now), "6 h ago");
  assert.equal(sinceText(undefined, now), "");
}

{ // evidence lands on the exact issue or pod
  const service = { kind: "service", name: "orders" };
  const workload = { kind: "workload", namespace: "shop", name: "api" };
  assert.deepEqual(evidenceTarget(signal({ source: "new_error", view: "errors", ref: "abc" }), service), { view: "errors", filter: { issue: "abc" } });
  assert.deepEqual(evidenceTarget(signal({ source: "new_error", view: "errors" }), service), { view: "errors" });
  assert.deepEqual(evidenceTarget(signal({ source: "container", view: "kubernetes", ref: "api-1" }), workload), { entity: { kind: "pod", namespace: "shop", name: "api-1" } });
  assert.deepEqual(evidenceTarget(signal({ source: "container", view: "kubernetes", ref: "api-1" }), service), { view: "kubernetes" });
  assert.deepEqual(evidenceTarget(signal({ source: "security", view: "siem", ref: "7" }), workload), { view: "siem" });
  assert.deepEqual(evidenceTarget(signal({ source: "slo", view: "slos" }), service), { view: "slos" });
}

{ // explains the signals that had no rule
  const check = { kind: "check", name: "site" };
  const workload = { kind: "workload", namespace: "shop", name: "api" };
  const volume = { kind: "volume", namespace: "db", name: "data" };
  const cert = explainSignal(signal({ source: "synthetic", severity: "warning", reason: "certificate_expiry", title: "Certificate expires in 9 days" }), check);
  assert.equal(cert?.title, "Certificate about to expire");
  assert.equal(cert?.severity, "warn");
  assert.equal(explainSignal(signal({ source: "synthetic", severity: "critical", reason: "certificate_expiry" }), check)?.severity, "bad");

  const err = explainSignal(signal({ source: "new_error", reason: "", detail: "connection refused to payments:8080 (4 times)" }), { kind: "service", name: "orders" });
  assert.equal(err?.title, "Connection refused");
  assert.ok(err?.steps.some((st) => "go" in st && st.go && "view" in st.go && st.go.view === "errors"));
  const byStatus = explainSignal(signal({ source: "new_error", reason: "504", detail: "gateway (2 times)" }), { kind: "service", name: "orders" });
  assert.equal(byStatus?.title, "Timeout");
  assert.equal(explainSignal(signal({ source: "new_error", reason: "", detail: "something odd (1 times)" }), { kind: "service", name: "orders" }), null);

  assert.equal(explainSignal(signal({ source: "workload", reason: "job_failed" }), workload)?.title, "Job failed");
  assert.equal(explainSignal(signal({ source: "workload", reason: "job_failed" }), workload)?.severity, "bad");
  assert.equal(explainSignal(signal({ source: "workload", reason: "replicas" }), workload)?.title, "Fewer replicas running than wanted");
  const pending = explainSignal(signal({ source: "workload", reason: "phase_Pending", ref: "api-1" }), workload);
  assert.equal(pending?.title, "Pod is waiting to start");
  assert.deepEqual(pending?.steps[0].go, { entity: { kind: "pod", namespace: "shop", name: "api-1" } });
  assert.equal(explainSignal(signal({ source: "workload", reason: "phase_Failed" }), workload)?.title, "Pod ended in failure");
  assert.equal(explainSignal(signal({ source: "workload", reason: "phase_Unknown" }), workload)?.title, "Pod state is not known");
  assert.equal(explainSignal(signal({ source: "workload", reason: "phase_Succeeded" }), workload), null);

  assert.equal(explainSignal(signal({ source: "volume", reason: "pvc_Pending" }), volume)?.title, "Volume claim not bound");
  const lost = explainSignal(signal({ source: "volume", reason: "pvc_Lost" }), volume);
  assert.equal(lost?.severity, "bad");
  assert.deepEqual(lost?.steps[1].go, { entity: { kind: "namespace", name: "db" } });
  assert.equal(explainSignal(signal({ source: "volume", reason: "pvc_full" }), volume)?.title, "Volume filling");

  const app = explainSignal(signal({ source: "app", severity: "critical", reason: "web_failed_sessions", detail: "30 of 100 sessions in the last 15 minutes" }), { kind: "service", name: "shop" });
  assert.equal(app?.title, "People see failed requests");
  assert.equal(app?.severity, "bad");
  assert.equal(app?.evidence, "30 of 100 sessions in the last 15 minutes");
}

{ // explains the signals added in 14.1
  const workload = { kind: "workload", namespace: "shop", name: "api" };
  const node = { kind: "node", name: "n1" };
  const init = explainSignal(signal({ source: "container", severity: "critical", reason: "init-waiting:ImagePullBackOff", ref: "api-1", detail: "init container init-config of pod api-1 is waiting" }), workload);
  assert.equal(init?.title, "Image cannot be pulled");
  assert.match(init!.meaning, /^An init container must finish/);
  assert.deepEqual(init?.steps.find((st) => st.label === "Open the pod")?.go, { entity: { kind: "pod", namespace: "shop", name: "api-1" } });
  const crash = explainSignal(signal({ source: "container", severity: "warning", reason: "init-waiting:CrashLoopBackOff", ref: "api-1" }), workload);
  assert.equal(crash?.title, "Container keeps crashing (CrashLoopBackOff)");
  assert.deepEqual(evidenceTarget(signal({ source: "container", view: "kubernetes", reason: "init-waiting:ImagePullBackOff", ref: "api-1" }), workload), { entity: { kind: "pod", namespace: "shop", name: "api-1" } });

  const pdb = explainSignal(signal({ source: "workload", severity: "warning", reason: "pdb_blocking", ref: "api", detail: "budget api has 1 of 2 wanted pods healthy and allows no pod to be taken down" }), workload);
  assert.equal(pdb?.title, "Disruption budget blocks evictions");
  assert.equal(pdb?.severity, "warn");
  assert.deepEqual(pdb?.steps[0].go, { entity: { kind: "workload", namespace: "shop", name: "api" } });
  assert.ok(pdb!.steps.some((st) => st.go && "view" in st.go && st.go.view === "kubernetes"));

  for (const [reason, title] of [["hpa_at_max", "Autoscaler at its maximum"], ["hpa_metrics_unavailable", "Autoscaler cannot read its metrics"], ["hpa_cannot_scale", "Autoscaler cannot scale"]]) {
    const x = explainSignal(signal({ source: "workload", severity: "warning", reason, ref: "api-hpa", detail: "autoscaler api-hpa" }), workload);
    assert.equal(x?.title, title, reason);
    assert.equal(x?.severity, "warn");
    assert.deepEqual(x?.steps.find((st) => st.label === "Open the workload")?.go, { entity: { kind: "workload", namespace: "shop", name: "api" } });
    assert.ok(x!.steps.some((st) => st.label === "Kubernetes › HPA" && st.go && "view" in st.go && st.go.view === "kubernetes"), reason);
  }
  const longTx = explainSignal(signal({ source: "database", severity: "critical", reason: "pg_long_transaction", detail: "the longest open transaction on pg-a has run for 45 minutes" }), { kind: "database", namespace: "data", name: "pg-a" });
  assert.equal(longTx?.title, "Long PostgreSQL transaction");
  assert.equal(longTx?.severity, "bad");
  assert.equal(longTx?.evidence, "the longest open transaction on pg-a has run for 45 minutes");
  assert.match(longTx!.causes[0], /idle in transaction/);
  assert.ok(longTx!.steps.some((st) => st.go && "view" in st.go && st.go.view === "databases"));
  assert.equal(healthEntity({ kind: "database", namespace: "data", name: "pg-a" }), null);

  for (const [reason, title] of [["host_memory_pressure", "Host waiting for memory"], ["host_io_pressure", "Host waiting for disk I/O"], ["host_conntrack", "Host connection table filling"]]) {
    const x = explainSignal(signal({ source: "host", severity: "critical", reason }), node);
    assert.equal(x?.title, title, reason);
    assert.equal(x?.severity, "bad");
  }
  const busy = explainSignal(signal({ source: "host", severity: "warning", reason: "host_disk_busy", detail: "its busiest block device has requests queued behind it" }), node);
  assert.equal(busy?.title, "Host disk saturated");
  assert.equal(busy?.severity, "warn");
  assert.deepEqual(busy?.steps[0].go, { entity: { kind: "node", name: "n1" } });
}

{ // explains memory kills and DNS failures that arrive with the newer agent
  const workload = { kind: "workload", namespace: "shop", name: "web" };
  const oom = explainSignal(signal({ source: "container", severity: "warning", reason: "oom_kill_process", ref: "web-1", detail: "a process in container nginx of pod web-1 was killed" }), workload);
  assert.equal(oom?.title, "Process killed for memory");
  assert.equal(oom?.severity, "warn");
  assert.match(oom!.meaning, /container itself kept running/);
  assert.ok(oom!.causes.some((c) => /nginx, php-fpm or gunicorn/.test(c)));
  assert.deepEqual(oom?.steps.find((st) => st.label === "Open the pod")?.go, { entity: { kind: "pod", namespace: "shop", name: "web-1" } });
  assert.ok(oom!.steps.some((st) => st.go && "view" in st.go && st.go.view === "processes"));
  assert.deepEqual(evidenceTarget(signal({ source: "container", reason: "oom_kill_process", ref: "web-1" }), workload), { entity: { kind: "pod", namespace: "shop", name: "web-1" } });

  const dns = explainSignal(signal({ source: "network", severity: "warning", reason: "dns_failing", ref: "web-1", detail: "pod web-1: 12.0% of its DNS queries ended in SERVFAIL" }), workload);
  assert.equal(dns?.title, "DNS lookups failing");
  assert.ok(dns!.causes.some((c) => /CoreDNS/.test(c)) && dns!.causes.some((c) => /upstream resolver/.test(c)) && dns!.causes.some((c) => /ndots/.test(c)) && dns!.causes.some((c) => /NXDOMAIN/.test(c)));
  assert.ok(dns!.steps.some((st) => st.go && "view" in st.go && st.go.view === "network"));
  assert.deepEqual(evidenceTarget(signal({ source: "network", reason: "dns_failing", ref: "web-1" }), workload), { entity: { kind: "pod", namespace: "shop", name: "web-1" } });
  assert.equal(explainSignal(signal({ source: "network", reason: "other" }), workload), null);
}

{ // seeds an incident from an issue
  const seed = issueSeed({ id: "x", severity: "critical", entity: { kind: "workload", namespace: "shop", name: "api" }, title: "Short of replicas", sources: [],
    signals: [signal({ title: "Short of replicas", detail: "1 of 3 replicas are available" }), signal({ title: "OOMKilled", detail: "" })] });
  assert.deepEqual(seed, { service: "api", title: "api: Short of replicas", detail: "Short of replicas: 1 of 3 replicas are available\nOOMKilled" });
}

{ // a faulty deployment is explained, links to the service and says what it was judged on
  const service = { kind: "service", name: "orders" };
  const faulty = signal({ source: "deployment", reason: "faulty_deployment", title: "Version 1.4.0 made the service worse", detail: "error rate rose from 0.5% to 9.0%", view: "deployments", ref: "1.4.0" });
  const x = explainSignal(faulty, service);
  assert.equal(x?.title, "A new version made the service worse");
  assert.equal(x?.severity, "bad");
  assert.equal(x?.evidence, "error rate rose from 0.5% to 9.0%");
  assert.ok(x?.steps.some((step) => step.go && "entity" in step.go && step.go.entity.kind === "service"));
  assert.equal(explainSignal(signal({ source: "deployment", reason: "other" }), service), null);
  assert.deepEqual(evidenceTarget(faulty, service), { view: "deployments" });
}

{ // how far a Home answer still being read is
  assert.equal(readingPercent({}), null);
  assert.equal(readingPercent({ pending: false, progress: { done: 13, total: 13 } }), null);
  assert.equal(readingPercent({ pending: true, progress: { done: 0, total: 13 } }), 0);
  assert.equal(readingPercent({ pending: true, progress: { done: 7, total: 13 } }), 54);
  // Never 100 while a part is still out, nor past it.
  assert.equal(readingPercent({ pending: true, progress: { done: 199, total: 200 } }), 99);
  assert.equal(readingPercent({ pending: true, progress: { done: 20, total: 13 } }), 99);
  assert.equal(readingPercent({ pending: true }), 0);
}


{ // queues: every reason the server sends has its own explanation
  const queue = { kind: "queue", name: "email.send" };
  for (const reason of ["queue_unread", "queue_stuck", "queue_behind"]) {
    const x = explainSignal(signal({ source: "queue", reason, detail: "1,240 wait" }), queue);
    assert.equal(x?.evidence, "1,240 wait");
    assert.ok(x!.steps.some((st) => "go" in st && st.go && "view" in st.go && st.go.view === "queues"), reason);
  }
  assert.match(explainSignal(signal({ source: "queue", reason: "queue_behind" }), { kind: "queue", name: "stock on orders" })!.steps.at(-1)!.text, /partition/);
}

{ // databases and caches
  const redis = { kind: "database", namespace: "data", name: "cache" };
  for (const [reason, title] of [["redis_down", "Database or cache not answering"], ["pg_down", "Database or cache not answering"], ["redis_memory", "Redis almost out of memory"], ["redis_evicting", "Cache too small for its data"]])
    assert.equal(explainSignal(signal({ source: "database", reason, detail: "d" }), redis)?.title, title);
}
