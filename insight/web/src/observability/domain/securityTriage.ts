import type { ObsCatalogService, ObsFindingDecision, ObsImageRisk, ObsPlacement, ObsPriorityVuln, ObsScanners } from "../api/observability.ts";

/** The server's finding key: kind|namespace|workload|id (FindingKey in the API). */
export const findingKey = (kind: "control" | "vuln" | "signal", namespace: string, workload: string, id: string) => `${kind}|${namespace}|${workload}|${id}`;

/** Every workload finding behind the chosen vulnerabilities: one decision covers each workload that runs them. */
export function vulnKeys(vulns: ObsPriorityVuln[]): string[] {
  const keys = new Set<string>();
  for (const v of vulns) for (const p of v.workloads) keys.add(findingKey("vuln", p.namespace, p.workload, v.id));
  return [...keys];
}

/** The teams owning the workloads, from catalog entries whose service is named like the workload in the same namespace. */
export function ownersOf(workloads: Pick<ObsPlacement, "namespace" | "workload">[], services: ObsCatalogService[], teams: Map<string, string>): string[] {
  const owners = new Set<string>();
  for (const p of workloads) {
    const entry = services.find((s) => s.team_id && s.service === p.workload && (!s.namespace || s.namespace === p.namespace));
    if (entry) owners.add(teams.get(entry.team_id) ?? entry.team_id);
  }
  return [...owners].sort();
}

/**
 * When the hub's CVE matcher stopped: its results age out of every read after
 * 25 minutes, so a stopped matcher reads as "not scanned" unless its last match
 * (kept 30 days) says otherwise. Null while it matches.
 */
export function matcherStopped(s: ObsScanners | undefined, now = Date.now()): { at: string; days: number } | null {
  if (!s) return null;
  const at = s.matched_at ?? s.last_match_at ?? null;
  if (!at || now - Date.parse(at) <= 2 * 3600_000) return null;
  return { at, days: Math.floor((now - Date.parse(at)) / 86400_000) };
}

const dayMonth = (at: string) => new Date(at).toLocaleDateString("en-GB", { day: "numeric", month: "short" });

/** Why the results may be old or missing: a stopped matcher, the advisory database or the last image match. */
export function feedWarning(s: ObsScanners | undefined, now = Date.now()): string {
  const stopped = matcherStopped(s, now);
  if (stopped && !s?.matched_at) return `The hub's CVE matcher last ran on ${dayMonth(stopped.at)}${stopped.days ? ` (${stopped.days} day${stopped.days === 1 ? "" : "s"} ago)` : ""}, so image vulnerabilities are missing here until it runs again.`;
  if (!s || !s.images) return "";
  const hours = (at: string | null) => (at ? (now - Date.parse(at)) / 3600_000 : Infinity);
  const db = hours(s.vulndb_at);
  const matched = hours(s.matched_at);
  if (db > 48) return s.vulndb_at ? `The vulnerability database was last updated ${Math.round(db / 24)} days ago, so newly published vulnerabilities are missing from these results.` : "The vulnerability database's age is not reported, so these results may miss newly published vulnerabilities.";
  if (s.matched_at && matched > 2) return `Images were last matched against the database ${Math.round(matched)} hours ago; new findings appear after the next match.`;
  return "";
}

const DAY = 86400_000;

/** Accepted risks whose window ends within the given days (already ended first). */
export function expiringSoon(decisions: ObsFindingDecision[], now = Date.now(), days = 14): ObsFindingDecision[] {
  return decisions
    .filter((d) => d.status === "accepted" && d.expires_at && Date.parse(d.expires_at) - now <= days * DAY)
    .sort((a, b) => Date.parse(a.expires_at!) - Date.parse(b.expires_at!));
}

/** Splits a key back into its parts for display. */
export function keyParts(key: string): { kind: string; namespace: string; workload: string; id: string } {
  const [kind = "", namespace = "", workload = "", ...rest] = key.split("|");
  return { kind, namespace, workload, id: rest.join("|") };
}

const cell = (value: string | number) => {
  const text = String(value);
  // A leading = + - @ would run as a formula in a spreadsheet.
  const safe = /^[=+\-@\t\r]/.test(text) ? `'${text}` : text;
  return /[",\n\r]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
};

export const toCsv = (rows: Array<Array<string | number>>) => rows.map((r) => r.map(cell).join(",")).join("\r\n") + "\r\n";

const where = (ws: Pick<ObsPlacement, "namespace" | "workload">[]) => [...new Set(ws.map((p) => `${p.namespace}/${p.workload}`))].join(" ");

export function fixFirstCsv(vulns: ObsPriorityVuln[]): string {
  return toCsv([
    ["rank", "vulnerability", "severity", "package", "installed", "fixed_in", "known_exploited", "epss", "exposed", "reasons", "images", "workloads"],
    ...vulns.map((v, i) => [i + 1, v.id, v.severity, v.package, v.version, v.fixed, v.kev ? "yes" : "", v.epss ? v.epss.probability.toFixed(4) : "", v.exposed ?? "", v.reasons.join("; "), v.images, where(v.workloads)]),
  ]);
}

export function imagesCsv(images: ObsImageRisk[]): string {
  return toCsv([
    ["image", "tag", "containers", "critical", "high", "medium", "low", "fixable", "known_exploited", "exposed", "upgrades", "workloads"],
    ...images.map((img) => [img.image_id, img.tag, img.containers.join(" "), img.counts.critical, img.counts.high, img.counts.medium, img.counts.low, img.fixable, img.known_exploited, img.exposed ?? "",
      img.upgrades.map((u) => `${u.package} ${u.from}->${u.to}`).join("; "), where(img.workloads)]),
  ]);
}

/** What a new incident carries for one vulnerability. */
export function vulnIncident(v: ObsPriorityVuln, owners: string[]): { service: string; title: string; detail: string; issueType: string } {
  const workloads = where(v.workloads);
  return {
    service: v.workloads[0]?.workload ?? v.package,
    title: `${v.id} (${v.severity}) in ${v.package} ${v.version}`,
    detail: [
      `Vulnerability: ${v.id}, ${v.severity}${v.kev ? ", known exploited (CISA KEV)" : ""}${v.epss ? `, EPSS ${(v.epss.probability * 100).toFixed(1)}%` : ""}`,
      `Package: ${v.package} ${v.version}${v.fixed ? `, fixed in ${v.fixed}` : ", no fix yet"}`,
      v.exposed ? `Exposure: ${v.exposed === "internet" ? "reachable from the internet" : "behind an ingress"}` : "",
      `Runs in: ${workloads}`,
      owners.length ? `Owner: ${owners.join(", ")}` : "",
      `Why now: ${v.reasons.join("; ")}`,
    ].filter(Boolean).join("\n"),
    issueType: "Security",
  };
}

/** Saves text as a file in the browser. */
export function download(name: string, text: string, type = "text/csv;charset=utf-8") {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
