// Observability phase 13.6: "why it failed" and "what to do" for what the
// event stream, monitors and Watchdog show. Deterministic rules, no model:
// each explanation names the evidence it matched, the likely causes in
// order, and steps that link to the page showing what to check.
//
// Errors (exception, message, HTTP status) are read by observabilityDiagnose
// and pods by observabilityPod; this file covers the rest.

import type { ObsEntity } from "./observabilityEntity.ts";

/** Where a step's link goes: an Observability view, or an entity's page or panel. */
/** Where a step leads: a view (with the filter it opens on) or an entity. */
export type Go = { view: string; filter?: object } | { entity: ObsEntity };
export interface Step { text: string; go?: Go; label?: string }
export interface Explanation {
  title: string;
  meaning: string;
  /** Most likely first. */
  causes: string[];
  steps: Step[];
  /** What the rule matched. */
  evidence: string;
  severity: "bad" | "warn" | "info";
}

export interface EventLike { kind: string; severity: string; title: string; detail: string; service?: string; namespace?: string; pod?: string; reason?: string; object_kind?: string }

type Target = Go & { label?: string };
const view = (id: string, label: string, filter?: object): Target => (filter ? { view: id, filter, label } : { view: id, label });
const go = (text: string, target?: Target, label?: string): Step => ({ text, go: target, label: label ?? target?.label });

type Ctx = { namespace?: string; pod?: string; service?: string; message: string };

const podGo = (c: Ctx): Go | undefined => (c.pod && c.namespace ? { entity: { kind: "pod", namespace: c.namespace, name: c.pod } } : undefined);
const nsGo = (c: Ctx): Go | undefined => (c.namespace ? { entity: { kind: "namespace", name: c.namespace } } : undefined);

type KubeRule = { test: (reason: string, msg: string) => boolean; build: (c: Ctx) => Omit<Explanation, "evidence"> };

const has = (msg: string, re: RegExp) => re.test(msg);

