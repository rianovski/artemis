// Observability phase 13.5: a vulnerability's vector read out loud, its
// CVSS 3.x base score computed, and what to do about it.
//
// Everything here is deterministic: the vector, FIRST EPSS and CISA KEV say
// how bad and how likely; the fixed versions say what to change; when there
// is no fix the vector says which controls narrow the exposure.

export type CvssMetric = { key: string; name: string; value: string; meaning: string; risk: "high" | "medium" | "low" };
export type CvssDecoded = { version: string; metrics: CvssMetric[]; score: number | null; severity: string; values: Record<string, string> };

type Def = { name: string; values: Record<string, [string, string, CvssMetric["risk"]]> };

const DEFS: Record<string, Def> = {
  AV: { name: "Attack vector", values: {
    N: ["Network", "Reachable over the network, including from the internet if the service is exposed.", "high"],
    A: ["Adjacent", "Only from the same network segment (same subnet, VLAN or cluster network).", "medium"],
    L: ["Local", "Needs a shell or code already running on the machine or in the container.", "low"],
    P: ["Physical", "Needs physical access to the device.", "low"] } },
  AC: { name: "Attack complexity", values: {
    L: ["Low", "Works reliably, no special conditions.", "high"],
    H: ["High", "Needs conditions the attacker does not control (a race, a specific configuration).", "low"] } },
  AT: { name: "Attack requirements", values: {
    N: ["None", "No deployment condition is needed.", "high"],
    P: ["Present", "Only works under specific deployment conditions.", "low"] } },
  PR: { name: "Privileges required", values: {
    N: ["None", "No login needed.", "high"],
    L: ["Low", "Any ordinary account is enough.", "medium"],
    H: ["High", "Needs an administrator account.", "low"] } },
  UI: { name: "User interaction", values: {
    N: ["None", "Nobody has to click anything.", "high"],
    R: ["Required", "A user must do something (open a link, a file).", "low"],
    P: ["Passive", "A user must be present, without doing anything unusual.", "medium"],
    A: ["Active", "A user must take a deliberate action.", "low"] } },
  S: { name: "Scope", values: {
    U: ["Unchanged", "The damage stays inside the vulnerable component.", "low"],
    C: ["Changed", "The damage reaches beyond the component (the host, other tenants).", "high"] } },
  C: { name: "Confidentiality", values: { H: ["High", "All data the component can read can leak.", "high"], L: ["Low", "Some data can leak.", "medium"], N: ["None", "No data leaks.", "low"] } },
  I: { name: "Integrity", values: { H: ["High", "An attacker can change any data the component can write.", "high"], L: ["Low", "Some data can be changed.", "medium"], N: ["None", "Nothing can be changed.", "low"] } },
  A: { name: "Availability", values: { H: ["High", "The component can be made fully unavailable.", "high"], L: ["Low", "Performance can be degraded.", "medium"], N: ["None", "No effect on availability.", "low"] } },
};
// CVSS 4.0 names impact on the vulnerable system V* and on others S*.
for (const [k, base] of [["VC", "C"], ["VI", "I"], ["VA", "A"], ["SC", "C"], ["SI", "I"], ["SA", "A"]] as const) {
  DEFS[k] = { name: `${DEFS[base].name} (${k[0] === "V" ? "this system" : "other systems"})`, values: DEFS[base].values };
}

const ORDER = ["AV", "AC", "AT", "PR", "UI", "S", "C", "I", "A", "VC", "VI", "VA", "SC", "SI", "SA"];

/** CVSS 3.1's Roundup: the smallest number with one decimal that is not below x. */
export function roundUp(x: number): number {
  const n = Math.round(x * 100000);
  return n % 10000 === 0 ? n / 100000 : (Math.floor(n / 10000) + 1) / 10;
}

export function severityOf(score: number): string {
  if (score === 0) return "None";
  if (score < 4) return "Low";
  if (score < 7) return "Medium";
  if (score < 9) return "High";
  return "Critical";
}

