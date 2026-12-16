// Observability phase 17.0, line of code: the commit and repository a span
// ran, read from its resource. Same keys and checks as core-api's SourceOf:
// OpenTelemetry's `vcs.*` (set by the pipeline or the APM webhook), and the
// `git.*` names a Datadog tracer reports. A branch name is not a commit: a
// link to `main` would show code that did not run.
import type { ObsSourceRef } from "../api/observability.ts";

const COMMIT = /^[0-9a-f]{7,40}$/;

export function sourceOfResource(resource?: Record<string, string>): ObsSourceRef | null {
  if (!resource) return null;
  const pick = (...keys: string[]) => keys.map((k) => resource[k]?.trim()).find((v) => !!v) ?? "";
  const commit = pick("vcs.ref.head.revision", "vcs.repository.ref.revision", "git.commit.sha").toLowerCase();
  const repository = pick("vcs.repository.url.full", "git.repository_url", "git.repository.url").replace(/\.git$/, "");
  return COMMIT.test(commit) && repository ? { repository, commit } : null;
}

/** "a1b2c3d" from a commit, as Git shows it. */
export function shortCommit(commit: string): string {
  return commit.slice(0, 7);
}