const KUBE: KubeRule[] = [
  { test: (r, m) => /^(Failed|ErrImagePull|ImagePullBackOff|BackOff)$/.test(r) && has(m, /pull|image/i), build: (c) => {
    const denied = has(c.message, /unauthori[sz]ed|denied|forbidden|authentication required|401|403/i);
    const missing = has(c.message, /not found|manifest unknown|does not exist|404/i);
    const tls = has(c.message, /x509|certificate/i);
    const network = has(c.message, /timeout|i\/o timeout|connection refused|no such host|dial tcp/i);
    return { title: "Image cannot be pulled", severity: "bad",
      meaning: "The node could not download the container image, so the container never starts. Kubernetes retries with growing pauses (ImagePullBackOff).",
      causes: [
        ...(missing ? ["The image or tag does not exist in the registry (a typo, or the build never pushed it)."] : []),
        ...(denied ? ["The registry refused the node: missing or expired imagePullSecret, or no pull rights on the project."] : []),
        ...(tls ? ["The node does not trust the registry's certificate."] : []),
        ...(network ? ["The node cannot reach the registry (proxy, DNS or firewall)."] : []),
        "The tag was overwritten or deleted by a retention policy.", "The registry hit its storage quota or rate limit."],
      steps: [go("Read the exact error in the event's message: it names the image and the registry's answer."),
        go("Compare the image and tag with what the pipeline pushed (Deployments shows the versions that served).", view("deployments", "Deployments")),
        go("Check the pod's imagePullSecrets and that the secret's credentials are current.", podGo(c), "Open the pod"),
        go("If every pod on a node fails, check that node's network and DNS.", view("hosts", "Hosts"))] };
  } },
  { test: (r, m) => r === "BackOff" || r === "CrashLoopBackOff" || has(m, /back-off restarting failed container/i), build: (c) => ({
    title: "Container keeps crashing (CrashLoopBackOff)", severity: "bad",
    meaning: "The container starts and exits again; Kubernetes waits longer between each restart, up to five minutes. The cause is in how it exits, not in this event.",
    causes: ["The application fails at start-up: a missing setting, secret or file, or a dependency it cannot reach.", "It is killed for memory (OOMKilled) soon after starting.", "A liveness probe kills it before it is ready.", "The command or entrypoint is wrong for this image."],
    steps: [go("Open the pod: its Overview names the last exit code and what it means, and its logs show the lines just before the crash.", podGo(c), "Open the pod"),
      go("If the exit is OOMKilled, compare memory with the limit on the pod's Metrics tab.", podGo(c), "Pod metrics"),
      go("Check what changed: a new version or configuration just before the first crash.", view("deployments", "Deployments")),
      go("Look for errors the service logged at start-up.", view("logs", "Logs"))] }) },
  { test: (r) => r === "Unhealthy", build: (c) => {
    const kind = /liveness/i.test(c.message) ? "Liveness" : /readiness/i.test(c.message) ? "Readiness" : /startup/i.test(c.message) ? "Startup" : "Health";
    const refused = has(c.message, /connection refused/i), timeout = has(c.message, /timeout|deadline|Client\.Timeout/i), status = c.message.match(/status ?code:? ?(\d{3})/i)?.[1];
    return { title: `${kind} probe failing`, severity: kind === "Readiness" ? "warn" : "bad",
      meaning: kind === "Liveness" ? "Kubernetes restarts the container when this probe keeps failing." : kind === "Readiness" ? "The pod is taken out of its Service: it gets no traffic until the probe passes again." : kind === "Startup" ? "The container is restarted if it does not pass before the start-up budget runs out." : "A health check failed.",
      causes: [
        ...(refused ? ["Nothing listens on the probe's port yet: the app starts slower than the probe's initial delay, or listens on another port."] : []),
        ...(timeout ? ["The health endpoint answered slower than the probe's timeout (default 1 s): the app is overloaded, paused by garbage collection, or the endpoint checks slow dependencies."] : []),
        ...(status ? [`The endpoint answered HTTP ${status}: the app reports itself unhealthy, often because a dependency check inside it failed.`] : []),
        "CPU throttling stretches the response past the timeout.", "The probe's path or port does not match the application."],
      steps: [go("Check the pod's CPU throttling and memory around the failures.", podGo(c), "Open the pod"),
        go("Read the app's logs at the time of the failures.", view("logs", "Logs")),
        go("A liveness probe should not check dependencies; give slow starters a startupProbe instead of a long initial delay.")] };
  } },
  { test: (r) => r === "FailedScheduling", build: (c) => {
    const m = c.message;
    const causes = [
      ...(has(m, /Insufficient (cpu|memory)/i) ? [`No node has enough free ${m.match(/Insufficient (cpu|memory)/i)?.[1]} for the pod's requests.`] : []),
      ...(has(m, /node affinity|node selector|didn't match/i) ? ["No node matches the pod's nodeSelector or affinity."] : []),
      ...(has(m, /taint/i) ? ["The nodes carry taints the pod does not tolerate."] : []),
      ...(has(m, /persistentvolumeclaim|unbound|volume node affinity/i) ? ["Its volume claim is not bound, or the volume sits in a zone with no free node."] : []),
      ...(has(m, /Too many pods/i) ? ["The nodes reached their pod limit."] : []),
      "The cluster is full and the autoscaler (if any) cannot add a node."];
    return { title: "Pod cannot be placed on a node", severity: "warn", meaning: "The scheduler found no node that fits the pod, so it stays Pending and serves nothing.", causes,
      steps: [go("Compare the pod's requests with what each node has left.", view("kubernetes", "Kubernetes › Nodes")),
        go("Requests far above real use waste room: the Containers view shows request against peak.", view("workloads", "Containers")),
        go("Check the namespace's quotas and pending pods.", nsGo(c), "Open the namespace")] };
  } },
  { test: (r) => r === "Evicted" || r === "Evicting", build: (c) => ({
    title: "Pod evicted", severity: "warn",
    meaning: "The kubelet removed the pod to protect its node, which was short of memory or disk. The pod is recreated elsewhere if it belongs to a controller.",
    causes: [...(has(c.message, /ephemeral-storage|disk/i) ? ["The node or the pod ran out of local disk (logs, temp files, emptyDir)."] : []),
      ...(has(c.message, /memory/i) ? ["The node ran low on memory; pods using more than they request go first."] : []), "Pods without requests are evicted before others."],
    steps: [go("Check the node's disk and memory at that time.", view("hosts", "Hosts")),
      go("Set memory requests close to real use and an ephemeral-storage limit on pods that write files.", view("workloads", "Containers"))] }) },
  { test: (r) => r === "OOMKilling" || r === "SystemOOM", build: () => ({
    title: "Node ran out of memory", severity: "bad",
    meaning: "The node's kernel killed a process to free memory. Every pod on the node can be affected, not only the one that used most.",
    causes: ["Pods use more memory than they request, so the node is overcommitted.", "A process outside Kubernetes on the node grew."],
    steps: [go("Find the node's biggest memory users.", view("hostmap", "Host Grid")), go("Set memory requests equal to real peak use for the largest pods.", view("workloads", "Containers"))] }) },
  { test: (r) => r === "FailedMount" || r === "FailedAttachVolume", build: (c) => ({
    title: "Volume cannot be mounted", severity: "bad", meaning: "The container cannot start until its volumes are mounted.",
    causes: [...(has(c.message, /secret|configmap/i) && has(c.message, /not found/i) ? ["A Secret or ConfigMap it mounts does not exist in the namespace."] : []),
      ...(has(c.message, /Multi-Attach|already attached|exclusively/i) ? ["A ReadWriteOnce volume is still attached to another node (often the old pod during a rollout)."] : []),
      ...(has(c.message, /timed out|timeout/i) ? ["The storage driver did not attach the disk in time."] : []), "The storage class or driver is unhealthy."],
    steps: [go("Read the event's message: it names the volume and the error.", podGo(c), "Open the pod"), go("Check the claim's status and size.", view("kubernetes", "Kubernetes › PVCs"))] }) },
  { test: (r) => r === "FailedCreatePodSandBox" || r === "NetworkNotReady", build: () => ({
    title: "Pod network could not be set up", severity: "bad", meaning: "The node could not give the pod its network (CNI), so it cannot start.",
    causes: ["The network plugin on the node is unhealthy or restarting.", "The node's pod IP range is exhausted."],
    steps: [go("Check whether other pods on the same node fail the same way.", view("hosts", "Hosts")), go("Check the CNI pods on that node.", view("kubernetes", "Kubernetes"))] }) },
  { test: (r) => r === "NodeNotReady" || r === "NodeNotSchedulable" || r === "Rebooted", build: () => ({
    title: "Node not ready", severity: "bad", meaning: "The node stopped reporting healthy; its pods are moved after about five minutes.",
    causes: ["The kubelet stopped (crash, out of memory or disk).", "The machine rebooted or lost its network."],
    steps: [go("Check the node's CPU, memory and disk before it went silent.", view("hosts", "Hosts"))] }) },
  { test: (r) => r === "BackoffLimitExceeded" || (r === "DeadlineExceeded"), build: () => ({
    title: "Job failed", severity: "bad", meaning: "The Job gave up: its pods failed more often than its backoffLimit, or it ran past activeDeadlineSeconds.",
    causes: ["The task itself fails (read its pods' logs).", "It runs longer than its deadline allows."],
    steps: [go("Open the job's pods and read their exit codes and logs.", view("kubernetes", "Kubernetes › Jobs"))] }) },
  { test: (r) => r === "FailedCreate", build: (c) => ({
    title: "Controller cannot create pods", severity: "bad", meaning: "A ReplicaSet, Job or StatefulSet could not create its pods.",
    causes: [...(has(c.message, /quota/i) ? ["The namespace's ResourceQuota is used up."] : []), ...(has(c.message, /webhook|admission|denied/i) ? ["An admission policy refused the pod (security policy, missing labels or limits)."] : []), "The pod template references something that does not exist (service account, priority class)."],
    steps: [go("Read the event's message: it names what refused the pod.", nsGo(c), "Open the namespace")] }) },
  { test: (r) => r === "FailedGetResourceMetric" || r === "FailedComputeMetricsReplicas", build: () => ({
    title: "Autoscaler cannot read metrics", severity: "warn", meaning: "The HorizontalPodAutoscaler cannot scale because it cannot read the pods' usage.",
    causes: ["metrics-server is down.", "The pods have no CPU or memory requests, which the autoscaler needs."],
    steps: [go("Check the workload's requests.", view("workloads", "Containers"))] }) },
  { test: (r) => r === "Killing" || r === "Preempting" || r === "Preempted", build: () => ({
    title: "Container stopped by Kubernetes", severity: "info", meaning: "Kubernetes asked the container to stop: a rollout, a scale-down, preemption by a higher-priority pod, or a failed liveness probe.",
    causes: ["A rollout or scale-down (normal).", "A liveness probe failure, if Unhealthy events come just before."],
    steps: [go("Look for Unhealthy events on the same pod just before.", view("events", "Events"))] }) },
];

const TERMINATED: Record<string, Pick<Explanation, "title" | "meaning" | "causes">> = {
  OOMKilled: { title: "Killed for memory (OOMKilled)", meaning: "The container used more memory than its limit and the kernel killed it.", causes: ["A memory leak: usage climbs over hours.", "One large request or batch: a jump in seconds.", "The limit is below what the app normally needs (for the JVM, a heap close to the limit)."] },
  Error: { title: "Container exited with an error", meaning: "The process ended with a non-zero exit code.", causes: ["An unhandled exception or a fatal start-up error.", "A missing setting, secret or dependency."] },
  ContainerCannotRun: { title: "Container could not run", meaning: "The runtime could not start the entrypoint.", causes: ["The command is missing from the image or not executable.", "The image is built for another CPU architecture."] },
  StartError: { title: "Container failed to start", meaning: "The runtime failed while starting the process.", causes: ["A missing entrypoint or working directory.", "A mount the container needs is not there."] },
  Completed: { title: "Container finished", meaning: "The process exited with 0. Normal for jobs; for a long-running service it means the app quit on its own.", causes: ["A job or init container finishing (normal).", "A service whose main loop returned."] },
};

function explainKube(e: EventLike): Explanation | null {
  const reason = e.reason || (e.title.split(" ").pop() ?? "");
  const c: Ctx = { namespace: e.namespace, pod: e.pod, service: e.service, message: e.detail ?? "" };
  for (const rule of KUBE) if (rule.test(reason, c.message)) return { ...rule.build(c), evidence: `${reason}${c.message ? `: ${c.message}` : ""}` };
  return null;
}

/** Why an event in the stream happened and what to check. */
export function explainEvent(e: EventLike): Explanation | null {
  const c: Ctx = { namespace: e.namespace, pod: e.pod, service: e.service, message: e.detail ?? "" };
  switch (e.kind) {
    case "k8s": return explainKube(e);
    case "terminated": {
      const reason = e.reason || (e.title.split(" ").pop() ?? "");
      const t = TERMINATED[reason];
      if (!t) return null;
      return { ...t, severity: reason === "OOMKilled" ? "bad" : reason === "Completed" ? "info" : "warn", evidence: reason,
        steps: [go("Open the pod: its Overview gives the exit code, and its logs the last lines before the end.", podGo(c), "Open the pod"),
          ...(reason === "OOMKilled" ? [go("Compare memory with the limit over the hours before.", podGo(c), "Pod metrics"), go("If it climbs steadily, take a heap profile.", view("profiling", "Profiling"))] : []),
          go("Check whether a new version started just before.", view("deployments", "Deployments"))] };
    }
    case "restart": return { title: "Container restarted", severity: "warn", evidence: e.title,
      meaning: "The container was started again after it ended. Each restart drops in-flight requests and caches.",
      causes: ["It crashed or was OOMKilled (see the terminated events at the same time).", "A liveness probe failed.", "The node restarted it after a runtime problem."],
      steps: [go("Open the pod: it names the last exit reason and code.", podGo(c), "Open the pod"), go("Look for terminated and Unhealthy events on the same pod.", view("events", "Events"))] };
    case "synthetic_down": return { title: "Synthetic check failing", severity: "bad", evidence: e.title,
      meaning: "The scheduled probe could not reach the target or got a wrong answer. Users likely see the same.",
      causes: ["The service behind it is down or its pods are not ready.", "DNS, certificate or ingress problems on the way.", "The check's expectation changed (a new path or status)."],
      steps: [go("Open the check's history and its last error.", view("synthetics", "Uptime Checks")), go("Check the service's error rate and ready pods at that time.", view("overview", "Service Directory"))] };
    case "deploy": return { title: "New version serving", severity: "info", evidence: e.title,
      meaning: "Traces show a version not seen before. If errors or latency changed at this time, the release is the first suspect.",
      causes: ["A planned release."],
      steps: [go("Compare error rate and p95 before and after.", e.service ? { entity: { kind: "service", name: e.service } } : view("deployments", "Deployments"), "Open the service"), go("New errors that started with it are in Error Inbox.", view("errors", "Error Inbox"))] };
    case "anomaly": return explainAnomaly({ service: e.service ?? "", signal: e.reason || (e.title.match(/unusual (\w+)/)?.[1] ?? ""), change_pct: Number(e.detail.match(/([+-]?\d+)%/)?.[1] ?? 0) });
    default: return null;
  }
}

/** What an unusual signal usually means, by direction. */
export function explainAnomaly(a: { service: string; signal: string; change_pct: number }): Explanation | null {
  const svc: Go | undefined = a.service ? { entity: { kind: "service", name: a.service } } : undefined;
  const ev = `${a.signal} ${a.change_pct > 0 ? "+" : ""}${Math.round(a.change_pct)}% against the 24-hour pattern`;
  if (a.signal === "requests" && a.change_pct < 0) return { title: "Traffic dropped", severity: "warn", evidence: ev,
    meaning: "Fewer requests than usual for this time. Either callers stopped calling or requests no longer reach the service.",
    causes: ["An upstream service or the ingress fails before reaching it.", "DNS or a routing change sends traffic elsewhere.", "A client release stopped calling it.", "A normal quiet period the 24-hour pattern did not cover (holiday)."],
    steps: [go("Check the callers on the service topology.", view("map", "Service Topology")), go("Check the ingress and the callers' error rates.", svc, "Open the service"), go("Check synthetic checks for the same path.", view("synthetics", "Uptime Checks"))] };
  if (a.signal === "requests") return { title: "Traffic surge", severity: "warn", evidence: ev,
    meaning: "More requests than usual. Real demand, or something calling in a loop.",
    causes: ["A retry storm: a failing dependency makes callers retry.", "A batch job, crawler or test hitting the service.", "Real demand (campaign, month-end)."],
    steps: [go("See which callers grew on the service topology.", view("map", "Service Topology")), go("Check error rates of the callers: retries follow errors.", svc, "Open the service"), go("Check saturation: CPU and throttling of its pods.", view("workloads", "Containers"))] };
  if (a.signal === "errors") return { title: "Error rate up", severity: "bad", evidence: ev,
    meaning: "More requests fail than usual.",
    causes: ["A new version (check Deployments at the same time).", "A dependency failing: the errors start in a child span.", "Bad input from one caller.", "Resource exhaustion: pool, memory, disk."],
    steps: [go("Open the top new issues: each names its likely cause and failing line.", view("errors", "Error Inbox")), go("Check releases at the time the rate rose.", view("deployments", "Deployments")), go("Open a failing trace's root-cause span.", view("traces", "Traces"))] };
  if (a.signal === "latency") return { title: "Latency up", severity: "warn", evidence: ev,
    meaning: "The slowest requests (p95) take longer than usual.",
    causes: ["A slower dependency (database, cache, another service).", "Saturation: CPU throttling, garbage collection, a full connection pool.", "A heavier request mix (bigger payloads, a new endpoint).", "A new version."],
    steps: [go("Open a slow trace and its critical path: it shows what the request waited on.", view("traces", "Traces")), go("Check the database's heaviest queries.", view("db-queries", "Query Metrics")), go("Check CPU throttling of its pods.", view("workloads", "Containers")), go("Compare CPU profiles before and now.", view("profiling", "Profiling"))] };
  return null;
}

type MonitorRule = { title: string; meaning: string; causes: string[]; steps: Step[] };

const MONITORS: Record<string, MonitorRule> = {
  service_error_rate: { title: "Service failing requests", meaning: "The share of failed server requests is above the threshold.", causes: ["A new release.", "A failing dependency.", "Bad input from a caller."],
    steps: [go("Open the issues: each names its cause and failing line.", view("errors", "Error Inbox")), go("Check releases at the time it started.", view("deployments", "Deployments"))] },
  endpoint_error_rate: { title: "Endpoint failing requests", meaning: "One endpoint of a service fails more requests than allowed, even if the whole service still looks healthy. Long polls and scanner probes are left out.", causes: ["A bug or bad data on that one route.", "A dependency only that route uses (a table, a queue, another service).", "A new release that changed the route.", "One caller sending input the route rejects."],
    steps: [go("Open the service, then its Resources tab, to see the endpoint's errors and slowest requests.", undefined, "Open the service"), go("Open the issues: each names its cause and failing line.", view("errors", "Error Inbox")), go("Check releases at the time it started.", view("deployments", "Deployments"))] },
  http_5xx_new: { title: "Endpoint failing for the first time", meaning: "An endpoint returned errors in the last 5 minutes after a whole day without any. Failed server spans are counted; the span metrics carry no HTTP status, so a 5xx cannot be told from other failures.", causes: ["A new release or a new route that is broken.", "A dependency that just started failing.", "A change in configuration, a secret or a certificate."],
    steps: [go("Open the service, then its Resources tab, to find the endpoint.", undefined, "Open the service"), go("Open the issues: a new one names its cause and failing line.", view("errors", "Error Inbox")), go("Check releases at the time it started.", view("deployments", "Deployments"))] },
  service_apdex: { title: "Apdex below target", meaning: "Too many requests are slow or very slow. The value is 100 less 100 times Apdex (satisfied under 500 ms, tolerating under 2 s, counted half): 15 is an Apdex of 0.85, 30 is 0.7. Long polls and probes are left out.", causes: ["A slower dependency (database, cache, another service).", "Saturation: CPU throttling, garbage collection, a full connection pool.", "A heavier request mix or a new release."],
    steps: [go("Open the service: its Resources tab ranks operations by total time.", undefined, "Open the service"), go("Open a slow trace and its critical path.", view("traces", "Traces")), go("Check releases at the time it started.", view("deployments", "Deployments"))] },
  dependency_failing: { title: "A dependency is failing", meaning: "This service's calls to something it depends on (another service, a database, a queue) fail more often than allowed. The value is the worst share among its dependencies with traffic; the group is the caller.", causes: ["The dependency is down, overloaded or rejecting calls.", "A network, DNS or certificate problem between them.", "A change in credentials or in the request the caller sends."],
    steps: [go("Open the service, then its Dependencies tab: it lists each dependency with its error rate.", undefined, "Open the service"), go("See the failing edge on the service topology.", view("map", "Service Topology")), go("If the dependency is a service of this workspace, open its own page to find the cause.")] },
  faulty_deployment: { title: "Deployment that got worse", meaning: "The service's newest version, running for at least 10 minutes in the last 6 hours, has a clearly higher error rate or slower p95 than the half hour before it.", causes: ["The release introduced a bug or a slower path.", "A configuration or dependency change shipped with it.", "Traffic changed at the same time (compare the request rate)."],
    steps: [go("Open the service, then its Deployments tab, for the evidence and the versions side by side.", undefined, "Open the service"), go("List every deployment.", view("deployments", "Deployments")), go("Roll back or fix forward, then watch the error rate.")] },
  web_error_sessions: { title: "Web app failing in the browser", meaning: "The value is the share of the site's sessions in the last 15 minutes that hit a JavaScript error. An app with fewer than 20 sessions is not judged.", causes: ["A new release of the frontend with a bug on a common page.", "The backend answers with something the page does not expect.", "A script from another site (analytics, chat, payment) that fails or is blocked."],
    steps: [go("Open Web Apps, then Explorer › Errors: message, page and line of each.", view("rum", "Web Apps")), go("Check releases at the time it started.", view("deployments", "Deployments")), go("Watch a failing session's replay up to the error.")] },
  web_failed_sessions: { title: "People see failed requests", meaning: "The value is the share of the site's sessions in the last 15 minutes with a request the server answered with 5xx. Missing pages and sign-in answers (4xx) do not count.", causes: ["A service behind the site is failing.", "The gateway or load balancer in front of it times out.", "A release of the frontend calls something the backend does not have yet."],
    steps: [go("Open Web Apps: Failed requests lists the calls, each with its trace.", view("rum", "Web Apps")), go("Find the failing service.", view("map", "Service Topology")), go("Check releases at the time it started.", view("deployments", "Deployments"))] },
  web_lcp: { title: "Pages load slowly", meaning: "For a quarter of page loads the largest part of the page appears later than this. Up to 2.5 s is good, over 4 s is poor (Core Web Vitals).", causes: ["The server answers slowly: check TTFB on the same page first.", "A large image, font or script holds back the first view.", "A release made the page heavier."],
    steps: [go("Open Web Apps: compare LCP with TTFB, and see which pages are slow.", view("rum", "Web Apps")), go("If TTFB is high, open the slowest traces.", view("traces", "Traces")), go("Compress the largest image, and load scripts after the first view.")] },
  web_inp: { title: "Pages respond slowly to input", meaning: "For a quarter of visits the page takes longer than this to react to a click or key. Up to 200 ms is good, over 500 ms is poor (Core Web Vitals).", causes: ["Long JavaScript tasks block the page while people click.", "A handler redraws a large part of the page.", "Scripts from other sites compete for the same thread."],
    steps: [go("Open Web Apps and see which pages are slow to respond.", view("rum", "Web Apps")), go("Record that click in the browser's performance panel and split the longest task."), go("Check releases of the frontend at the time it started.", view("deployments", "Deployments"))] },
  mobile_crash_free: { title: "Mobile app crashing", meaning: "The value is the share of the app's sessions in the last hour that crashed (100 minus crash-free). The group is the mobile application.", causes: ["A new release with a crash on a common path.", "A backend answer the app does not handle (an unexpected null or error).", "Devices short of memory or on an old Android version."],
    steps: [go("Open Mobile, then Crashes & ANRs: crashes are grouped with their stack and the versions they hit.", view("mobile", "Mobile")), go("Compare versions on the Releases tab to see whether a release caused it."), go("Open a crashed session to watch its replay up to the crash.")] },
  mobile_anr: { title: "Mobile app not responding", meaning: "The value is the share of the app's sessions in the last hour with an ANR: the main thread was blocked for 5 seconds or more, and Android may have offered to close the app.", causes: ["Disk, network or database work on the main thread.", "A lock the main thread waits for.", "A slow device under memory pressure."],
    steps: [go("Open Mobile, then Crashes & ANRs: each ANR carries the main thread's stack at the moment it froze.", view("mobile", "Mobile")), go("Check the Performance tab for screens with frozen frames.")] },
  mobile_new_issue: { title: "New mobile issue in the newest version", meaning: "The value is how many open issues (crashes, ANRs or handled errors with one cause) first appeared in the app's newest version during the last 24 hours. The group is the mobile application.", causes: ["The release added a crash or error on a path people use.", "The release meets a backend answer it does not handle.", "A device or OS version the release was not tried on."],
    steps: [go("Open Mobile, then Issues: new issues carry \"New in <version>\" with their stack and breadcrumbs.", view("mobile", "Mobile")), go("Watch a sample session's replay up to the moment it failed."), go("Fix and release, then resolve the issue: it reopens if it comes back.")] },
  mobile_issue_users: { title: "Mobile issue hitting many people", meaning: "The value is the most people one open mobile issue reached in the last 24 hours, counted from the users its sessions name. Apps that never say who is signed in show nothing here.", causes: ["A crash or error on a common path.", "A backend failure the app shows as an error.", "A release rolled out to everyone at once."],
    steps: [go("Open Mobile, then Issues, sorted by users: the panel names who was hit and on which versions and devices.", view("mobile", "Mobile")), go("Open the failing call's trace from the breadcrumbs to see the backend side.")] },
  slo_burn: { title: "Error budget burning fast", meaning: "At this rate the SLO's budget for the window runs out early.", causes: ["An ongoing error or latency regression."],
    steps: [go("Open the SLO: it shows when the budget runs out and the failing issues.", view("slos", "SLO"))] },
  host_cpu: { title: "Host CPU high", meaning: "The machine is busy; pods on it are slowed and throttled.", causes: ["One pod or process using most of it.", "Too many pods placed on the node."],
    steps: [go("Find the busiest processes.", view("processes", "Processes")), go("Compare hosts.", view("hostmap", "Host Grid"))] },
  host_memory: { title: "Host memory high", meaning: "Near the limit, the kernel starts killing processes and the kubelet evicts pods.", causes: ["A leaking pod or process.", "Requests below real use, so the node is overcommitted."],
    steps: [go("Find the biggest users.", view("processes", "Processes")), go("Compare request and peak per container.", view("workloads", "Containers"))] },
  host_disk: { title: "Host disk filling", meaning: "A full disk stops writes: logs, images, databases.", causes: ["Logs or temp files growing.", "Unused images not cleaned up."],
    steps: [go("Check which volume fills on the host.", view("hosts", "Hosts"))] },
  host_disk_forecast: { title: "Host disk full within a day", meaning: "At the growth of the last 6 hours this disk is full, or nearly full, in 24 hours. Nothing has failed yet.", causes: ["A log or temp file that keeps growing.", "Images or build files piling up.", "A one-time copy, which stops by itself."],
    steps: [go("See which host fills and how fast.", view("hosts", "Hosts")), go("Clean up or extend the disk before it is full.")] },
  host_memory_pressure: { title: "Host waiting for memory", meaning: "Tasks stall while the kernel reclaims memory or swaps, which slows every request on the host long before anything is killed.", causes: ["Pods use more memory than they request, so the node is overcommitted.", "Page cache is squeezed by large working sets."],
    steps: [go("Find the biggest memory users.", view("processes", "Processes")), go("Compare request and peak per container.", view("workloads", "Containers"))] },
  host_io_pressure: { title: "Host waiting for disk I/O", meaning: "Tasks are blocked on reads or writes, so requests on the host take longer than their code needs.", causes: ["One pod writing heavily (logs, a database without its own volume).", "A slow or throttled disk."],
    steps: [go("Check which disk is busy.", view("hosts", "Hosts")), go("Find the processes doing the I/O.", view("processes", "Processes"))] },
  host_conntrack: { title: "Host connection table filling", meaning: "The kernel tracks every connection in a fixed-size table. When it is full, new connections are dropped.", causes: ["A pod opening many short-lived connections without reuse.", "A traffic spike or scan.", "The table limit is low for this host's load."],
    steps: [go("Find the pods with the most connections.", view("network", "Network")), go("Check the host's TCP retransmits and drops.", view("hosts", "Hosts"))] },
  container_oom_kills: { title: "Processes killed for memory", meaning: "A process inside a container was killed for exceeding the container's memory limit. The container may keep running, so restarts do not show it.",
    causes: ["Worker or child processes (nginx, php-fpm, gunicorn, batch children) together exceed the limit.", "Memory outside a runtime's heap (JVM native memory, thread stacks).", "A leak or a very large request in one process."],
    steps: [go("Open the pod from the group name: its Metrics tab shows memory against the limit.", view("workloads", "Containers")), go("Check memory per process.", view("processes", "Processes")), go("Raise the memory limit, or lower the worker count so the total fits.")] },
  dns_timeouts: { title: "DNS queries with no answer", meaning: "The pod's DNS queries get no reply within 5 seconds, so connections to anything it reaches by name stall or fail.",
    causes: ["The upstream resolver is unreachable or too slow.", "The cluster DNS is overloaded or restarting.", "A network policy or firewall blocks DNS from the pod or the node."],
    steps: [go("See which pods are affected and their failure shares.", view("network", "Network › DNS")), go("Check the cluster DNS pods for restarts and load.", view("kubernetes", "Kubernetes"))] },
  connect_failures: { title: "Connections fail to open", meaning: "The pod tries to connect and is refused, or gets no answer. Apps often hide this behind a retry or a slow request.", causes: ["The other side is down, restarting or not listening on that port.", "A network policy, security group or firewall blocks the way: those time out instead of being refused.", "The address or port in the app's configuration is out of date.", "The other side has no free connections left."],
    steps: [go("See which connections fail.", view("network", "Network › Flows")), go("Check that the other side runs and is ready.", view("workloads", "Containers")), go("Look for a release or a change of policy at the time it started.", view("events", "Events"))] },
  host_retrans: { title: "Host resends many packets", meaning: "Packets this host sends get lost on the way and are sent again. Every loss holds a request back by 200 ms or more, so services look slow for no reason of their own.", causes: ["A full or faulty link, switch or network card.", "The cloud limits this machine's bandwidth or packets.", "A peer too busy to take packets in."],
    steps: [go("Compare with the other hosts: one host points to its card or machine, all of them to the network.", view("hosts", "Hosts")), go("See which connections lose packets.", view("network", "Network › Flows")), go("Check the machine's bandwidth against its size's limit.")] },
  init_container_waiting: { title: "Init container cannot start", meaning: "An init container must finish before the pod's other containers start, so the pod is stuck until it does.", causes: ["The image cannot be pulled (wrong tag, missing pull secret, registry unreachable).", "A setting, secret or volume the init container needs is missing.", "The init container keeps crashing."],
    steps: [go("Open the pod: its events name the reason.", view("kubernetes", "Kubernetes")), go("Read the events around the time it started.", view("events", "Events"))] },
  host_silent: { title: "Host stopped reporting", meaning: "No metrics from the machine: it is down, or its agent cannot send.", causes: ["The machine is down or unreachable.", "The agent stopped."], steps: [go("Check the host's last values.", view("hosts", "Hosts"))] },
  agent_silent: { title: "Agent stopped reporting", meaning: "Telemetry from this host is missing; other monitors cannot see it either.", causes: ["The agent pod crashed or was removed.", "Its certificate expired or was revoked.", "The host cannot reach the hub."], steps: [go("Check the agent's health.", view("agents", "Agents"))] },
  agent_export_failing: { title: "Agent cannot send metrics", meaning: "The agent collects but its sends fail, so data has gaps.", causes: ["Network or proxy between the host and the hub.", "The hub refusing (overload, certificate)."], steps: [go("Check the agent's errors.", view("agents", "Agents")), go("Check the hub's health.", view("hub", "Hub"))] },
  agent_logs_dropped: { title: "Agent dropping log lines", meaning: "Some log lines never reach the store.", causes: ["A burst larger than the agent's buffer.", "The hub's log store is slow."], steps: [go("Check the agent's buffers.", view("agents", "Agents"))] },
  agent_memory_limit: { title: "Agent near its memory limit", meaning: "The agent may be OOMKilled and lose data.", causes: ["Many pods or high log volume on that node."], steps: [go("Check the agent's working set.", view("agents", "Agents"))] },
  hub_data_dropped: { title: "Hub dropping data", meaning: "Traces or logs are discarded on the way to storage.", causes: ["A store component is overloaded or out of disk."], steps: [go("Check the hub's components and disks.", view("hub", "Hub"))] },
  hub_memory_limit: { title: "Hub component near its memory limit", meaning: "It may restart and drop data.", causes: ["More data than it was sized for."], steps: [go("Check the hub's components.", view("hub", "Hub"))] },
  pvc_full: { title: "Volume filling", meaning: "When it is full, the app using it fails to write (databases stop or go read-only).", causes: ["Data growth.", "Logs or temp files on the volume.", "Retention not applied."],
    steps: [go("Check the claim's size and growth.", view("kubernetes", "Kubernetes › PVCs")), go("Expand the claim or clean up before it fills.")] },
  pvc_forecast: { title: "Volume full within a day", meaning: "At the growth of the last 6 hours this volume is full, or nearly full, in 24 hours. The app using it still works.", causes: ["Data arriving faster than retention removes it.", "A database keeping old transaction logs.", "An import or backup, which stops by itself."],
    steps: [go("Check the claim's size and growth.", view("kubernetes", "Kubernetes › PVCs")), go("Expand the claim or remove data before it is full.")] },
  hpa_at_max: { title: "Autoscaler at its maximum", meaning: "The autoscaler already runs as many pods as it is allowed, so more traffic cannot get more pods and requests may slow or fail.",
    causes: ["Real growth in traffic or work.", "The maximum was set too low for the load.", "Pods are slow or wasteful, so each one handles less than it should."],
    steps: [go("Check the autoscaler's current, desired and maximum pods.", view("kubernetes", "Kubernetes › HPA")), go("Raise the maximum, or lower the pods' CPU or memory use, then confirm the nodes have room.")] },
  database_down: { title: "Database or cache not answering", meaning: "The agent cannot open a connection to it, so the services that use it most likely cannot either.",
    causes: ["The server is stopped, restarting or being moved to another node.", "It refuses new connections: its connection limit is reached.", "A network rule, a changed password or an expired certificate, which may affect only the agent."],
    steps: [go("Check whether its pods run and since when.", view("workloads", "Containers")), go("Look at its last connections and load before it stopped.", view("databases", "Database")), go("If only the agent cannot sign in, check its user and password in Manage.")] },
  redis_memory_used: { title: "Redis almost out of memory", meaning: "At its limit Redis removes keys or refuses every write, depending on maxmemory-policy.",
    causes: ["Keys written without an expiry, so the data only grows.", "A few very large keys.", "More data than the limit was set for."],
    steps: [go("See its memory and clients.", view("databases", "Database")), go("Give keys an expiry or raise maxmemory, and check maxmemory-policy: noeviction refuses writes when full.")] },
  queue_wait: { title: "Messages wait too long", meaning: "What waits in the queue takes this long to work through at the present rate, so a message sent now is handled that much later.",
    causes: ["Each message takes longer to process than before: a slower database or dependency, or a new version of the consumer.", "More messages arrive than usual.", "Too few consumers, or fewer Kafka partitions than members can share."],
    steps: [go("Compare what arrives with what is read, and since when the backlog grows.", view("queues", "Queue")), go("Check whether the consumer's own calls got slower.", view("traces", "Traces")), go("Add consumers: for Kafka up to the topic's partition count.")] },
  queue_unread: { title: "Nobody reads the queue", meaning: "Messages keep arriving and no consumer is connected, so the work they stand for does not happen until one is back.",
    causes: ["The consuming service is down, crashing or scaled to zero.", "It lost its connection to the broker, or its credentials were changed.", "The queue or consumer group is no longer used."],
    steps: [go("Check that the consuming service runs: its pods, restarts and last logs.", view("workloads", "Containers")), go("See how much waits and since when.", view("queues", "Queue"))] },
  pg_long_transaction: { title: "Long PostgreSQL transaction", meaning: "A transaction that stays open holds its locks and stops vacuum from cleaning dead rows, so tables bloat and other writes wait.",
    causes: ["A session left idle in transaction by an application that does not commit or roll back.", "A long report or migration.", "A stuck client or lost connection."],
    steps: [go("Find the session on the Database view.", view("databases", "Database")), go("End the session or fix the application's transaction handling, and set idle_in_transaction_session_timeout.")] },
  pod_restarts: { title: "Pods restarting", meaning: "Containers are crashing or being killed repeatedly.", causes: ["Crashes at start-up (CrashLoopBackOff).", "OOMKilled.", "Failing liveness probes."],
    steps: [go("Open the event stream for terminated and Unhealthy events.", view("events", "Events")), go("Open the pod from the group name; its Overview names the exit.", view("workloads", "Containers"))] },
  threat_signal: { title: "Suspicious runtime activity", meaning: "The runtime sensor saw high-risk process or network behaviour in the workload.", causes: ["An interactive shell or a debug session (often legitimate).", "A compromised container."],
    steps: [go("Read the process events.", view("security", "Security › Threats", { tab: "threats" }))] },
  critical_vulnerabilities: { title: "Critical vulnerabilities running", meaning: "Images in the workload carry critical CVEs.", causes: ["Base image or dependencies not updated."], steps: [go("Open each CVE: it says how urgent and what to upgrade.", view("security", "Security › Vulnerabilities", { tab: "vulnerabilities" }))] },
  security_scan_silent: { title: "Configuration checks stopped", meaning: "The cluster's security scanner stopped reporting, so new findings are not seen.", causes: ["The scanner pod stopped or lost access."], steps: [go("Check the cluster's security view.", view("security", "Security"))] },
  synthetic_down: { title: "Synthetic check failing", meaning: "The target cannot be reached or answers wrongly.", causes: ["The service is down.", "DNS, TLS or ingress problems."], steps: [go("Open the check's history.", view("synthetics", "Uptime Checks"))] },
  log_pattern: { title: "Matching log lines", meaning: "The service logged the watched text more often than allowed.", causes: ["The condition the pattern describes is happening."], steps: [go("Read the matching lines.", view("logs", "Logs"))] },
};

/** Monitors whose groups start with a service name. */
const APM_MONITORS: ReadonlySet<string> = new Set(["endpoint_error_rate", "http_5xx_new", "service_apdex", "dependency_failing", "faulty_deployment"]);

/** What a monitor in alert means and what to check. */
export function explainMonitor(template: string, groups: Array<{ group: string; status: string }>): Explanation | null {
  const rule = MONITORS[template];
  if (!rule) return null;
  const affected = groups.filter((g) => g.status !== "ok" && g.status !== "no_data");
  // Template steps that say "Open the service" have no target of their own: they open the first affected group's service.
  const service = APM_MONITORS.has(template) ? affected[0]?.group.split("/")[0] : undefined;
  const steps = rule.steps.map((st) => (st.label === "Open the service" && !st.go ? (service ? { ...st, go: { entity: { kind: "service", name: service } } as Go } : { text: st.text }) : st));
  return { ...rule, steps, severity: affected.some((g) => g.status === "critical" || g.status === "alert") ? "bad" : affected.length ? "warn" : "info",
    evidence: affected.length ? `${affected.length} affected: ${affected.slice(0, 5).map((g) => g.group).join(", ")}${affected.length > 5 ? "…" : ""}` : "nothing affected now" };
}

/** PostgreSQL SQLSTATE classes (the first two characters). */
const SQLSTATE: Record<string, [string, string]> = {
  "08": ["Connection problem", "The database connection failed or dropped."],
  "22": ["Invalid data", "A value did not fit its column (too long, wrong format, division by zero)."],
  "23": ["Constraint violated", "A row broke a unique, foreign-key, not-null or check constraint."],
  "25": ["Invalid transaction state", "A statement ran in a transaction that was already aborted or read-only."],
  "28": ["Login refused", "The database refused the credentials."],
  "40": ["Transaction rolled back", "A deadlock or serialization failure; retrying is the expected answer."],
  "42": ["Query refused", "A syntax error, a missing table or column, or no privilege on it."],
  "53": ["Database out of resources", "Out of connections, memory or disk."],
  "54": ["Limit exceeded", "A statement was too complex or too large."],
  "55": ["Object not in a usable state", "A lock could not be taken or an object is in use."],
  "57": ["Stopped by the operator", "The query was cancelled, timed out (statement_timeout) or the server is shutting down."],
  "58": ["Database system error", "An I/O or system error on the database server."],
  "XX": ["Database internal error", "The database itself failed; check its logs."],
};

/** The SQLSTATE class a message names, if any. */
export function sqlstateOf(text: string): { code: string; title: string; meaning: string } | null {
  const m = text.match(/SQLSTATE[\s=:[(]*([0-9A-Z]{5})/i) ?? text.match(/\b(?:pq|psql|postgres|ERROR)[^\n]{0,160}?\(([0-9A-Z]{5})\)/i);
  if (!m) return null;
  const code = m[1].toUpperCase();
  const cls = SQLSTATE[code.slice(0, 2)];
  return cls ? { code, title: cls[0], meaning: cls[1] } : null;
}