function score31(v: Record<string, string>): number | null {
  const need = ["AV", "AC", "PR", "UI", "S", "C", "I", "A"];
  if (need.some((k) => !v[k])) return null;
  const cia = (x: string) => (x === "H" ? 0.56 : x === "L" ? 0.22 : 0);
  const changed = v.S === "C";
  const iss = 1 - (1 - cia(v.C)) * (1 - cia(v.I)) * (1 - cia(v.A));
  const impact = changed ? 7.52 * (iss - 0.029) - 3.25 * Math.pow(iss - 0.02, 15) : 6.42 * iss;
  const av = ({ N: 0.85, A: 0.62, L: 0.55, P: 0.2 } as Record<string, number>)[v.AV];
  const ac = v.AC === "L" ? 0.77 : 0.44;
  const pr = v.PR === "N" ? 0.85 : v.PR === "L" ? (changed ? 0.68 : 0.62) : changed ? 0.5 : 0.27;
  const ui = v.UI === "N" ? 0.85 : 0.62;
  if (av === undefined) return null;
  const exploitability = 8.22 * av * ac * pr * ui;
  if (impact <= 0) return 0;
  return roundUp(Math.min((changed ? 1.08 : 1) * (impact + exploitability), 10));
}

/** Reads a CVSS 3.x or 4.0 vector; the score is computed for 3.x only. */
export function decodeCvss(vector: string): CvssDecoded | null {
  const m = /^CVSS:(\d\.\d)\/(.+)$/.exec(vector.trim());
  if (!m) return null;
  const values: Record<string, string> = {};
  for (const part of m[2].split("/")) {
    const [k, val] = part.split(":");
    if (k && val) values[k] = val;
  }
  const metrics: CvssMetric[] = [];
  for (const key of ORDER) {
    const def = DEFS[key], val = values[key];
    const known = def && val ? def.values[val] : undefined;
    if (known) metrics.push({ key, name: def.name, value: known[0], meaning: known[1], risk: known[2] });
  }
  if (!metrics.length) return null;
  const score = m[1].startsWith("3") ? score31(values) : null;
  return { version: m[1], metrics, score, severity: score === null ? "" : severityOf(score), values };
}

const CWE: Record<string, string> = {
  "CWE-20": "Improper input validation", "CWE-22": "Path traversal", "CWE-77": "Command injection", "CWE-78": "OS command injection",
  "CWE-79": "Cross-site scripting", "CWE-89": "SQL injection", "CWE-94": "Code injection", "CWE-119": "Memory buffer overflow",
  "CWE-120": "Classic buffer overflow", "CWE-125": "Out-of-bounds read", "CWE-190": "Integer overflow", "CWE-200": "Information exposure",
  "CWE-269": "Improper privilege management", "CWE-276": "Incorrect default permissions", "CWE-287": "Improper authentication",
  "CWE-295": "Improper certificate validation", "CWE-306": "Missing authentication", "CWE-352": "Cross-site request forgery",
  "CWE-362": "Race condition", "CWE-400": "Uncontrolled resource consumption", "CWE-401": "Memory leak", "CWE-416": "Use after free",
  "CWE-434": "Unrestricted file upload", "CWE-476": "NULL pointer dereference", "CWE-502": "Deserialization of untrusted data",
  "CWE-601": "Open redirect", "CWE-611": "XML external entity (XXE)", "CWE-617": "Reachable assertion", "CWE-639": "Authorization bypass via user-controlled key",
  "CWE-670": "Always-incorrect control flow", "CWE-674": "Uncontrolled recursion", "CWE-770": "Allocation without limits",
  "CWE-787": "Out-of-bounds write", "CWE-798": "Hard-coded credentials", "CWE-834": "Excessive iteration", "CWE-835": "Infinite loop",
  "CWE-862": "Missing authorization", "CWE-863": "Incorrect authorization", "CWE-918": "Server-side request forgery (SSRF)",
  "CWE-1321": "Prototype pollution", "CWE-1333": "Inefficient regular expression (ReDoS)",
};
export const cweName = (id: string) => CWE[id.toUpperCase()] ?? "";

export type Urgency = { level: "now" | "soon" | "plan"; label: string; why: string[] };

