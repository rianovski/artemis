// Host groups (phase 18): VMs and Windows Servers enrolled with a hosts token.
import type { ObsAgentCluster, ObsWorkspace } from "../api/observability.ts";

export function isHostGroup(c: ObsAgentCluster): boolean {
  return c.platform === "hosts";
}

/** Linux `--apm` value: `unit=language` pairs, only the characters a unit name and a language use. */
export function linuxApmValue(text: string): string {
  return text.split(/[\s,]+/).map((p) => p.trim()).filter((p) => /^[A-Za-z0-9@._:-]+=(java|nodejs|python|dotnet)$/.test(p)).join(",");
}

const linuxApm = (apm: string) => (linuxApmValue(apm) ? ` --apm ${linuxApmValue(apm)}` : "");
const windowsApm = (apm: string) => (apm === "all" ? " -Apm all" : "");

export function linuxOfflineCommand(group: string, token: string, project: string, env: string, version: string, apm = ""): string {
  return [
    "mkdir -p artemis-sensor && \\",
    `  tar -xzf artemis-sensor-linux-${version || "<version>"}.tar.gz -C artemis-sensor && \\`,
    `  sudo ./artemis-sensor/install.sh --cluster ${group} --project ${project || group} --env ${env} \\`,
    `  --token ${token}${linuxApm(apm)}`,
  ].join("\n");
}

export function windowsOfflineCommand(group: string, token: string, project: string, env: string, version: string, apm = ""): string {
  return [
    "# PowerShell as Administrator. tar.exe ships with Windows Server 2019 and later; on 2016 extract with 7-Zip.",
    "New-Item -ItemType Directory -Force artemis-sensor | Out-Null",
    `tar -xzf artemis-sensor-windows-${version || "<version>"}.tar.gz -C artemis-sensor`,
    `powershell -ExecutionPolicy Bypass -File .\\artemis-sensor\\install.ps1 -Group ${group} -Project ${project || group} -Env ${env} -Token ${token}${windowsApm(apm)}`,
  ].join("\n");
}


// One line per host (the package downloads with the same token): what the
// Add hosts dialog shows first. `origin` is where Artemis Insight is served.
export function linuxInstallCommand(origin: string, group: string, token: string, project: string, env: string, apm = ""): string {
  return `curl -fsSL ${origin}/api/public/artemis/install.sh | sudo sh -s -- --token ${token} --cluster ${group} --project ${project || group} --env ${env}${linuxApm(apm)}`;
}

export function windowsInstallCommand(origin: string, group: string, token: string, project: string, env: string, apm = ""): string {
  return [
    "# PowerShell as Administrator (Windows Server 2016 or later).",
    `& ([scriptblock]::Create((irm ${origin}/api/public/artemis/install.ps1))) -Token ${token} -Group ${group} -Project ${project || group} -Env ${env}${windowsApm(apm)}`,
  ].join("\n");
}

export type ApmPlatform = "kubernetes" | "linux" | "windows";
export const APM_PLATFORMS: ReadonlyArray<readonly [ApmPlatform, string]> = [["kubernetes", "Kubernetes"], ["linux", "Linux"], ["windows", "Windows"]];

/** A host group is Windows when any of its servers runs Windows, otherwise Linux. */
export function hostGroupOs(c: ObsAgentCluster): "linux" | "windows" {
  return (c.hosts ?? []).some((h) => h.os === "windows") ? "windows" : "linux";
}

/** The APM tab's clusters by platform: Kubernetes clusters, and the running Linux and Windows host groups. */
export function apmByPlatform(clusters: ObsAgentCluster[]): Record<ApmPlatform, ObsAgentCluster[]> {
  const out: Record<ApmPlatform, ObsAgentCluster[]> = { kubernetes: [], linux: [], windows: [] };
  for (const c of clusters) {
    if (!isHostGroup(c)) out.kubernetes.push(c);
    else if (c.desired_state === "run") out[hostGroupOs(c)].push(c);
  }
  return out;
}

/** The platform to open: the one asked for, else the first that has anything, else Kubernetes. */
export function apmPlatformFor(asked: string | null, groups: Record<ApmPlatform, ObsAgentCluster[]>): ApmPlatform {
  const known = APM_PLATFORMS.find(([p]) => p === asked)?.[0];
  if (known) return known;
  return APM_PLATFORMS.find(([p]) => groups[p].length > 0)?.[0] ?? "kubernetes";
}

/** The APM tab's workspace and project choice; 0 is all. */
export interface ApmScopeChoice { workspace: number; project: number }
/** Cluster → the namespaces in scope (null: all of it). null as a whole: no choice made, everything shows. */
export type ApmScope = Map<string, string[] | null> | null;

function entryPlatform(w: ObsWorkspace): ApmPlatform | "hosts" {
  return !w.platform ? "kubernetes" : w.platform;
}

/** Workspaces that hold a project, by name. */
export function apmWorkspaceOptions(list: ObsWorkspace[]): Array<{ id: number; name: string }> {
  const seen = new Map<number, string>();
  for (const w of list) if (w.workspace_id) seen.set(w.workspace_id, w.workspace_name || w.workspace_slug || `Workspace ${w.workspace_id}`);
  return [...seen].map(([id, name]) => ({ id, name })).sort((a, b) => a.name.localeCompare(b.name));
}

/** The chosen workspace's projects (all workspaces' when none is chosen) that run on this platform. */
export function apmProjectOptions(list: ObsWorkspace[], workspace: number, platform: ApmPlatform): Array<{ id: number; name: string }> {
  const seen = new Map<number, string>();
  for (const w of list) {
    if (!w.project_id || (workspace && w.workspace_id !== workspace)) continue;
    if (w.kind && w.kind !== "agent") continue;
    const p = entryPlatform(w);
    if (p !== platform && !(p === "hosts" && platform !== "kubernetes")) continue;
    seen.set(w.project_id, w.project_name || w.project);
  }
  return [...seen].map(([id, name]) => ({ id, name })).sort((a, b) => a.name.localeCompare(b.name));
}

/** What the choice keeps: each cluster's namespaces of the chosen projects; a project with no namespace keeps its whole cluster. */
export function apmScope(list: ObsWorkspace[], choice: ApmScopeChoice): ApmScope {
  if (!choice.workspace && !choice.project) return null;
  const out = new Map<string, string[] | null>();
  for (const w of list) {
    if (choice.workspace && w.workspace_id !== choice.workspace) continue;
    if (choice.project && w.project_id !== choice.project) continue;
    if (w.kind && w.kind !== "agent") continue;
    const had = out.get(w.cluster);
    if (had === null || !w.namespaces?.length) { out.set(w.cluster, null); continue; }
    out.set(w.cluster, [...new Set([...(had ?? []), ...w.namespaces])]);
  }
  return out;
}

export function inApmScope(scope: ApmScope, cluster: string): boolean {
  return !scope || scope.has(cluster);
}
