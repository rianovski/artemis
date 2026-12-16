import type { ObsIssueStatus, ObsMobileIssue } from "../api/observability.ts";

// Mobile phase M4: the page's rules for mobile issues, kept pure so they are
// tested. The grouping itself is core-api's (artemis/mobile_issues.go).

export const MOBILE_ISSUE_KINDS: Record<ObsMobileIssue["kind"], string> = { crash: "Crash", anr: "ANR", error: "Error" };

/** The headline: the exception type, else what kind of failure it is. */
export function mobileIssueTitle(issue: Pick<ObsMobileIssue, "type" | "kind">): string {
  return issue.type || MOBILE_ISSUE_KINDS[issue.kind] || "Issue";
}

export interface IssueBadge { text: string; tone: "bad" | "warn" | "info" }

/** "New in 2.4.1", "Regressed in 2.5.0", the SDK being the cause. */
export function mobileIssueBadges(issue: Pick<ObsMobileIssue, "new_in" | "regressed_in" | "frame">): IssueBadge[] {
  const out: IssueBadge[] = [];
  if (issue.regressed_in) out.push({ text: `Regressed in ${issue.regressed_in}`, tone: "bad" });
  if (issue.new_in) out.push({ text: `New in ${issue.new_in}`, tone: "warn" });
  if (/^(ArtemisMobile\.|com\.example\.artemis\.)/.test(issue.frame)) out.push({ text: "In the Artemis SDK", tone: "info" });
  return out;
}

/** Open, ignored and resolved issues, as the status tabs count them. */
export function mobileIssueCounts(issues: Pick<ObsMobileIssue, "status">[]): Record<ObsIssueStatus, number> {
  const out: Record<ObsIssueStatus, number> = { open: 0, ignored: 0, resolved: 0 };
  for (const i of issues) out[i.status] = (out[i.status] ?? 0) + 1;
  return out;
}

/** Biggest first by people when an app names them, else by sessions, then occurrences. */
export function sortMobileIssues<T extends Pick<ObsMobileIssue, "users" | "sessions" | "count" | "id">>(issues: T[]): T[] {
  return [...issues].sort((a, b) => (b.users ?? -1) - (a.users ?? -1) || b.sessions - a.sessions || b.count - a.count || a.id.localeCompare(b.id));
}

/** An absolute range of minutes either side of a moment, for the backend's errors then. */
export function aroundRange(iso: string, minutes = 5): string {
  const at = Math.floor(new Date(iso).getTime() / 1000);
  return `abs:${at - minutes * 60}-${at + minutes * 60}`;
}

/** What Create incident and Investigate start from. */
export function mobileIssueSeed(issue: ObsMobileIssue): { service: string; title: string; detail: string; issueType: string } {
  const title = `${issue.app}: ${mobileIssueTitle(issue)}${issue.message ? ` – ${issue.message}` : ""}`.slice(0, 255);
  const detail = [
    `${MOBILE_ISSUE_KINDS[issue.kind]} in the mobile app ${issue.app}: ${issue.count} times in ${issue.sessions} sessions${issue.users !== null ? `, ${issue.users} people` : ""}.`,
    issue.frame && `Where: ${issue.frame}`,
    issue.message && `Message: ${issue.message}`,
    `Versions: first seen in ${issue.first_version || "unknown"}, latest ${issue.latest_version || "unknown"}.`,
    issue.regressed_in && `Came back after it was resolved, in ${issue.regressed_in}.`,
  ].filter(Boolean).join("\n");
  return { service: issue.app, title, detail, issueType: "Errors" };
}