/** How soon to act: exploitation in the wild first, then its likelihood, then reach and severity. */
export function urgencyOf(input: { kev?: boolean; epss?: number; score?: number | null; severity?: string; vector?: Record<string, string> }): Urgency {
  const why: string[] = [];
  const v = input.vector ?? {};
  const remote = v.AV === "N" && (v.PR === "N" || !v.PR) && (v.UI === "N" || !v.UI);
  const sev = (input.severity ?? "").toLowerCase();
  const score = input.score ?? (sev === "critical" ? 9 : sev === "high" ? 7 : sev === "medium" ? 5 : sev === "low" ? 2 : null);
  if (input.kev) why.push("CISA lists it as exploited in the wild");
  if (input.epss !== undefined && input.epss >= 0.1) why.push(`${pct(input.epss)} chance of exploitation in the next 30 days (EPSS)`);
  if (remote) why.push("exploitable over the network without login or user action");
  if (score !== null && score >= 9) why.push(`critical severity (${score.toFixed(1)})`);
  if (input.kev || (input.epss ?? 0) >= 0.1 || (remote && score !== null && score >= 9)) return { level: "now", label: "Fix now", why };
  if (score !== null && score >= 7) why.push(`high severity (${score.toFixed(1)})`);
  if ((input.epss ?? 0) >= 0.01) why.push(`${pct(input.epss ?? 0)} chance of exploitation in 30 days (EPSS)`);
  if ((score !== null && score >= 7) || (input.epss ?? 0) >= 0.01) return { level: "soon", label: "Fix this sprint", why };
  if (input.epss !== undefined) why.push(`low chance of exploitation (${pct(input.epss)} in 30 days)`);
  if (v.AV === "L" || v.AV === "P") why.push("needs local or physical access");
  if (!why.length) why.push("no sign of exploitation and no high severity");
  return { level: "plan", label: "Plan with regular updates", why };
}

export function pct(p: number): string {
  if (p >= 0.1) return `${Math.round(p * 100)}%`;
  if (p >= 0.001) return `${(p * 100).toFixed(1)}%`;
  return "<0.1%";
}

/** Controls that narrow exposure while no fixed version exists, chosen from the vector. */
export function compensatingControls(v: Record<string, string>): string[] {
  const out: string[] = [];
  const ci = (k: string) => v[k] ?? v[`V${k}`];
  if (v.AV === "N") {
    out.push("Keep the affected workloads off the internet: restrict ingress with a NetworkPolicy to the callers that need them, and put public ones behind the WAF.");
    if (v.PR === "N") out.push("No login is needed to exploit it: require authentication in front of the service (gateway, ingress auth) where you can.");
  } else if (v.AV === "A") {
    out.push("Exploitable only from the same network: isolate the pods with a default-deny NetworkPolicy and allow only known peers.");
  } else if (v.AV === "L") {
    out.push("Needs code already running inside: remove shells and debug tools from the image, block kubectl exec for most people, run as non-root with a read-only root filesystem.");
  } else if (v.AV === "P") {
    out.push("Needs physical access: low priority for containers.");
  }
  if (v.UI === "R" || v.UI === "A" || v.UI === "P") out.push("A user has to act: it matters mostly for software that opens user-supplied files or links.");
  if (v.S === "C" || v.SC === "H" || v.SI === "H") out.push("It can escape the component: drop all Linux capabilities, keep the default seccomp profile, never run privileged, and do not mount the host's filesystem or Docker socket.");
  if (ci("A") === "H" && ci("C") !== "H" && ci("I") !== "H") out.push("The impact is denial of service: set CPU and memory limits, run more than one replica, and rate-limit requests at the ingress.");
  if (ci("C") === "H") out.push("Data can leak: make sure the pod mounts only the secrets it needs, and rotate them after patching if exposure is suspected.");
  if (ci("I") === "H") out.push("Data can be changed: mount volumes read-only where possible and keep the service account's RBAC minimal.");
  if (!out.length) out.push("Watch the advisories for a fixed version and limit who can reach the workloads.");
  return out;
}
