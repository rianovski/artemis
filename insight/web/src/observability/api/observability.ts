import { apiBlob, apiRequest } from "./http.ts";
import type { ListPageInfo, TraceSampleInfo } from "../domain/listPages.ts";
import type { ReplaySegmentData } from "../domain/mobileReplay.ts";

// Observability (core-api internal/artemis): services, latency, errors and
// workloads of the Artemis workspaces (cluster/project) the caller's team was
// granted. Read-only; administrators also manage the grants.

const BASE = "/api/v1/observability";
const whereOf = (where?: { since: number; until: number }): Record<string, string> =>
  where && Number.isFinite(where.since) && Number.isFinite(where.until) && where.until >= where.since ? { since: String(Math.floor(where.since)), until: String(Math.ceil(where.until)) } : {};

export interface ObsWorkspace {
  /** Copied from the list's answer, for the mobile install guide. */
  mobile_intake?: string;
  cluster: string;
  project: string;
  namespaces: string[];
  pods: number;
  services: number;
  hosts: number;
  /** A project an administrator created; false for a reporting pair in no project (administrators only). */
  registered?: boolean;
  /** Whether the stores hold data for it now. A registered project can be listed before it sends anything. */
  reporting?: boolean;
  project_id?: number;
  project_name?: string;
  kind?: ObsProjectKind;
  /** Where a cluster project's agent runs: absent for Kubernetes; "hosts" for a group of both OSes or none yet. */
  platform?: ObsHostPlatform | "hosts";
  workspace_id?: number;
  workspace_slug?: string;
  workspace_name?: string;
}

// --- Workspaces and projects (docs/OBSERVABILITY_WORKSPACES_PLAN.md) ---

export type ObsProjectKind = "agent" | "mobile" | "web" | "azure";
/** A cluster project that is a group of hosts: what they run. */
export type ObsHostPlatform = "linux" | "windows";

export interface ObsProject {
  id: number;
  workspace_id: number;
  kind: ObsProjectKind;
  name: string;
  cluster: string;
  project: string;
  created_by: string;
  created_at: string;
  /** The sites (scheme://host[:port]) of a web project, or of a cluster project that takes its frontends' RUM. */
  origins?: string[];
  /** A mobile, web or cluster project's app keys, never the key itself. */
  keys?: ObsAppKey[];
  /** A mobile or web project's own settings. */
  settings?: ObsMobileSettings;
  /** The namespaces a cluster project holds in its cluster (a namespace's own label wins). */
  namespaces?: string[];
  /** A cluster project of Linux VMs or Windows Servers; empty for Kubernetes. */
  platform?: ObsHostPlatform | "";
}

export interface ObsMobileJourneyDef { key: string; name: string; steps: Array<{ name: string; operations: string[] }> }
export interface ObsMobileRemoteConfig {
  disabled?: boolean; session_sample_rate?: number; replay_sample_rate?: number; mask_all_text?: boolean;
  batch_interval_seconds?: number; first_party_hosts?: string[]; endpoints?: string[];
}
export interface ObsMobileVitalBand { good?: number; poor?: number }
export interface ObsMobileSettings {
  hash_user_ids?: boolean; journeys?: ObsMobileJourneyDef[]; r8_project?: string; config?: ObsMobileRemoteConfig;
  /** An app's own good/poor thresholds per vital; an absent value keeps the default. */
  vital_bands?: Record<string, ObsMobileVitalBand>;
}

export interface ObsAppKey {
  id: number;
  project_id: number;
  hint: string;
  /** The app the key is for: "web" or "mobile" (a cluster project holds both). */
  kind?: "web" | "mobile";
  created_by: string;
  created_at: string;
  expires_at?: string;
  revoked_at?: string;
}

/** Whether the hub runs the current list of apps and keys. */
export interface ObsHubApps {
  revision: string;
  applied_revision: string;
  last_seen_at: string | null;
}

export interface ObsRegisteredWorkspace {
  id: number;
  slug: string;
  name: string;
  created_by: string;
  created_at: string;
  projects: ObsProject[];
  teams: { team_id: string; granted_by: string; granted_at: string }[];
}

export interface ObsRegistry {
  workspaces: ObsRegisteredWorkspace[];
  /** Pairs that report data but belong to no project. */
  unassigned: ObsWorkspace[];
  kinds: ObsProjectKind[];
  hub_apps?: ObsHubApps;
  /** The mobile vitals with their default bands (for the settings form). */
  vitals?: ObsMobileVitalDef[];
  /** Only in the answer that made a key: shown once, never stored by the page. */
  key?: string;
  /** Per cluster with a cluster project: the namespaces its agents see, with each one's own project label. */
  cluster_namespaces?: Record<string, ObsReportedNamespace[]>;
}

export interface ObsProjectInput {
  workspace_id: number;
  kind: ObsProjectKind;
  name: string;
  cluster?: string;
  project?: string;
  origins?: string[];
  /** What a cluster project covers; none is the whole cluster (or its rest). */
  namespaces?: string[];
  /** A group of Linux VMs or Windows Servers instead of a Kubernetes cluster. */
  platform?: ObsHostPlatform;
}

export interface ObsWorkspaces {
  workspaces: ObsWorkspace[];
  ranges: string[];
  can_manage: boolean;
  /** The opt-in observability:siem permission (administrators always). */
  can_siem?: boolean;
  /** The public address mobile apps send to (not web RUM). */
  mobile_intake?: string;
}

// --- SIEM (phase S0): security signals and their triage ---

export interface ObsSiemRule { id: string; title: string; severity: string; tactic: string; technique_id: string; technique: string; what: string; why: string; check: string[]; contain: string[]; benign: string }
export interface ObsNameCount { name: string; count: number }
export interface ObsSiemSample { time: string; pod: string; node: string; binary: string; parent: string; line?: string }
export type ObsSiemStatus = "open" | "review" | "closed";
export type ObsSiemResolution = "" | "true_positive" | "false_positive" | "benign";
export interface ObsSiemSignal {
  id: number; cluster: string; namespace: string; workload: string; rule: string; title: string; severity: string;
  tactic: string; technique_id: string; technique: string;
  status: ObsSiemStatus; resolution: ObsSiemResolution; assignee: string; suppressed_until: string | null;
  first_seen: string; last_seen: string; matches: number; suppressed_matches: number;
  entities: { pods: ObsNameCount[]; nodes: ObsNameCount[]; binaries: ObsNameCount[]; parents: ObsNameCount[]; users?: ObsNameCount[]; ips?: ObsNameCount[]; paths?: ObsNameCount[] };
  samples?: ObsSiemSample[]; updated_at: string;
}
export interface ObsSiemEvent { at: string; actor: string; kind: "created" | "status" | "assign" | "note" | "suppress"; detail: string }
export interface ObsSiemSignals {
  workspace: { cluster: string; project: string }; range: string; generated_at: string; ingested_until: string | null; signals: ObsSiemSignal[]; rules: ObsSiemRule[];
  /** Detections per severity, by agents and by detection rules. */
  trend: ObsSeries[];
  /** What could not be counted: "agents", "rules". */
  trend_missing?: string[];
  /** Rules found something before their detections were counted by time, so it is not on the chart. */
  trend_rules_uncounted?: boolean;
  /** When that counting began; unset before the first one. */
  trend_rules_from?: string;
}
/** Signals joined into intrusions: which target followed which, and what shows it. */
export interface ObsSiemPathTarget { key: string; kind: "workload" | "host" | "database" | "cloud"; namespace: string; name: string; severity: string; from: string; to: string; signals: number[] }
export interface ObsSiemPathMove { from: string; to: string; evidence: "login" | "node" | "machine" | "source" | "account" | "flow" | string; detail: string; at: string }
export interface ObsSiemPath { severity: string; from: string; to: string; sources: string[]; targets: ObsSiemPathTarget[]; moves: ObsSiemPathMove[] }
export interface ObsSiemPaths { workspace: { cluster: string; project: string }; range: string; generated_at: string; paths: ObsSiemPath[]; signals: ObsSiemSignal[]; alone: number; missing: string[]; cut: boolean }
export interface ObsSiemSignalDetail { signal: ObsSiemSignal; rule: ObsSiemRule; events: ObsSiemEvent[]; related: ObsSiemSignal[] }
// SIEM phase S1: detection rules over the hub's logs and metrics.
export interface ObsSiemSource { id: string; label: string; scope: "workload" | "host" | "database" | string; heavy: boolean; custom: boolean }
export interface ObsSiemDetectionRule extends ObsSiemRule {
  kind: "threshold" | "new_value" | "sequence" | "correlation" | "volume" | "drift" | string; source: string; query?: string;
  window_minutes: number; threshold: number; logic: string; default_on: boolean; built_in: boolean;
  cluster?: string; project?: string; created_by?: string; updated_by?: string; updated_at?: string;
}
export interface ObsSiemRuleState { rule: string; last_run?: string; last_ok?: string; last_error?: string; failures: number; paused_until?: string; duration_ms: number; signals: number }
export interface ObsSiemRuleRow extends ObsSiemDetectionRule { source_label: string; enabled: boolean; state?: ObsSiemRuleState; open_signals: number; signals_24h: number }
export interface ObsSiemAgentRuleRow extends ObsSiemRule { open_signals: number; signals_24h: number }
export interface ObsSiemRulesPage { workspace: { cluster: string; project: string }; generated_at: string; can_edit: boolean; sources: ObsSiemSource[]; tactics: string[]; windows: number[]; rules: ObsSiemRuleRow[]; /** What the agents watch for on their own; an older server leaves it out. */ agent_rules?: ObsSiemAgentRuleRow[] }
/** What a custom rule is made of: the editor's fields. */
export interface ObsSiemRuleDraft { id?: string; title: string; severity: string; source: string; query: string; window_minutes: number; threshold: number; tactic: string; technique_id: string; technique: string; what: string }
export interface ObsSiemRuleTest { range: string; windows: number; signals: number; matches: number; targets: ObsNameCount[]; samples: ObsSiemSample[]; took_ms: number }
export type ObsSiemChange =
  | { id: number; action: "status"; status: ObsSiemStatus; resolution?: ObsSiemResolution; note?: string; suppress_days?: number; suppress_reason?: string }
  | { id: number; action: "assign"; assignee: "me" | "" }
  | { id: number; action: "note"; note: string };

export interface ObsPoint { t: number; v: number }
export interface ObsSeries { name: string; points: ObsPoint[] }

export interface ObsServiceRow {
  name: string;
  namespace: string;
  environment: string;
  rps: number | null;
  error_pct: number | null;
  p95_ms: number | null;
  /** An Azure App Service with no percentile: p95_ms holds its average response time. */
  latency_is_mean?: boolean;
  slo_error_ratio_1h: number | null;
  slo_slow_ratio_1h: number | null;
  /** False when the service runs in the workspace but answered no traced request in the range. */
  traced?: boolean;
  /** Its own calls out (client and producer spans) per second over the range; absent when none. */
  outbound_rps?: number | null;
  /** OpenTelemetry SDK language (telemetry.sdk.language) its traces report, else its busiest process's runtime or server (go, nginx, redis...). */
  language?: string;
  /** "application", "platform" or "job" (phase 15.0); absent from an older server. */
  kind?: ObsServiceKind;
  /** Set on a CronJob's row: the name its runs share, merged into this one row. */
  group?: string;
}
export type ObsServiceKind = "application" | "platform" | "job";

export interface ObsOverview {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  tiles: {
    services: number;
    rps: number | null;
    error_pct: number | null;
    worst_p95_ms: number | null;
    pods: number;
    pods_not_running: number;
    restarts: number;
    deployments_unavailable: number;
    probes_up: number;
    probes_down: number;
  };
  services: ObsServiceRow[];
  traffic: ObsSeries[];
  errors: ObsSeries[];
  /** Each service's p95 in ms, for the table's sparklines. */
  latency?: ObsSeries[];
}

export interface ObsEndpoint { name: string; rps: number | null; error_pct: number | null; p95_ms: number | null; prev_rps?: number | null; prev_error_pct?: number | null; prev_p95_ms?: number | null; requests?: number | null; errors?: number | null; total_s?: number | null; range_p95_ms?: number | null; long_poll?: boolean; long_poll_reason?: "name" | "shape"; probe?: boolean; health_check?: boolean; display_name?: string }
/** Scanner traffic taken out of the endpoint table (phase 15.0). */
export interface ObsProbeSummary { count: number; requests: number; top: string[] }
/** A client operation the agent could not name, shown by where it goes; never an address (phase 15.4). */
export interface ObsOutgoingOperation { name: string; display_name: string; peer: string; peer_kind: string; rps: number | null; p50_ms: number | null; p95_ms: number | null; long_poll?: boolean; long_poll_reason?: "name" | "shape" }
export interface ObsLatencyBucket { upper_ms: number | null; count: number }
/** What the other end of a call is (phase 15.2); never an address. */
export type ObsDependencyKind = "service" | "database" | "cache" | "queue" | "external" | "private" | "kubernetes" | "local" | "telemetry";
export interface ObsDependency { id?: string; system?: string; service: string; rps: number | null; error_pct: number | null; kind: ObsDependencyKind; via?: "public-address"; p95_ms?: number | null; rps_trend?: ObsSeries["points"]; error_trend?: ObsSeries["points"]; p95_trend?: ObsSeries["points"] }

/** Headline figures of a whole range (phase 15.3), for the delta against an earlier one. */
export interface ObsCompareStats { rps: number | null; error_pct: number | null; p95_ms: number | null; apdex: number | null }
export type ObsCompareMode = "day" | "week";
/** The range one day or week earlier, its points already moved forward to line up with the current ones. */
export interface ObsCompare {
  mode: ObsCompareMode; offset: "1d" | "7d";
  requests: ObsSeries[]; error_pct: ObsSeries[]; latency: ObsSeries[];
  current: ObsCompareStats; previous: ObsCompareStats;
}
/** Latency histogram over time: counts[i] requests took longer than bucket i-1 and at most buckets_ms[i] (null = no upper bound). */
export interface ObsHeatmap { buckets_ms: Array<number | null>; step_s: number; points: Array<{ t: number; counts: number[] }> }

export interface ObsServiceDetail {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  service: ObsServiceRow;
  requests: ObsSeries[];
  error_pct: ObsSeries[];
  latency: ObsSeries[];
  endpoints: ObsEndpoint[];
  latency_buckets?: ObsLatencyBucket[];
  upstream: ObsDependency[];
  downstream: ObsDependency[];
  probes?: ObsProbeSummary | null;
  /** Operations only the nodes call (kubelet probes), folded out of the table and out of latency and errors. */
  health_checks?: ObsProbeSummary | null;
  outgoing_operations?: ObsOutgoingOperation[];
  /** Versions the service ran in the range, newest first (from the image its pods run). */
  deployments?: ObsServiceDeployment[];
  compare?: ObsCompare | null;
  heatmap?: ObsHeatmap | null;
  /** Parts still being read: their fields are empty until they land. */
  pending?: ObsServicePart[];
}
export type ObsServicePart = "charts" | "endpoints" | "dependencies" | "deployments" | "latency";

export interface ObsPod {
  namespace: string;
  pod: string;
  phase: string;
  cpu_cores: number | null;
  cpu_limit_cores: number | null;
  memory_bytes: number | null;
  memory_limit_bytes: number | null;
  restarts: number;
  node?: string;
  owner?: string;
  owner_kind?: string;
  /** The pod's container images, in container order. */
  images?: string[];
  /** Why it is not running as it should (ImagePullBackOff, Evicted, Unschedulable, OOMKilled…); absent when healthy. */
  reason?: string;
}

export interface ObsDeployment { namespace: string; name: string; desired: number; available: number; unavailable: number }

export interface ObsWorkloads {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  pods: ObsPod[];
  deployments: ObsDeployment[];
  cpu: ObsSeries[];
  memory: ObsSeries[];
  /** Every pod's series, named "namespace/pod", for the table's sparklines. */
  pod_cpu?: ObsSeries[];
  pod_memory?: ObsSeries[];
  /** Parts still being read: charts (all four series). */
  pending?: string[];
}

export type ObsNodeKind = ObsDependencyKind;
export type ObsNodeHealth = "ok" | "warn" | "critical" | "unknown";
export interface ObsMapNode { id: string; name: string; system: string; health: ObsNodeHealth; namespace?: string; kind: ObsNodeKind; rps: number | null; error_pct: number | null; p95_ms: number | null }
/** via "public-address": the calls left through a public address and came back in to this service. */
export interface ObsMapEdge { source: string; target: string; kind: ObsNodeKind; rps: number | null; error_pct: number | null; p95_ms: number | null; via?: "public-address" }
export interface ObsLinkedWorkload { namespace: string; name: string; kind: string; pods: number; running: number; desired: number | null; available: number | null }
export interface ObsLinkedPod { namespace: string; pod: string; node: string; phase: string; restarts: number; owner: string }
export interface ObsLinkedOperation { system: string; operation: string; table: string; calls_per_sec: number }
export interface ObsCatalogEntryRef { service: string; team_id: string; tier: string; repository_url: string; runbook_url: string; description: string }
/** A service's connections: the Linked panel (phase 15.2). */
export interface ObsServiceLinks {
  workspace: { cluster: string; project: string }; range: string; generated_at: string;
  service: ObsServiceDetail["service"];
  callers: ObsDependency[]; dependencies: ObsDependency[];
  workloads: ObsLinkedWorkload[]; pods: ObsLinkedPod[]; nodes: Array<{ node: string; pods: number }>; operations: ObsLinkedOperation[]; pending?: string[]; unavailable?: string[];
  catalog: ObsCatalogEntryRef | null;
}
export type ObsFindingSeverity = "critical" | "warning" | "info";
export interface ObsFindingTarget { type: "endpoint" | "trace" | "dependency" | "pod" | "service" | "error" | "version"; id?: string; name?: string; namespace?: string; search?: string }
/** One thing worth looking at on a service page (phase 15.1). */
export interface ObsFinding {
  id: string; severity: ObsFindingSeverity; kind: string; title: string; detail: string; evidence: string;
  target: ObsFindingTarget; trace?: ObsFindingTarget; started_at?: string;
}
export interface ObsStatusEndpoint { endpoint: string; display_name?: string; code: string; class: "4xx" | "5xx"; rps: number; requests: number }
export interface ObsApdex { score: number | null; satisfied: number; tolerating: number; total: number; t_ms: number; previous: number | null; series: Array<{ t: number; v: number }> }
/** What needs attention on a service, its status codes and its Apdex. */
export interface ObsServiceInsights {
  workspace: { cluster: string; project: string }; range: string; generated_at: string; service: string;
  findings: ObsFinding[];
  /** What was read, and what could not be (the page names the sources, never a cause). */
  checked: string[]; unavailable: string[];
  /** Sources still being read: they may still bring a finding. */
  pending?: string[];
  status_codes: { series: ObsSeries[]; capped: boolean; covered_from?: string } | null;
  top_status_endpoints: ObsStatusEndpoint[];
  apdex: ObsApdex | null;
}
export interface ObsServiceMap { workspace: { cluster: string; project: string }; range: string; generated_at: string; nodes: ObsMapNode[]; edges: ObsMapEdge[] }

/** Who runs a check: the agent's own probes, the managed Gatus, or a team's Gatus (read only). */
export type ObsProbeSource = "agent" | "gatus" | "external";
export interface ObsProbeLocation { location: string; up: boolean; duration_ms: number | null }
/** Why a check failed at one site: Gatus's failed conditions ("[STATUS] (503) < 400") and its errors. */
export interface ObsProbeFailure { location?: string; conditions: string[]; errors: string[]; at: string }
export interface ObsProbe {
  name: string;
  module: string;
  target: string;
  up: boolean | null;
  uptime_pct: number | null;
  duration_ms: number | null;
  http_status: number | null;
  cert_expires_in_days: number | null;
  source: ObsProbeSource;
  source_name?: string;
  group?: string;
  locations: ObsProbeLocation[];
  failing: ObsProbeFailure[];
  conditions?: string[];
  /** The managed check an external one becomes on Import. */
  import?: ObsSyntheticCheck;
  /** An external check's last runs, oldest first (it has no series in the range). */
  history?: Array<{ at: string; ok: boolean; duration_ms: number }>;
}
export interface ObsSynthetics { workspace: { cluster: string; project: string }; range: string; generated_at: string; probes: ObsProbe[]; duration: ObsSeries[]; success: ObsSeries[]; problems?: string[] }

/** A check added from Uptime Checks (phase 17.1b); its Gatus conditions follow from these fields. */
export interface ObsSyntheticCheck {
  id?: number;
  cluster: string;
  project: string;
  name: string;
  url: string;
  via_proxy?: boolean;
  interval_seconds: number;
  max_response_ms: number;
  /** [STATUS] < this; 0 for any status. */
  status_below: number;
  /** [CERTIFICATE_EXPIRATION] > this many days (https only); 0 for no check. */
  cert_min_days: number;
  created_by?: string;
  created_at?: string;
}
/** A Gatus a team runs, read only (phase 17.1c). The token never comes back. */
export interface ObsGatusSource { id: number; name: string; url: string; cluster: string; project: string; groups: string[]; has_token: boolean; created_by?: string; created_at: string }
export interface ObsGatusSourceInput { name: string; url: string; token: string; cluster: string; project: string; groups: string[] }
/** Phase 17.3d: a database monitored from a form. Passwords never come back. */
export type ObsDatabaseEngine = "postgres" | "mysql" | "mssql";
export interface ObsManagedDatabaseInput {
  cluster: string; project: string; name: string; engine: ObsDatabaseEngine;
  host: string; port: number; database: string; tls: boolean;
  /** With tls: verify the server's certificate and host name (public CA, or tls_ca). Off, TLS encrypts without verifying (AlloyDB, Cloud SQL). */
  tls_verify: boolean;
  /** With tls_verify: PEM of the CA that signed the server's certificate; empty for a public CA. */
  tls_ca: string;
  /** existing: a monitoring user the DBA made; admin: Artemis Insight sets artemis_monitor up with it once. */
  mode: "existing" | "admin"; username: string; password: string;
}
export interface ObsManagedDatabase {
  id: number; cluster: string; project: string; name: string; engine: ObsDatabaseEngine;
  host: string; port: number; database: string; tls: boolean; tls_verify: boolean; tls_ca?: string; username: string;
  /** Set while the one-time setup as this administrator has not been done. */
  admin_user: string;
  key_current: boolean;
  status: "waiting" | "ok" | "error" | string;
  message: string; checked_at: string | null; created_by: string; created_at: string;
}

export interface ObsSyntheticChecksState { checks: ObsSyntheticCheck[]; revision: string; applied_revision: string; sources: ObsGatusSource[] }

export interface ObsPostgres {
  instance: string;
  namespace: string;
  /** postgresql, mysql or mssql. */
  system?: string;
  up: boolean;
  connections: number | null;
  max_connections: number | null;
  tps: number | null;
  cache_hit_pct: number | null;
  locks: number | null;
  deadlocks: number | null;
  longest_tx_seconds: number | null;
  /** Sessions (MySQL: transactions) waiting on a lock now. */
  blocked?: number | null;
  /** From pg_stat_statements: queries per second and their average latency. */
  queries_per_sec?: number | null;
  avg_latency_ms?: number | null;
}
export interface ObsPgDatabase { instance: string; name: string; size_bytes: number | null; tps: number | null; rollback_pct: number | null }
export interface ObsStatement { instance: string; database: string; query_id: string; text: string; calls_per_sec: number | null; mean_ms: number | null; time_share_pct: number | null; rows_per_call: number | null }
/** Query Metrics (phase 11.8): a statement with its busy time per second and that time over the range. */
export interface ObsQueryMetric extends ObsStatement { time_ms_per_sec: number | null; trend: ObsPoint[] }
export interface ObsQueryMetrics { workspace: { cluster: string; project: string }; range: string; generated_at: string; queries: ObsQueryMetric[]; truncated: boolean }
export interface ObsRedis {
  instance: string;
  namespace: string;
  up: boolean;
  ops_per_sec: number | null;
  hit_pct: number | null;
  memory_bytes: number | null;
  max_memory_bytes: number | null;
  clients: number | null;
  evicted_per_sec: number | null;
}
export interface ObsDatabases {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  postgres: ObsPostgres[];
  pg_databases: ObsPgDatabase[];
  statements: ObsStatement[];
  redis: ObsRedis[];
  pg_tps: ObsSeries[];
  redis_ops: ObsSeries[];
  /** MySQL instances (phase 17.3b), same fields; tps and deadlocks are empty. */
  mysql?: ObsPostgres[];
  /** Each MySQL instance's statements per second. */
  mysql_qps?: ObsSeries[];
  /** SQL Server instances (phase 17.3c), same fields. */
  mssql?: ObsPostgres[];
  /** Each SQL Server instance's batch requests per second. */
  mssql_batches?: ObsSeries[];
}

export interface ObsRabbitQueue {
  instance: string;
  vhost: string;
  queue: string;
  ready: number | null;
  unacked: number | null;
  consumers: number | null;
  publish_per_sec: number | null;
  deliver_per_sec: number | null;
  redeliver_per_sec: number | null;
  oldest_age_seconds: number | null;
}
export interface ObsKafkaGroup { instance: string; group: string; topic: string; lag: number | null; members: number | null; produce_per_sec: number | null; consume_per_sec: number | null }
export interface ObsQueues { workspace: { cluster: string; project: string }; range: string; generated_at: string; rabbitmq: ObsRabbitQueue[]; kafka: ObsKafkaGroup[]; backlog: ObsSeries[]; lag: ObsSeries[] }

export interface ObsLogLine { time: string; service: string; level: string; namespace: string; pod: string; message: string; trace_id: string }
export interface ObsLogs extends ListPageInfo { workspace: { cluster: string; project: string }; range: string; generated_at: string; lines: ObsLogLine[]; truncated: boolean; volume: ObsSeries[]; volume_by_level?: boolean; volume_note?: string; services: string[]; /** Parts still being read: volume. */ pending?: string[] }
/** before: an earlier page's `from`, for the lines older than it. */
export interface ObsLogFilter { service?: string; level?: string; q?: string; trace_id?: string; live?: boolean; search?: string; before?: string }

export interface ObsTraceSummary {
  trace_id: string; root_service: string; root_name: string; root_missing?: boolean; start: string; duration_ms: number; matched_spans: number; spans?: number; errors?: number;
  /** The first matched span (the failing one on an error search): its name, route and HTTP status, when the server selected them. */
  span_name?: string; route?: string; status?: string;
}
/** An older API answered an empty search with traces: null; the pages read a list. */
const withTraceList = (body: ObsTraces): ObsTraces => ({ ...body, traces: body.traces ?? [] });

export interface ObsTraces extends TraceSampleInfo {
  workspace: { cluster: string; project: string }; range: string; generated_at: string; traces: ObsTraceSummary[];
  /** Failing traces left out of an error search: another tracer posting to its own agent. */
  tracer_noise?: number;
  /** Long-poll-only traces (Temporal task-queue polls, watches) were left out. */
  polls_hidden?: boolean;
}
export interface ObsSpanHit { trace_id: string; span_id: string; service: string; name: string; kind: string; status: string; start: string; duration_ms: number }
export interface ObsSpanHits extends TraceSampleInfo { range: string; generated_at: string; spans: ObsSpanHit[] }
export interface ObsFlowNode { id: string; name: string; kind: string; inferred: boolean; spans: number; errors: number; avg_ms: number }
export interface ObsFlowEdge { from: string; to: string; calls: number; traces: number; errors: number; avg_ms: number }
export interface ObsTraceCost { trace_id: string; spans: number; errors: number; services: Array<{ service: string; self_ms: number }> }
export interface ObsTraceFlow { range: string; generated_at: string; matched: number; sampled: number; nodes: ObsFlowNode[]; edges: ObsFlowEdge[]; traces: ObsTraceCost[] }
export interface ObsTraceFilter { service?: string; errors?: boolean; min_ms?: number; search?: string; /** List long-poll-only traces too (left out by default). */ polls?: boolean; /** A denser sample of the range: 1, then 2 (TraceSample.finer). */ round?: number }

export interface ObsSpanEvent { name: string; offset_ms: number; attributes: Record<string, string> }
export interface ObsSpan {
  id: string;
  parent_id: string;
  service: string;
  name: string;
  kind: string;
  start_ms: number;
  duration_ms: number;
  error: boolean;
  status_message: string;
  attributes: Record<string, string>;
  events: ObsSpanEvent[];
  depth: number;
  /** Where the span ran: service.version, deployment.environment.name, k8s.namespace.name, k8s.pod.name, k8s.node.name, k8s.container.name, telemetry.sdk.language. */
  resource?: Record<string, string>;
  /** The span's own time, less its children's. */
  self_ms?: number;
  /** How far the span was moved into its parent because the services' clocks disagree. */
  skew_ms?: number;
}
export interface ObsTraceDetail { trace_id: string; start: string; duration_ms: number; spans: ObsSpan[]; hidden_spans: number; logs: ObsLogLine[]; nearby_logs?: ObsLogLine[]; /** The spans are whole; logs and percentile are still being read. */ logs_pending?: boolean; root_percentile?: number | null; clock_skew_ms?: number; stitched?: ObsTraceStitch }
/** Spans joined from other traces on read (phase 15.8); each link names the joined span and how it was matched. */
export interface ObsTraceStitch { spans_added: number; links: Array<{ child_span: string; parent_span: string; confidence: "thread" | "connection" | "connection-nat" | "wakeup" | "inferred" }>; partial: boolean }
export interface ObsPodMetrics {
  range: string; generated_at: string; namespace: string; pod: string; node: string; phase: string;
  cpu_limit_cores: number | null; memory_limit_bytes: number | null; restarts: number | null; cpu: ObsSeries[]; memory: ObsSeries[];
}

export interface ObsVital { name: string; p75: number | null; unit: string; rating: "" | "good" | "needs-improvement" | "poor" }
export interface ObsRumEvent { time: string; app: string; kind: string; message: string; page: string; trace_id: string; session: string; detail?: string; status?: number; duration_ms?: number; browser?: string; os?: string }
export interface ObsQuerySample { time: string; database: string; user: string; state: string; duration_ms: number | null; wait_event: string;
  /** The span that ran this execution, from a sqlcommenter traceparent (agent 0.18.1); absent otherwise. */
  trace_id?: string; span_id?: string }
export interface ObsPlanNode { operation?: string; details?: Record<string, unknown>; children?: ObsPlanNode[]; plans?: ObsPlanNode[] }
export interface ObsQueryDetail { range: string; generated_at: string; query_id: string; text: string; samples: ObsQuerySample[]; waits: Array<{ name: string; count: number }>; /** "ms" (time waited) or "samples" (no wait time recorded). */ wait_unit?: "ms" | "samples"; plan: ObsPlanNode | null; plan_time: string | null; services?: Array<{ name: string; count: number }>; /** The service its sqlcommenter comment names. */ commented_service?: string; metrics?: ObsSeries[]; plans?: ObsPlanVersion[] }
/** The normalized queries a database span ran (phase 17.2), best first. */
export interface ObsQueryMatch { queries: ObsStatement[]; exact: boolean;
  /** The database saw this span run the query (sqlcommenter): no text matching. */
  traced?: boolean;
  /** The project the database is monitored in, when it is not the span's own. */
  project?: string;
  /** The span's database, when it is monitored but this query was not found. */
  monitored?: string;
  /** The address the query ran on, when no monitored database is at it. */
  server?: string }
/** One plan shape of a query (phase 17.2): estimates are not part of the shape. */
export interface ObsPlanVersion { signature: string; first_seen: string; last_seen: string; count: number; cost: number | null; plan: ObsPlanNode }
export interface ObsBlockingSession { pid: string; query_id: string; text: string; user: string; application: string; database: string; state: string; wait_event: string; wait_ms: number | null; tx_ms: number | null; children: ObsBlockingSession[] }
export interface ObsDatabaseInstance {
  range: string;
  generated_at: string;
  instance: string;
  namespace: string;
  /** postgresql, mysql or mssql. */
  system?: string;
  up: boolean;
  max_connections: number | null;
  connections: Array<{ state: string; user: string; application: string; database: string; count: number; longest_tx_seconds: number | null }>;
  waits: Array<{ name: string; count: number }>;
  blocking: Array<{ time: string; blocked: number; roots: ObsBlockingSession[] }>;
  blocking_passes: number;
  /** Tables read; `tables` keeps the largest 50. */
  tables_total?: number;
  tables: Array<{ database: string; schema: string; name: string; size_bytes: number | null; index_bytes: number | null; live_rows: number | null; dead_rows: number | null; dead_pct: number | null; last_autovacuum: string | null; last_vacuum: string | null; seq_scans_per_sec: number | null; idx_scans_per_sec: number | null }>;
  replication: { is_replica: boolean; lag_seconds: number | null };
  setup: Array<{ name: string; title: string; ok: boolean; value: string; fix: string; time: string }>;
  agent_version: string;
  connections_by_state: ObsSeries[];
  active_by_wait: ObsSeries[];
  tps: ObsSeries[];
}
/** One JavaScript error or failing request, however often it happened. */
export interface ObsRumProblem {
  kind: "exception" | "request"; app: string; name: string; status?: number; count: number;
  /** Visitors it hit; 0 when no line named a session. */
  sessions: number; first_seen: string; last_seen: string;
  /** Events per page and sessions per browser, the three largest. */
  pages: Array<{ name: string; count: number }>; browsers: Array<{ name: string; count: number }>;
  points: ObsPoint[]; trace_id?: string; session?: string;
}
export interface ObsRum {
  /** Absent on an older API. Grouped from the lines since problems_since. */
  problems?: ObsRumProblem[]; problems_since?: string;
  /** Every failed browser request in the range; failed_requests lists the latest 50. Absent on an older API. */
  failed_total?: number;
  /** Parts still being read: apps, exceptions, failed, pages, sessions, vitals. */
  pending?: string[];
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  apps: string[];
  vitals: ObsVital[];
  counts: Array<{ name: string; count: number }>;
  activity: ObsSeries[];
  exceptions: ObsRumEvent[];
  failed_requests: ObsRumEvent[];
  /** Phase 11.4 summary: sessions and page views per step, vitals' p75 per step, top pages, sessions per browser and OS. */
  sessions?: ObsSeries[];
  page_views?: ObsSeries[];
  vital_trend?: ObsSeries[];
  top_pages?: Array<{ name: string; count: number }>;
  browsers?: Array<{ name: string; count: number }>;
  systems?: Array<{ name: string; count: number }>;
}

export interface ObsIssue {
  id: string;
  service: string;
  operation: string;
  message: string;
  http_status: string;
  count: number;
  first_seen: string;
  last_seen: string;
  points: ObsPoint[];
  /** first_seen is the start of the measured data (covered_from), so the issue is not new. */
  since_coverage?: boolean;
}
export interface ObsErrors { workspace: { cluster: string; project: string }; range: string; generated_at: string; capped: boolean; covered_from?: string; total: number; services: number; issues: Array<ObsIssue & { status?: ObsIssueStatus }>; can_triage?: boolean; /** Errors left out: another tracer (dd-trace) failing to reach its own agent. */ tracer_noise?: number }
export type ObsIssueStatus = "open" | "ignored" | "resolved";
export interface ObsFacets { range: string; generated_at: string; capped?: boolean; covered_from?: string; /** Facets the trace store is still counting; a later read has them. */ pending?: string[]; facets: Array<{ key: string; values: Array<{ value: string; count: number }> }> }
export interface ObsIssueDetail {
  range: string; generated_at: string; capped: boolean; covered_from?: string; issue: ObsIssue; breakdowns: Array<{ key: string; values: Array<{ name: string; count: number }> }>;
  samples: ObsTraceSummary[]; exception_type: string; exception_message: string; stacktrace: string; sample_trace_id: string; log_exception?: string; log_stack?: string; log_trace_id?: string;
  /** The commit and repository the failing service ran (phase 17.0). */
  source?: ObsSourceRef;
  /** How many errors the breakdowns were counted from; an older server leaves it out. */
  counted?: number;
  /** An answer without the count, timeline and breakdowns (part=summary). */
  partial?: boolean;
}
/** Every request to an issue's operation, failed or not, broken down as the issue is. */
export interface ObsIssueTraffic { counted: number; breakdowns: ObsIssueDetail["breakdowns"] }
/** Phase 17.0: the code a span ran, from its resource's `vcs.*`. */
export interface ObsSourceRef { repository: string; commit: string;
  /** A trace that ran it: the server only reads code a trace of the workspace names. */
  trace_id?: string }
/** A stack frame placed in its repository at that commit. */
export interface ObsSourceAnswer {
  path: string; url: string;
  /** Found in the repository's tree; otherwise a guess that may not open. */
  exact: boolean;
  /** Line number of lines[0]; no lines without the repository token. */
  start?: number; lines?: string[];
  reason?: string;
}

export interface ObsHost {
  node: string;
  /** "linux" or "windows" (phase 18). */
  platform?: "linux" | "windows";
  /** Days until the first filesystem fills at its last 6 hours' rate; null when none is filling. */
  disk_full_days?: number | null;
  cores: number | null;
  cpu_pct: number | null;
  memory_pct: number | null;
  memory_total_bytes: number | null;
  disk_pct: number | null;
  load1: number | null;
  net_rx_bytes_per_sec: number | null;
  net_tx_bytes_per_sec: number | null;
  tcp_retrans_pct: number | null;
  memory_pressure_pct?: number | null;
  io_pressure_pct?: number | null;
  conntrack_pct?: number | null;
  disk_busy_pct?: number | null;
  uptime_seconds: number | null;
  pods: number;
  kernel: string;
}
export interface ObsProcess { node: string; pid: number; name: string; command: string; user: string; namespace: string; pod: string; cpu_pct: number | null; rss_bytes: number | null; threads: number | null; started_at: number | null }
export type ObsAgentStatus = "healthy" | "degraded" | "silent";
export interface ObsAgentModule { name: string; state: "up" | "down" | "unsupported" }
export interface ObsAgent { cluster: string; name: string; role: "node" | "cluster"; status: ObsAgentStatus; problems: string[]; last_seen?: string; version?: string; kernel?: string; cpu_cores: number | null; memory_bytes: number | null; memory_budget_bytes: number; memory_limit_bytes: number | null; started_at?: string; series: number | null; export_bytes_per_second: number | null; export_sent: number; export_failed: number; export_dropped: number; logs_dropped: number; log_spool_bytes: number | null; slowest_collector?: string; slowest_seconds: number | null; modules: ObsAgentModule[] }
export interface ObsAgentDetail { range: string; cpu: ObsSeries[]; memory: ObsSeries[]; series: ObsSeries[]; sent: ObsSeries[]; failures: ObsSeries[]; collectors: ObsSeries[]; logs: ObsLogLine[] }
export interface ObsAgents { generated_at: string; window: string; agents: ObsAgent[] }
export interface ObsHubSignal { key: string; label: string; measured: boolean; per_second: number | null; dropped_by_agents: number; dropped_by_store: number; sampled_by_agents?: number; dropped_percent: number | null; recent_dropped_percent: number | null; now_per_second?: number | null; trend?: Array<{ t: number; v: number }>; reasons: Array<{ name: string; count: number }>; clusters: Array<{ name: string; count: number }>; note?: string }
export interface ObsHubComponent { pod: string; role: string; node?: string; memory_bytes: number | null; memory_limit_bytes: number | null; restarts: number }
export interface ObsHubGuard { store?: string; high_percent: number; deleted_blocks: number; deleted_bytes: number; last_deleted_at: string | null; stuck: boolean }
export interface ObsHubVolume { role: string; claim?: string; used_bytes: number; capacity_bytes: number; used_percent: number | null; guard: ObsHubGuard | null }
export interface ObsHubAlert { key: string; severity: "critical" | "warning" | "info" | string; summary: string }
export interface ObsHubGuardSettings { enabled: boolean; high_percent: number; low_percent: number; min_age_minutes: number }
export interface ObsHubVolumeAlert { warning_percent: number; critical_percent: number }
export interface ObsHubAutoGrow { at_percent: number; step_gib: number; max_gib: number }
export interface ObsHubSettings { guards: Record<string, ObsHubGuardSettings>; retention_hours?: Record<string, number>; volume_gib?: Record<string, number>; volume_alerts?: Record<string, ObsHubVolumeAlert>; metric_retention_days?: number; auto_grow?: Record<string, ObsHubAutoGrow>; trace_thin?: ObsHubTraceThin }
/** What stays of traces older than full_days: errors, slow ones, examples of every endpoint and a sample. */
export interface ObsHubTraceThin { enabled: boolean; full_days: number; slow_ms: number; sample_percent: number }
/** One of the hub's volumes as its controller sees it; max_growth_gib -1 = unknown. */
export interface ObsHubClaim { name: string; store: string; capacity_gib: number; requested_gib: number; max_growth_gib: number; replicas: number; resizing: boolean; expandable: boolean }
export interface ObsHubSettingsState { settings: ObsHubSettings; revision: number; changed_by: string; changed_at: string | null; applied_revision: number; message: string; last_seen_at: string | null; poll_seconds: number; volumes?: ObsHubClaim[]; metric_retention?: string }
export interface ObsHub { generated_at: string; window: string; recent_window: string; signals: ObsHubSignal[]; series: number | null; components: ObsHubComponent[]; volumes?: ObsHubVolume[]; alerts?: ObsHubAlert[] }
export type ObsAzureUnit = "percent" | "bytes" | "bytes_per_second" | "per_second" | "ms" | "seconds" | "cores" | "count" | "ratio";
export interface ObsAzureColumn { key: string; label: string; unit: ObsAzureUnit; detail?: boolean }
export interface ObsAzureKind { key: string; label: string; count: number; columns: ObsAzureColumn[] }
export interface ObsAzureResource { id: string; kind: string; name: string; resource_group: string; subscription: string; values: Record<string, number | null>; storage_days_left?: number }
export type ObsMonitorStatus = "ok" | "warn" | "critical" | "no_data";
export interface ObsMonitorTemplate { key: string; label: string; unit: string; grouped_by: string; service: boolean; pattern: boolean; default_warn?: number; default_critical: number; default_for_minutes: number }
export interface ObsMonitorGroup { group: string; status: ObsMonitorStatus; value: number | null; since: string; pending?: ObsMonitorStatus; /** The silence that covers it now. */ silenced_by?: string }
export interface ObsMonitorInput { name: string; template: string; service: string; pattern: string; warn: number | null; critical: number; for_minutes: number; enabled: boolean; /** Alert channels it sends to alone (0: the Teams chat); empty: its teams' usual ones; left out: unchanged. */ channels?: number[] }
export interface ObsMonitor extends ObsMonitorInput { id: number; created_by: string; updated_by: string; updated_at: string; evaluated_at: string | null; evaluation_failed: boolean; status: ObsMonitorStatus; groups: ObsMonitorGroup[] }
/** A time when monitors tell nobody: once (starts_at to ends_at), or repeating on days (0 is Sunday) from-to in timezone. */
export interface ObsSilenceInput {
  name: string; monitor_id: number; service: string; host: string; labels: Record<string, string>;
  starts_at: string | null; ends_at: string | null; repeats: boolean; timezone: string; days: number[]; from: string; to: string;
}
/** until: when an active one stops; next: when one that is not active starts (neither: it is over). */
export interface ObsSilence extends ObsSilenceInput { id: number; created_by: string; updated_by: string; updated_at: string; active: boolean; until?: string; next?: string }
export interface ObsMonitorEvent { monitor_id: number; monitor: string; group: string; from: ObsMonitorStatus; to: ObsMonitorStatus; value: number | null; at: string }
export interface ObsMonitors { monitors: ObsMonitor[]; events: ObsMonitorEvent[]; templates: ObsMonitorTemplate[]; can_edit: boolean; channels?: ObsMonitorChannel[]; silences?: ObsSilence[]; silence_labels?: string[] }
/** What a monitor would have read over a range; drawable false: its template has no line to draw. */
export interface ObsMonitorHistory { range: string; step_seconds: number; drawable: boolean; groups: number; series: ObsSeries[] }
export type ObsChannelKind = "slack" | "email" | "telegram" | "pagerduty" | "webhook";
/** A channel a monitor may choose; id 0 is the team's Teams chat. */
export interface ObsMonitorChannel { id: number; name: string; kind: ObsChannelKind | "group"; all_alerts: boolean; enabled: boolean }
/** An alert channel as listed: its secret never comes back, only whether there is one. */
export interface ObsNotifyChannel { id: number; name: string; kind: ObsChannelKind; target: string; teams: string[]; all_alerts: boolean; enabled: boolean; secret_set: boolean; signed: boolean; updated_by: string; updated_at?: string }
/** On a change, an empty secret keeps the stored one. */
export interface ObsNotifyChannelInput { name: string; kind: ObsChannelKind; target: string; secret: string; signing_secret: string; teams: string[]; all_alerts: boolean; enabled: boolean }
export interface ObsNotifyRoute { team_id: string; chat_id: string; updated_by?: string; updated_at?: string }
/** The switch, the server-side lock (a boolean only), the routes and the teams that can have one. */
/** control_plane false: this server is not the control plane, where notifications are set up and sent. */
export interface ObsNotifySettings { enabled: boolean; revision: number; updated_by: string; updated_at: string | null; server_enabled: boolean; routes: ObsNotifyRoute[]; teams: string[]; control_plane?: boolean }
export type ObsNotifyStatus = "silenced" | "held" | "pending" | "sent" | "failed";
export interface ObsNotifyMessage { id: number; monitor: string; group: string; cluster: string; project: string; team: string; channel: ObsChannelKind | "group"; channel_id?: number; channel_name?: string; severity: "warn" | "critical" | "resolved"; title: string; body: string; status: ObsNotifyStatus; attempts: number; last_error: string; created_at: string; sent_at: string | null }
export interface ObsAzureKindCost { kind: string; recent: number; previous: number; subscriptions: Array<{ name: string; cost: number }> }
export interface ObsAzureCost { through: string; kinds: ObsAzureKindCost[] }
export interface ObsAzure { generated_at: string; kinds: ObsAzureKind[]; subscriptions: string[]; resources: ObsAzureResource[] }
/** One Azure resource that may be checked for a workspace (Setup › Azure). */
export interface ObsAzureCatalogItem { id: string; kind: string; type: string; name: string; resource_group: string; subscription_id: string; subscription: string; location: string; state?: string }
export interface ObsAzureCatalog { generated_at: string; kinds: Array<{ key: string; label: string }>; resources: ObsAzureCatalogItem[] }
/** What an application (project_id) or its whole workspace (project_id 0) checked. */
export interface ObsAzureSelection {
  workspace_id: number; project_id: number; resources: ObsAzureCatalogItem[];
  /** After a save with something checked: the workspace's Azure application, made the first time. */
  application?: ObsProject;
}
/** An App Service's busiest routes: from Application Insights ("insights") or its HTTP logs ("http_logs"), "" when it has neither. */
export interface ObsAzureEndpoint { method: string; route: string; requests: number; rps: number; error_pct: number | null; p50_ms: number | null; p95_ms: number | null; p99_ms: number | null }
export interface ObsAzureEndpoints { range: string; source: "" | "insights" | "http_logs"; endpoints: ObsAzureEndpoint[] }
export interface ObsAzureDetail { range: string; resource: ObsAzureResource; columns: ObsAzureColumn[]; series: Record<string, ObsSeries[]> }
export interface ObsProcesses { workspace: { cluster: string; project: string }; node: string; generated_at: string; processes: ObsProcess[]; counts: Array<{ node: string; count: number }> }
export interface ObsHosts { workspace: { cluster: string; project: string }; range: string; generated_at: string; hosts: ObsHost[]; cpu: ObsSeries[]; memory: ObsSeries[] }

/** A profile type the workspace sends (cpu, wall, alloc_space, …). */
export interface ObsProfileType { key: string; label: string; unit: "nanoseconds" | "bytes" | "count" }
export interface ObsProfiling { workspace: { cluster: string; project: string }; range: string; generated_at: string; services: string[]; cpu: ObsSeries[]; types?: ObsProfileType[]; namespaces?: Record<string, string>; kinds?: Record<string, string> }
export interface ObsFlameNode { level: number; start: number; total: number; self: number; name: number }
export interface ObsFunction { name: string; self_pct: number; total_pct: number; baseline_self_pct: number | null; self_cores: number }
export interface ObsProfile {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  service: string;
  names: string[];
  nodes: ObsFlameNode[];
  total: number;
  functions: ObsFunction[];
  cpu: ObsSeries[];
  /** The profile type shown, and each function's self share change in points against the range before. */
  type?: ObsProfileType;
  diff?: Record<string, number>;
  baseline?: string;
  pods?: string[];
  hosts?: string[];
  baseline_total?: number;
  seconds?: number;
  series?: ObsSeries[];
  throttle_pct?: number | null;
}
export interface ObsProfileFilter { type?: string; pod?: string; node?: string; trace_id?: string; baseline?: string }

export interface ObsVersion { service: string; version: string; first_seen: string; last_seen: string; deployed: boolean; requests: number | null; error_pct: number | null; p95_ms: number | null; source?: "span" | "image"; pods?: number | null }
/** What a faulty deployment was judged on: the half hours before and after it. */
export interface ObsDeploymentEvidence { window_minutes: number; before_rps: number | null; after_rps: number | null; before_error_pct: number | null; after_error_pct: number | null; before_p95_ms: number | null; after_p95_ms: number | null; reasons: string[] }
/** A version of one service from the image its pods run; a deployed one is a marker on the charts. */
export interface ObsServiceDeployment {
  service: string; version: string; source: "span" | "image"; at: string; first_seen: string; last_seen: string; deployed: boolean; pods: number | null;
  requests: number | null; error_pct: number | null; p95_ms: number | null; checked: boolean; faulty: boolean; evidence: ObsDeploymentEvidence | null;
}
export interface ObsDeployments { workspace: { cluster: string; project: string }; range: string; generated_at: string; versions: ObsVersion[]; traffic: ObsSeries[] }

export interface ObsSloTarget { service: string; availability_target: number; latency_target: number; latency_threshold_ms: number; window_days: number; custom: boolean; updated_by?: string; updated_at?: string }
export type ObsSloStatus = "ok" | "warning" | "burning" | "breached" | "no-data";
export interface ObsSloRow {
  service: string;
  target: ObsSloTarget;
  /** application, platform or job (`ServiceKind`). */
  kind?: ObsServiceKind;
  /** Over the target's window (the name keeps "_7d" from when every window was 7 days). */
  availability_7d: number | null;
  latency_7d: number | null;
  availability_budget_left: number | null;
  latency_budget_left: number | null;
  burn_1h: number | null;
  burn_6h: number | null;
  slow_burn_1h: number | null;
  slow_burn_6h: number | null;
  requests: number | null;
  bad_requests: number | null;
  allowed_bad: number | null;
  exhaust_hours: number | null;
  latency_exhaust_hours: number | null;
  status: ObsSloStatus;
}
/** Where a service's error budget went: its SLO window in steps, each ending at t. */
export interface ObsSloBudget { service: string; target: ObsSloTarget; step_seconds: number; steps: Array<{ t: number; requests: number; bad: number; slow: number }> }
export interface ObsSlos {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  availability_target: number;
  latency_target: number;
  latency_threshold_ms: number;
  services: ObsSloRow[];
  burn: ObsSeries[];
  thresholds_ms: number[];
  windows_days: number[];
  can_edit: boolean;
}

export interface ObsSeverity { critical: number; high: number; medium: number; low: number }
export interface ObsWorkloadFindings { namespace: string; workload: string; kind: string; containers: string[]; vulnerabilities: ObsSeverity; misconfigurations: ObsSeverity }
/** A workload's process starts, or one program's on a host (binary is set there only). new: the workload started nothing, or the host did not run the program, in the week before the range. */
export interface ObsRuntimeRow { namespace: string; workload: string; node: string; binary: string; execs: number; new?: boolean }
/** The programs a workload started most, and how many others it started. */
export interface ObsWorkloadPrograms { namespace: string; workload: string; programs: ObsNameCount[]; more?: number }
/** What the runtime rows' workloads started, from the exec log over the last window_seconds of the range. */
export interface ObsRuntimePrograms { window_seconds: number; workloads: ObsWorkloadPrograms[] }
export interface ObsSecurity {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  vulnerabilities: ObsSeverity;
  misconfigurations: ObsSeverity;
  workloads: ObsWorkloadFindings[];
  cluster_findings: ObsSeverity;
  runtime: ObsRuntimeRow[];
  runtime_by_type: Array<{ name: string; count: number }>;
  host_events: number;
  activity: ObsSeries[];
  scanners: ObsScanners;
  signals: ObsThreatSignal[];
  /** Set when the hub refused the week-before comparison: nothing is marked New. */
  runtime_new_missing?: boolean;
  can_triage: boolean;
}
export interface ObsScanners {
  posture_at: string | null;
  posture_complete: boolean;
  vulndb_at: string | null;
  matched_at: string | null;
  /** The matcher's last match in 30 days: set while matched_at is empty, it says since when the matcher stopped. */
  last_match_at?: string | null;
  images: number;
  running_images: number;
  threat_learning: number;
  threat_watching: number;
  threat: boolean;
}
export type ObsFindingStatus = "open" | "accepted" | "false_positive" | "resolved";
export interface ObsFindingState { status: ObsFindingStatus; reason: string; expires_at?: string; updated_by: string; updated_at: string }
export interface ObsThreatSignal { key: string; namespace: string; workload: string; rule: string; title: string; severity: string; count: number; state?: ObsFindingState }
export interface ObsFailedControl { key: string; control: string; title: string; severity: string; remediation: string; state?: ObsFindingState }
export interface ObsImageVulnerability { key: string; container: string; id: string; package: string; version: string; fixed: string; severity: string; state?: ObsFindingState }
export interface ObsContainerDetail {
  name: string; image: string; image_id: string; ready: boolean; state: string; reason: string; started_at: string | null;
  restarts: number; last_reason: string; last_exit_code: number | null; last_terminated_at: string | null;
  cpu_request_cores: number | null; cpu_limit_cores: number | null; memory_request_bytes: number | null; memory_limit_bytes: number | null;
  cpu_cores: number | null; cpu_peak_cores: number | null; memory_bytes: number | null; memory_peak_bytes: number | null; rss_bytes: number | null; throttled_pct: number | null;
  /** Memory kills inside the container in the range; absent or null until the agent sends them. */
  oom_kills?: number | null;
}
/** A pod's DNS use over the last 5 minutes; null or absent until the agent sends DNS series for it. */
export interface ObsPodDns { requests_per_sec: number | null; error_pct: number | null; nxdomain_pct: number | null; timeouts_per_sec: number | null; mean_latency_ms: number | null }
export interface ObsPodDetail {
  workspace: { cluster: string; project: string }; range: string; generated_at: string;
  namespace: string; pod: string; node: string; phase: string; reason: string; qos: string; ready: boolean;
  owner_kind: string; owner_name: string; workload: string; workload_kind: string; service_account: string;
  created_at: string | null; started_at: string | null; host_network: boolean; volumes: string[];
  containers: ObsContainerDetail[]; events: ObsEvent[]; dns?: ObsPodDns | null;
  cpu: ObsSeries[]; memory: ObsSeries[]; throttled: ObsSeries[]; network: ObsSeries[]; network_errors: ObsSeries[]; restarts: ObsSeries[];
}
export interface ObsPlacement { namespace: string; workload: string; workload_kind: string; container: string; image_id: string }
export interface ObsHostDetail {
  workspace: { cluster: string; project: string }; node: string; range: string; generated_at: string; kernel: string; os: string;
  cores: number | null; cpu_pct: number | null; iowait_pct: number | null; steal_pct: number | null; cpu_pressure_pct: number | null;
  memory_pressure_pct?: number | null; io_pressure_pct?: number | null; conntrack_pct?: number | null;
  load1: number | null; load5: number | null; load15: number | null; memory_total_bytes: number | null; memory_used_bytes: number | null;
  memory_cached_bytes: number | null; memory_buffers_bytes: number | null; swap_total_bytes: number | null; swap_used_bytes: number | null;
  oom_kills: number | null; uptime_sec: number | null; tcp_established: number | null; retrans_pct: number | null; files_open: number | null; files_max: number | null; context_switches_per_sec: number | null;
  filesystems: Array<{ mountpoint: string; device: string; fstype: string; size_bytes: number | null; avail_bytes: number | null; used_pct: number | null; inodes_used_pct: number | null; days_to_full: number | null; read_only: boolean }>;
  interfaces: Array<{ device: string; rx_bps: number | null; tx_bps: number | null; rx_errors_per_sec: number | null; tx_errors_per_sec: number | null; rx_drops_per_sec: number | null; tx_drops_per_sec: number | null }>;
  disks: Array<{ device: string; read_bps: number | null; write_bps: number | null; busy_pct: number | null }>;
  cpu_modes: ObsSeries[]; memory: ObsSeries[]; network: ObsSeries[]; disk_io: ObsSeries[]; load: ObsSeries[]; disk_usage: ObsSeries[];
  /** Parts still being read: charts. */
  pending?: string[];
  /** "linux" or "windows" (phase 18). Windows Servers add services and IIS; Linux VMs their Docker containers. */
  platform?: "linux" | "windows"; processes?: number | null; threads?: number | null;
  services?: Array<{ name: string; state: string }>;
  iis?: ObsHostIIS | null;
  containers?: Array<{ name: string; image: string; cpu_cores: number | null; memory_bytes: number | null; oom_kills: number | null }>;
}
export interface ObsHostIIS {
  sites: Array<{ site: string; requests_per_sec: number | null; not_found_per_sec: number | null; connections: number | null; received_bps: number | null; sent_bps: number | null; locked_errors_per_sec: number | null }>;
  pools: Array<{ app: string; state: string; workers: number | null; recycles: number | null; failures: number | null; queue: number | null; uptime_sec: number | null }>;
  requests: ObsSeries[];
}
export interface ObsAdvisory {
  id: string; aliases: string[] | null; summary: string; details: string; published?: string; modified?: string; cvss_vector?: string; cwes: string[] | null;
  epss?: { probability: number; percentile: number; date: string };
  kev?: { date_added: string; due_date: string; known_ransomware_use: string; required_action: string; name: string };
  references: Array<{ type: string; url: string }> | null; affected: Array<{ ecosystem: string; name: string; fixed: string[] | null }> | null;
  sources: Record<string, "ok" | "none" | "unavailable" | "cached">; fetched_at: string;
}
export interface ObsVulnerabilityUsage { id: string; severity: string; packages: Array<{ image_id: string; package: string; version: string; fixed: string; severity: string }>; affected: ObsPlacement[] }
export interface ObsImageUsage { image_id: string; placements: ObsPlacement[]; vulnerabilities: Array<{ id: string; package: string; version: string; fixed: string; severity: string }>; counts: ObsSeverity }
export interface ObsImagePlacement extends ObsPlacement { tag: string }
export interface ObsKev { date_added: string; due_date: string; known_ransomware_use: string; required_action: string; name: string }
export interface ObsEpss { probability: number; percentile: number; date: string }
/** One critical or high vulnerability ranked for fixing, across the images that carry it. */
export interface ObsPriorityVuln {
  id: string; severity: string; package: string; version: string; fixed: string; other_versions: number;
  images: number; workloads: ObsImagePlacement[]; kev?: ObsKev; epss?: ObsEpss; score: number; reasons: string[];
  /** How the most reachable workload is reached from outside, from network flows. */
  exposed?: ObsExposure;
}
export type ObsExposure = "internet" | "ingress" | "";
export interface ObsPackageUpgrade { package: string; from: string; to: string; fixes: number; severity: string; ids: string[] }
export interface ObsImageRisk {
  image_id: string; tag: string; containers: string[]; workloads: ObsImagePlacement[]; counts: ObsSeverity;
  fixable: number; known_exploited: number; upgrades: ObsPackageUpgrade[]; score: number; exposed?: ObsExposure;
}
/** One posture check a cluster-wide object (role, binding, webhook) fails. */
/** default: an object Kubernetes ships with, failing the check by design (severity info, counted nowhere). */
export interface ObsClusterFinding { key: string; object: string; kind: string; control: string; title: string; severity: string; remediation: string; default?: boolean; state?: ObsFindingState }
/** One configuration check across the workspace's workloads (By check). */
export interface ObsSecurityCheck { control: string; title: string; severity: string; remediation: string; snippet?: string; workloads: number; namespaces: number; decided: number }
/** The one securityContext that clears the hygiene checks most workloads fail together. */
export interface ObsSecurityHardening { controls: string[]; snippet: string; workloads: number; findings: number }
export interface ObsSecurityChecks { checks: ObsSecurityCheck[]; workloads: number; findings: number; hardening?: ObsSecurityHardening }
export interface ObsSecurityCheckWorkload { key: string; namespace: string; workload: string; kind: string; state?: ObsFindingState }
export interface ObsSecurityCheckDetail { check: ObsSecurityCheck; workloads: ObsSecurityCheckWorkload[] }
/** One stored decision on a finding (key: kind|namespace|workload|id). */
export interface ObsFindingDecision extends ObsFindingState { key: string }
export interface ObsSecurityPriorities {
  workspace: { cluster: string; project: string }; range: string; generated_at: string;
  fix_first: ObsPriorityVuln[]; images: ObsImageRisk[]; total: number; suppressed: number;
  sources: Record<string, "ok" | "partial" | "unavailable">;
}
export interface ObsTrackedFinding { namespace: string; workload: string; vuln: string; severity: string; package: string; fixed: string; first_seen: string; estimated: boolean; resolved_at?: string }
export interface ObsAgedFinding extends ObsTrackedFinding { age_days: number; due_days: number; overdue_days: number; kev: boolean }
/** Open critical/high over the range, and from the stored history their ages, fix window and time to fix. */
/** One security source's freshness on the Security Overview. */
export interface ObsOverviewSource {
  name: string;
  label: string;
  state: "ok" | "stale" | "stopped" | "off";
  at: string | null;
  note: string;
}

/** One thing to do first, and why it ranks where it does. */
export interface ObsOverviewAction {
  kind: "kev" | "signal" | "misconfig" | "overdue" | "cluster" | "decision";
  severity: string;
  title: string;
  detail: string;
  namespace?: string;
  workload?: string;
  workload_kind?: string;
  /** A CVE id, a signal id, a finding key or a decision key. */
  target?: string;
  /** The Security view (or Signals) that handles it. */
  view: "vulnerabilities" | "misconfigurations" | "cluster" | "threats" | "signals" | "decisions";
  exposed?: string;
  reasons: string[];
}

export interface ObsRiskyWorkload {
  namespace: string;
  workload: string;
  kind: string;
  score: number;
  /** What the score is made of, exposure included. */
  parts: { known_exploited: number; fixable: number; checks: number; signals: number; overdue: number };
  reasons: string[];
  exposed: string;
  known_exploited: number;
  fixable: number;
  misconfigurations: ObsSeverity;
  signals: number;
  overdue: number;
}

export interface ObsOverviewTotals {
  known_exploited: number;
  exposed_known_exploited: number;
  critical: number;
  high: number;
  misconfig_high: number;
  cluster_high: number;
  open_signals: number;
  overdue: number;
  expiring_decisions: number;
}

/** GET /security-overview: what to do first in a workspace. */
export interface ObsSecurityOverview {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  sources: ObsOverviewSource[];
  totals: ObsOverviewTotals;
  actions: ObsOverviewAction[];
  more_actions: number;
  workloads: ObsRiskyWorkload[];
  trend: { vulnerabilities: ObsSeries[]; misconfigurations: ObsSeries[]; detections: ObsSeries[] };
  /** The parts that could not be read: vulnerabilities, sla, trend, misconfigurations, cluster, decisions, signals. */
  missing: string[];
  can_triage: boolean;
  can_siem: boolean;
}

export interface ObsSecurityTrend {
  workspace: { cluster: string; project: string }; range: string; generated_at: string;
  open: ObsSeries[];
  policy: { critical_days: number; high_days: number; kev_days: number };
  tracking_since: string | null; estimated: number;
  open_now: ObsSeverity; overdue: ObsSeverity; overdue_kev: number; decided: number;
  ages: Array<{ label: string; critical: number; high: number }>;
  new: ObsSeverity; fixed: ObsSeverity;
  mean_days_to_fix: Record<string, number | null>;
  oldest_overdue: ObsAgedFinding[];
}
export interface ObsSecurityWorkload { namespace: string; workload: string; kind: string; controls: ObsFailedControl[]; vulnerabilities: ObsImageVulnerability[]; counts: ObsSeverity }

export interface ObsPodTraffic {
  namespace: string;
  pod: string;
  rx_bytes_per_sec: number | null;
  tx_bytes_per_sec: number | null;
  errors_per_sec: number | null;
  http_rps: number | null;
  http_error_pct: number | null;
  http_mean_ms: number | null;
}
export interface ObsNetwork {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  rx_bytes_per_sec: number | null;
  tx_bytes_per_sec: number | null;
  errors_per_sec: number | null;
  http_status: Array<{ name: string; count: number }>;
  pods: ObsPodTraffic[];
  receive: ObsSeries[];
  transmit: ObsSeries[];
  /** Parts still being read: traffic (the charts). */
  pending?: string[];
}

export interface ObsNode {
  node: string;
  ready: boolean;
  pressure: string[];
  unschedulable: boolean;
  roles: string[];
  kubelet: string;
  os: string;
  cpu_allocatable: number | null;
  memory_allocatable_bytes: number | null;
  cpu_requested: number | null;
  memory_requested_bytes: number | null;
  pods: number;
}
export interface ObsController { kind: string; namespace: string; name: string; desired: number; ready: number }
export interface ObsJob { namespace: string; name: string; owner: string; active: number; succeeded: number; failed: number; started: string | null; completed: string | null }
export interface ObsCronJob { namespace: string; name: string; schedule: string; suspended: boolean; active: number; last_schedule: string | null; last_successful: string | null; next_schedule: string | null }
export interface ObsPvc { namespace: string; name: string; storage_class: string; phase: string; requested_bytes: number | null; used_bytes?: number | null; capacity_bytes?: number | null; full_days?: number | null }
export interface ObsPdb { namespace: string; name: string; expected: number; current_healthy: number; desired_healthy: number; disruptions_allowed: number }
export interface ObsHpa {
  namespace: string; name: string; target_kind: string; target_name: string;
  min: number; max: number; current: number; desired: number;
  able_to_scale: boolean | null; scaling_active: boolean | null; scaling_limited: boolean | null;
}
export interface ObsContainerIssue { namespace: string; pod: string; container: string; state: string; init?: boolean; reason: string; at: string | null; exit_code: number | null }
export interface ObsRightsize {
  namespace: string;
  pod: string;
  container: string;
  cpu_request: number | null;
  cpu_limit: number | null;
  cpu_avg: number | null;
  cpu_peak: number | null;
  memory_request_bytes: number | null;
  memory_limit_bytes: number | null;
  memory_peak_bytes: number | null;
  cpu_advice: "" | "over" | "under" | "missing";
  memory_advice: "" | "over" | "under" | "missing";
}
export interface ObsKubernetes {
  workspace: { cluster: string; project: string };
  range: string;
  generated_at: string;
  nodes: ObsNode[];
  controllers: ObsController[];
  jobs: ObsJob[];
  cronjobs: ObsCronJob[];
  pvcs: ObsPvc[];
  pdbs?: ObsPdb[];
  hpas?: ObsHpa[];
  issues: ObsContainerIssue[];
  rightsizing: ObsRightsize[];
  oom_killed: number;
  crash_looping: number;
  /** Containers whose cgroup killed a process for memory in the range, whether or not the container died. */
  oom_events?: ObsOomEvent[];
}
export interface ObsOomEvent { namespace: string; pod: string; container: string; kills: number }

/** Phase 11.7: traffic between a source and a destination, from the Pixie flows exporter. */
export interface ObsNetworkFlow {
  source: string; source_kind: string; source_namespace: string;
  destination: string; destination_kind: string; destination_namespace: string;
  sent_bytes_per_sec: number | null; recv_bytes_per_sec: number | null; connections: number | null; observed_at: "source" | "destination";
  requests_per_sec?: number | null; latency_ms?: number | null; retransmits_per_sec?: number | null; connect_failed_per_sec?: number | null;
}
export interface ObsDnsPod extends ObsPodDns { namespace: string; pod: string }
export interface ObsDns { workspace: { cluster: string; project: string }; range: string; generated_at: string; available: boolean; pods: ObsDnsPod[] }
export interface ObsNetworkFlows { workspace: { cluster: string; project: string }; range: string; generated_at: string; flows: ObsNetworkFlow[]; available: boolean }
export interface ObsEvent { time: string; kind: string; severity: string; title: string; detail: string; service: string; namespace?: string; pod?: string; reason?: string; object_kind?: string }
export interface ObsEvents { workspace: { cluster: string; project: string }; range: string; generated_at: string; events: ObsEvent[] }
export interface ObsAnomaly { service: string; signal: "requests" | "errors" | "latency" | string; current: number; baseline: number; z: number; change_pct: number; last_week: number | null }
export interface ObsWatchdog { workspace: { cluster: string; project: string }; generated_at: string; anomalies: ObsAnomaly[]; checked: number; watch?: ObsAnomaly[] }

export interface ObsCatalogEntry {
  service: string;
  team_id: string;
  tier: string;
  repository_url: string;
  runbook_url: string;
  description: string;
}
export interface ObsCatalogService extends ObsCatalogEntry {
  updated_by: string;
  updated_at: string;
  namespace: string;
  environment: string;
  rps: number | null;
  error_pct: number | null;
  p95_ms: number | null;
}
export interface ObsCatalog { services: ObsCatalogService[]; tiers: string[]; can_edit: boolean }

export interface ObsMetricInfo { name: string; kind: "counter" | "gauge" | "histogram"; scope: string; series?: number; last_seen?: string | null }
export interface ObsMetricCatalog { metrics: ObsMetricInfo[] }
export interface ObsMetricLabels { metric: string; labels: string[]; values: Record<string, string[]>; /** How many values each tag has; values itself stops at 200. */ counts?: Record<string, number> }
export interface ObsMetricFilter { label: string; op: "=" | "!=" | "=~" | "!~"; value: string }
export interface ObsMetricQuery {
  metric: string;
  aggregation: "avg" | "sum" | "min" | "max" | "count";
  function: "auto" | "none" | "rate" | "p50" | "p90" | "p95" | "p99";
  group_by: string[];
  filters: ObsMetricFilter[];
  /** An expected band (rolling mean ± 2σ) or a linear trend from now on. */
  overlay?: "" | "anomaly" | "forecast";
}
export interface ObsBand { name: string; points: Array<{ t: number; lo: number; hi: number }>; outside: number }
export interface ObsMetricResult { query: ObsMetricQuery; range: string; series: ObsSeries[]; current: Array<{ name: string; value: number | null }>; bands?: ObsBand[]; forecast?: ObsSeries[] }
export type ObsWidgetType = "line" | "stat" | "toplist" | "table" | "note" | "log_stream" | "trace_list";
export interface ObsWidget { title: string; type: ObsWidgetType; query: ObsMetricQuery; text?: string; search?: string; x?: number; y?: number; w?: number; h?: number }
export interface ObsDashboardVariable { name: string; label: string; default: string }
export interface ObsDashboard { id: number; name: string; widgets: ObsWidget[]; variables?: ObsDashboardVariable[]; created_by: string; updated_by: string; updated_at: string; can_edit?: boolean }

export interface ObsLogPattern { pattern: string; count: number; level: string; services: string[]; sample: string; last_seen: string; first_seen?: string; samples?: ObsLogLine[]; timeline?: number[]; pods?: number; with_trace?: number }
export interface ObsLogPatterns { range: string; generated_at?: string; lines: number; truncated: boolean; patterns: ObsLogPattern[];
  /** How many lines the counts are estimated from, when there were too many to read. */ sampled?: number;
  /** Where the timelines start: the range's start, or the oldest line read when truncated. */ covered_from?: string }
export interface ObsLogAnalytics { range: string; group_by: string; series: ObsSeries[]; totals: Array<{ name: string; count: number }> }
export interface ObsTraceAnalytics { range: string; capped: boolean; covered_from?: string; group_by: string; measure: string; unit: string; series: ObsSeries[]; totals: Array<{ name: string; value: number | null }> }

/** "cluster" works once; "hosts" enrolls every host of a group until it expires (phase 18). */
export type ObsEnrollKind = "cluster" | "hosts";
export interface ObsEnrollToken { kind?: ObsEnrollKind; id: number; cluster: string; validity_days: number; created_by: string; created_at: string; expires_at: string; used_at: string | null; revoked_at: string | null; cert_not_after: string | null }
export type ObsAgentState = "run" | "paused" | "removed";
export type ObsAgentAction = "pause" | "resume" | "remove" | "update" | "auto-update-on" | "auto-update-off";
export interface ObsAgentWorkload { kind: string; name: string; image: string; desired: number; ready: number; updated: number }
export type ObsNamespaceMode = "all" | "include" | "exclude";
export interface ObsNamespacePolicy { mode: ObsNamespaceMode; namespaces: string[]; revision: number }
export interface ObsReportedNamespace { name: string; pods: number; system?: boolean; /** What the namespace's own label artemis.example.com/project names. */ project?: string }
/** One VM or Windows Server of a host group. */
export interface ObsAgentHost { name: string; os: string; os_version: string; arch: string; version: string; platform: string; docker: boolean; iis: boolean;
  iis_sites: string[]; state: string; message: string; enrolled_at: string | null; last_seen_at: string | null;
  /** What the host could trace; absent before agent 0.19.11. */
  apm?: ObsHostApmTarget[] }
/** One application a host could trace: an IIS application pool or a systemd unit. */
export interface ObsHostApmTarget { kind: "pool" | "unit"; name: string; lang?: string; service?: string; on: boolean; error?: string }
export interface ObsHostApmChoice { on: boolean; lang?: string }
export interface ObsAgentCluster { platform?: "kubernetes" | "hosts"; hosts?: ObsAgentHost[]; host_apm?: Record<string, ObsHostApmChoice>; cluster: string; desired_state: ObsAgentState; auto_update: boolean; update_to: string; changed_by: string; changed_at: string | null; reported_state: string; version: string; workloads: ObsAgentWorkload[]; message: string; last_seen_at: string | null; namespace_policy?: ObsNamespacePolicy; applied_namespace_revision?: number | null; seen_namespaces?: ObsReportedNamespace[] }
export interface ObsAgentClusters { clusters: ObsAgentCluster[]; latest: { version: string; image: string } | null; poll_seconds: number;
  /** The newest host package (VM and Windows). */
  host_latest?: { version: string } | null;
  /** false when this instance is not the control plane (another instance manages agents). */
  control_plane?: boolean }
/** APM per namespace (phase 17.0a): zero-code OpenTelemetry, Datadog tracers pointed at the agent. */
export type ObsApmLanguage = "java" | "nodejs" | "python" | "dotnet";
export interface ObsApmPolicy { revision: number; namespaces: string[]; overrides: Record<string, ObsApmLanguage | "off"> }
export interface ObsApmWorkload { namespace: string; kind: string; name: string; language: ObsApmLanguage; source: "detected" | "override" }
export interface ObsApmReported { namespace: string; kind: string; name: string; pods: number; tracer: string; action: string; current: number }
export interface ObsApmDetected { namespace: string; kind: string; name: string; container: string; runtime: string }
export interface ObsApmRestart { id: number; namespace: string; kind: string; name: string }
/** A workload to restart (phase 17.0b: several are queued and restarted one after another). */
export interface ObsApmRestartTarget { namespace: string; kind: string; name: string }
export interface ObsApmRestartFailure extends ObsApmRestartTarget { id: number; message: string; at?: string }
export interface ObsAgentApm {
  cluster: string; policy: ObsApmPolicy; applied_revision: number | null; webhook: string | null;
  workloads: ObsApmReported[]; restart: ObsApmRestart | null; restart_done: number | null;
  /** Restarts waiting for the one above; absent from hubs before 17.0b. */
  restart_queue?: ObsApmRestartTarget[];
  /** Restarts the cluster refused (agent 0.18.2), newest first, one per workload. */
  restart_failures?: ObsApmRestartFailure[];
  detected: ObsApmDetected[]; detected_read: boolean; namespaces: ObsReportedNamespace[];
  version: string; last_seen_at: string | null; languages: ObsApmLanguage[]; planned: ObsApmWorkload[];
}
export interface ObsGrant { team_id: string; cluster: string; project: string; granted_by: string; granted_at: string }

export interface ObsMobileBreakdown { name: string; sessions: number; crashes: number; crash_free: number | null }
export interface ObsMobileScreen { name: string; app: string; views: number; p75_ms: number | null; errors: number }
export interface ObsMobileCrash { type: string; message: string; app: string; version: string; count: number; sessions: number; last_seen: string; stack?: string; deobfuscated?: "" | "done" | "pending" | "missing" }
export interface ObsMobileSession { id: string; app: string; version: string; os: string; device: string; first_seen: string; last_seen: string; events: number; crashes: number; errors: number; failed_requests: number;
  user?: string; user_name?: string; user_email?: string; attributes?: Record<string, string>; anrs: number; replay: boolean; screens: number; actions: number; frustrations: number; duration_ms: number;
  manufacturer?: string; device_type?: string; resolution?: string; density?: string; cpu?: string; locale?: string; timezone?: string;
  country?: string; region?: string; city?: string; network?: string; carrier?: string; install_source?: string;
  initial_screen?: string; last_screen?: string; framework?: string }
export interface ObsMobileAudience { countries: ObsMobileBreakdown[]; cities: ObsMobileBreakdown[]; locales: ObsMobileBreakdown[]; timezones: ObsMobileBreakdown[];
  resolutions: ObsMobileBreakdown[]; device_types: ObsMobileBreakdown[]; manufacturers: ObsMobileBreakdown[]; carriers: ObsMobileBreakdown[];
  networks: ObsMobileBreakdown[]; install_sources: ObsMobileBreakdown[] }
export interface ObsMobileEvent { time: string; app: string; kind: string; session: string; screen: string; message: string; detail?: string; stack?: string; status?: number; duration_ms?: number; trace_id: string;
  fields?: Record<string, string>; deobfuscated?: "" | "done" | "pending" | "missing" }
export interface ObsMobileStartup { cold_count: number; cold_p50_ms: number | null; cold_p95_ms: number | null; warm_count: number; warm_p50_ms: number | null; warm_p95_ms: number | null; process_ms: number | null; application_ms: number | null; first_frame_ms: number | null }
export interface ObsMobileScreenPerf { name: string; app: string; views: number; ttid_p75_ms: number | null; ttfd_p75_ms: number | null; time_spent_p50_ms: number | null; slow_frames: number | null; frozen_frames: number | null; errors: number; crashes: number; rage_taps: number }
export interface ObsMobileOperation { name: string; type: string; app: string; requests: number; failed: number; graphql_errors: number; error_rate: number; p75_ms: number | null; p95_ms: number | null; top_error?: string; sample_trace?: string }
export interface ObsMobileNetwork { type: string; requests: number; failed: number; error_rate: number; p75_ms: number | null }
export interface ObsMobileAttributeValue { value: string; sessions: number; users: number; crashes: number; crash_free: number | null; anrs: number; errors: number; failed_requests: number }
export interface ObsMobileAttribute { key: string; values: ObsMobileAttributeValue[] }
export interface ObsMobileCustomEvent { name: string; count: number; failed: number; sessions: number; p95_ms: number | null; top_error?: string; failing_with: ObsMobileCount[] | null }
export interface ObsMobileCount { name: string; count: number }
export interface ObsMobileFrustration { kind: string; screen: string; target: string; count: number; sessions: number }
export interface ObsMobileDevice { memory_warnings: number; low_memory_sessions: number; low_battery_sessions: number; hot_sessions: number; low_storage_sessions: number; offline_sessions: number; offline_p50_ms: number | null; exits: ObsMobileCount[] }
export interface ObsMobileJourney { key: string; name: string; started: number; completed: number; steps: Array<{ name: string; sessions: number; failed: number; p75_ms: number | null }> }
export interface ObsMobileRelease { version: string; sessions: number; first_seen: string; crash_free: number | null; anr_free: number | null; failed_request_rate: number | null; ttid_p75_ms: number | null; cold_start_p50_ms: number | null; regressions: string[] }
export interface ObsMobileInsight { severity: "critical" | "warning" | "info"; kind: string; title: string; detail: string; tab: string; target?: string }
export interface ObsMobileReplaySegment { seq: number; start: number; end: number; records: number; touches: number; full: boolean; view_id: string; screen: string; data?: ReplaySegmentData }
export interface ObsMobileReplay { app: string; session: string; segments: ObsMobileReplaySegment[]; truncated: boolean }
/** One ~10 s piece of a browser session's rrweb recording; screen is the page path. */
export interface ObsWebReplaySegment { seq: number; start: number; end: number; records: number; touches: number; full: boolean; view_id: string; screen: string; data?: { session_id: string; seq: number; start: number; end: number; events: Array<{ type: number; timestamp: number; data?: unknown }> } }
export interface ObsWebReplay { app: string; session: string; segments: ObsWebReplaySegment[]; truncated: boolean }
/** Percentiles of a duration in milliseconds (mobile-counts). */
export interface ObsMobileQuantiles { p50_ms: number | null; p75_ms: number | null; p95_ms: number | null }
/** One period counted over the whole range; a distinct count is null when the store had too many values to count. */
export interface ObsMobileTotals {
  from: string; to: string;
  sessions: number | null; users: number | null; crashed_sessions: number | null; anr_sessions: number | null;
  crash_free: number | null; anr_free: number | null;
  events: Record<string, number>; crashes: number; errors: number; anrs: number; requests: number; failed_requests: number; screen_views: number; actions: number;
  app_start_cold: ObsMobileQuantiles; app_start_warm: ObsMobileQuantiles; request_duration: ObsMobileQuantiles;
}
export interface ObsMobileVersionCount { version: string; sessions: number | null; crashed_sessions: number | null; crashes: number; crash_free: number | null }
export interface ObsMobileCounts {
  range: string; generated_at: string; current: ObsMobileTotals; previous: ObsMobileTotals | null; covered_from?: string;
  versions: ObsMobileVersionCount[]; distinct_capped: boolean;
  series: { step_seconds: number; events: Record<string, ObsPoint[]>; failed_requests: ObsPoint[]; sessions: Record<string, ObsPoint[]>; crashed_sessions: Record<string, ObsPoint[]> };
}
/** A Mobile facet; count is sessions, or events when the store had too many sessions to count per value. */
export interface ObsMobileFacet { key: string; label: string; measure: "sessions" | "events"; values: Array<{ value: string; count: number }>; custom?: boolean; flag?: boolean }
export interface ObsMobileFacets { range: string; facets: ObsMobileFacet[] }
/** Mobile M4: crashes, ANRs or handled errors with one cause. users is null when no session names anyone. */
export interface ObsMobileIssue {
  id: string; app: string; kind: "crash" | "anr" | "error"; type: string; message: string; frame: string;
  count: number; sessions: number; users: number | null; first_seen: string; last_seen: string;
  first_version: string; latest_version: string; new_in?: string; regressed_in?: string; since_history?: boolean;
  status: ObsIssueStatus; status_by?: string; status_at?: string; points: ObsPoint[]; deobfuscated?: string;
}
/** Mobile M2/M5: one vital against its bands (artemis/mobile_vitals.go). Higher is worse for every vital. */
export type ObsVitalUnit = "ms" | "percent" | "s_per_hour" | "mb";
export type ObsVitalRating = "good" | "needs_work" | "poor" | "";
export interface ObsMobileVitalDef {
  key: string; label: string; unit: ObsVitalUnit; about: string; good?: number; poor?: number; poor_event?: string;
  /** The app's settings replaced a default band. */
  custom?: boolean;
}
export interface ObsMobileVital extends ObsMobileVitalDef {
  value: number | null; previous: number | null; rating: ObsVitalRating; points: ObsPoint[];
}
export interface ObsMobileVersionPerf { version: string; screen_views: number; ttid_cold: number | null; ttid_warm: number | null; ttfd: number | null }
export interface ObsMobileResource {
  name: string; type: string; calls: number; failed: number; error_rate: number | null; prev_error_rate: number | null;
  sessions: number | null; avg_ms: number | null; prev_avg_ms: number | null; avg_bytes: number | null;
}
export interface ObsMobileSummary {
  range: string; generated_at: string; step_seconds: number; covered_from?: string; distinct_capped: boolean;
  vitals: ObsMobileVital[]; screen_views: Record<string, ObsPoint[]>; versions: ObsMobileVersionPerf[];
  failing: ObsMobileResource[]; slowest: ObsMobileResource[];
}
export interface ObsMobileVitalRow { name: string; value: number | null; previous: number | null; rating: ObsVitalRating; events: number; poor: number; poor_share: number | null }
export interface ObsMobilePoorSession { session: string; app: string; version: string; screen: string; device: string; worst: number; count: number; last: string }
export interface ObsMobileVitalDetail {
  range: string; generated_at: string; covered_from?: string; vital: ObsMobileVital; events: number; poor: number; poor_share: number | null;
  screens: ObsMobileVitalRow[]; versions: ObsMobileVitalRow[]; poor_sessions: ObsMobilePoorSession[]; distinct_capped: boolean;
}
/** Mobile M3: the Mobile RUM Explorer (artemis/mobile_explorer.go). */
export type ObsMobileExplorerType = "sessions" | "views" | "actions" | "errors" | "resources" | "long_tasks" | "vitals" | "journeys";
export type ObsMobileExplorerViz = "list" | "timeseries" | "toplist" | "table" | "distribution" | "geomap" | "funnel";
export type ObsMobileExplorerMeasure = "count" | "sessions" | "users" | "p75" | "p95";
export interface ObsMobileExplorerQuery { type?: ObsMobileExplorerType; viz?: ObsMobileExplorerViz; group?: string; measure?: ObsMobileExplorerMeasure; steps?: string[]; with?: Array<"replay" | "trace" | "crash"> }
export interface ObsMobileExplorerSession {
  id: string; app: string; start: string; end: string; time_spent_ms: number; views: number; errors: number; crashes: number; actions: number; frustrations: number;
  initial_screen: string; last_screen: string; device: string; os: string; network: string; version: string; country: string; user?: string;
  replay: boolean; traced: boolean; attributes?: Record<string, string>;
}
export interface ObsMobileExplorerRow { name: string; value: number | null; count: number; sessions: number | null; p75: number | null }
export interface ObsMobileExplorer {
  range: string; generated_at: string; type: ObsMobileExplorerType; viz: ObsMobileExplorerViz; group: string; measure: ObsMobileExplorerMeasure;
  step_seconds: number; covered_from?: string; distinct_capped: boolean; sampled: boolean; lines: number; truncated: boolean;
  types: Array<{ key: ObsMobileExplorerType; label: string; kinds?: string[]; duration?: string }>;
  series: ObsSeries[]; rows: ObsMobileExplorerRow[]; sessions: ObsMobileExplorerSession[]; events: ObsMobileEvent[];
  buckets: Array<{ from: number; to: number | null; count: number }>; funnel: Array<{ name: string; sessions: number }>;
}
export interface ObsMobileIssues { range: string; generated_at: string; truncated: boolean; history_from: string; issues: ObsMobileIssue[] }
export interface ObsMobileIssueSample { time: string; app: string; session: string; version: string; device: string; os: string; screen: string; message: string; user?: string }
export interface ObsMobileIssueDetail {
  range: string; generated_at: string; truncated: boolean; issue: ObsMobileIssue;
  breakdowns: Array<{ key: string; values: ObsNameCount[] }>; attributes: Array<{ key: string; values: ObsNameCount[] }>; users: ObsNameCount[];
  stack: string; samples: ObsMobileIssueSample[]; breadcrumbs: ObsMobileEvent[]; breadcrumb_session?: string;
}
export interface ObsMobile { range: string; lines: number; truncated: boolean; apps: string[]; recent_apps?: string[]; sessions: number; crashes: number; errors: number; failed_requests: number; crash_free: number | null; app_start_p50_ms: number | null; app_start_p95_ms: number | null; versions: ObsMobileBreakdown[]; systems: ObsMobileBreakdown[]; devices: ObsMobileBreakdown[]; audience?: ObsMobileAudience; screens: ObsMobileScreen[]; crash_groups: ObsMobileCrash[]; session_list: ObsMobileSession[]; events: ObsMobileEvent[];
  anrs: number; anr_free: number | null; freezes: number; graphql_errors: number; startup: ObsMobileStartup; screen_perf: ObsMobileScreenPerf[]; operations: ObsMobileOperation[]; networks: ObsMobileNetwork[];
  attributes: ObsMobileAttribute[] | null; custom_events: ObsMobileCustomEvent[] | null; frustrations: ObsMobileFrustration[]; device: ObsMobileDevice; journeys: ObsMobileJourney[]; releases: ObsMobileRelease[]; insights: ObsMobileInsight[] }
export interface ObsRumSession { id: string; app: string; first_seen: string; last_seen: string; events: number; errors: number; failed_requests: number; pages: string[]; browser: string; os: string; trace_id: string }
export interface ObsRumPage { url: string; app: string; events: number; sessions: number; errors: number; failed_requests: number; vitals: ObsRum["vitals"] }
export interface ObsRumExplorer { range: string; lines: number; truncated: boolean; without_session: number; apps: string[]; sessions: ObsRumSession[]; pages: ObsRumPage[]; events: ObsRumEvent[];
  /** Every line read, per tab (views, actions, errors, resources); events lists at most 500. */
  event_counts?: Partial<Record<"views" | "actions" | "errors" | "resources", number>>; events_capped?: boolean }


// Phase 9: endpoint pages, Universal Service Monitoring, scorecards, saved views, notebooks.
export interface ObsEndpointCall { name: string; kind: "database" | "queue" | "service" | "http"; system: string; calls_per_request: number | null; median_ms: number | null; time_per_request_ms: number | null }
/** One downstream of an endpoint, added up over joined sample requests (phase 16.1). */
export interface ObsBreakdownCall {
  name: string; kind: "database" | "queue" | "service" | "http"; system: string;
  requests: number; calls_per_request: number; median_ms: number; time_per_request_ms: number; share_pct: number;
  max_per_request: number; example: string;
  /** The dependency as the service graph names it: a service, else a peer name without an address. */
  peer_id: string; peer: string;
}
/** A call one request made RepeatedCallMin (5) times or more: N+1 for a database (phase 16.2). */
export interface ObsRepeatedCall { name: string; kind: ObsBreakdownCall["kind"]; system: string; requests: number; max_calls: number; max_total_ms: number; example: string }
/** Where an endpoint's time goes, from its last hour's requests joined to their calls. */
export interface ObsRequestBreakdown {
  service: string; endpoint: string; generated_at: string; from: string; to: string;
  sampled: number; joined: number; partial: boolean;
  /** More of the sample is still being joined. */
  pending?: boolean;
  request_ms: number | null; self_ms: number | null;
  calls: ObsBreakdownCall[]; repeated: ObsRepeatedCall[];
}
/** One endpoint's use of a dependency, from its joined requests (phase 16.3). */
export interface ObsServiceCallEndpoint {
  endpoint: string; operation: string; requests: number; joined: number;
  calls_per_request: number; median_ms: number; time_per_request_ms: number; share_pct: number; example: string;
}
export interface ObsServiceCall { kind: ObsBreakdownCall["kind"]; system: string; peer_id: string; peer: string; endpoints: ObsServiceCallEndpoint[] }
/** A service's dependencies by the endpoints that call them; pending endpoints are still being joined. */
export interface ObsServiceCalls { service: string; generated_at: string; endpoints: number; pending: number; unjoined: string[]; calls: ObsServiceCall[] }
export interface ObsEndpointDetail {
  range: string; generated_at: string; service: string; endpoint: string;
  rps: number | null; error_pct: number | null; p50_ms: number | null; p95_ms: number | null; p99_ms: number | null;
  requests: ObsSeries[]; error_pct_series: ObsSeries[]; latency: ObsSeries[];
  calls: ObsEndpointCall[]; calls_capped: boolean; covered_from?: string; traces: ObsTraceSummary[]; error_traces: ObsTraceSummary[];
  /** Where the calls begin while they cover the last hour only: the rest is still being read, or could not be. */
  calls_from?: string;
  /** Phase 15.3. A name for people when the agent could not read a path. */
  display_name?: string;
  latency_buckets?: ObsLatencyBucket[];
  compare?: ObsCompare | null;
  /** The last hour the three fields below cover. */
  recent_from?: string; recent_to?: string;
  slow_traces?: ObsTraceSummary[]; failing_traces?: ObsTraceSummary[];
  status_codes?: ObsEndpointStatus | null;
  /** Parts still being read, and parts that could not be read this time. */
  pending?: ObsEndpointPart[]; unavailable?: ObsEndpointPart[];
}
export type ObsEndpointPart = "calls" | "traces";
export interface ObsEndpointStatus { series: ObsSeries[]; codes: Array<{ code: string; class: "2xx" | "3xx" | "4xx" | "5xx"; rps: number; requests: number }>; covered_from?: string }
export interface ObsUniversalService { namespace: string; workload: string; kind: string; pods: number; rps: number | null; error_pct: number | null; mean_ms: number | null; traced: boolean }
export interface ObsUniversalServices { range: string; generated_at: string; services: ObsUniversalService[]; untraced: number; requests: ObsSeries[]; pending?: string[]; unavailable?: string[] }
export interface ObsScoreCheck { id: string; group: string; pass: boolean | null; detail: string }
export interface ObsServiceScore { service: string; passed: number; known: number; checks: ObsScoreCheck[] }
export interface ObsScorecards { generated_at: string; rules: Array<{ id: string; group: string }>; services: ObsServiceScore[] }
export type ObsSavedViewPage = "logs" | "traces" | "metrics";
export interface ObsSavedView { id: number; page: ObsSavedViewPage; name: string; state: Record<string, unknown>; shared: boolean; created_by: string; updated_at: string; can_edit?: boolean }
export interface ObsNotebookCell {
  type: "text" | "metric" | "logs" | "traces";
  text?: string; chart_type?: ObsWidget["type"]; query?: ObsMetricQuery;
  service?: string; level?: string; search?: string; errors?: boolean; min_ms?: number; trace_id?: string;
}
export interface ObsNotebook { id: number; title: string; cells: ObsNotebookCell[]; created_by: string; updated_by: string; updated_at: string }
/** blocks: the kind of each block in order; excerpt: the start of its first note (both missing from older servers). */
export interface ObsNotebookSummary { id: number; title: string; cells: number; blocks?: ObsNotebookCell["type"][]; excerpt?: string; created_by: string; updated_by: string; updated_at: string }

// Home (phase 14.0): what needs attention in a workspace, one issue per entity.
export interface ObsHealthEntity { kind: "service" | "workload" | "pod" | "node" | "volume" | "check" | "azure" | "workspace" | "database" | "queue"; namespace?: string; name: string }
export interface ObsHealthSignal { source: string; severity: "critical" | "warning" | "info"; title: string; detail: string; reason?: string; since?: string; value?: number; change_pct?: number; view: string; ref?: string }
export interface ObsHealthChange { time: string; kind: string; title: string; detail: string; reason?: string }
export interface ObsHealthIssue { id: string; severity: "critical" | "warning" | "info"; entity: ObsHealthEntity; title: string; since?: string; sources: string[]; signals: ObsHealthSignal[]; changes: ObsHealthChange[] }
export interface ObsHealthSource { key: string; label: string; status: "ok" | "unavailable" | "none" | "pending"; checked: number; unit: string; found: number }
/** pending: the sources read so far, while the others (status "pending") are still read; progress counts the parts. */
export interface ObsHealth { workspace: { cluster: string; project: string }; range: string; generated_at: string; status: "ok" | "warning" | "critical"; counts: { critical: number; warning: number; info: number }; issues: ObsHealthIssue[]; sources: ObsHealthSource[]; releases: ObsHealthChange[]; pending?: boolean; progress?: { done: number; total: number } }

// Incidents (2026-12-17): the work of fixing a problem, opened from what found it.
export type ObsIncidentSeverity = "critical" | "high" | "medium" | "low";
export type ObsIncidentStatus = "open" | "acknowledged" | "resolved";
export interface ObsIncidentEvent { time: string; by: string; kind: "opened" | "acknowledged" | "resolved" | "reopened" | "assigned" | "severity" | "note"; text?: string }
export interface ObsIncident {
  id: number; title: string; service: string; severity: ObsIncidentSeverity; status: ObsIncidentStatus; assignee: string; summary: string;
  issue_id?: string; timeline: ObsIncidentEvent[]; created_by: string; created_at: string; updated_at: string; acknowledged_at?: string; resolved_at?: string;
}
export interface ObsIncidentDraft { title: string; service: string; severity: ObsIncidentSeverity; summary: string; assignee?: string; issue_id?: string }
export interface ObsIncidentChange { status?: ObsIncidentStatus; assignee?: string; severity?: ObsIncidentSeverity; note?: string }

export interface ObservabilityApi {
  workspaces(): Promise<ObsWorkspaces>;
  health(cluster: string, project: string, range: string): Promise<ObsHealth>;
  overview(cluster: string, project: string, range: string): Promise<ObsOverview>;
  service(cluster: string, project: string, service: string, range: string, filter?: { env?: string; version?: string; compare?: ObsCompareMode }): Promise<ObsServiceDetail>;
  workloads(cluster: string, project: string, range: string): Promise<ObsWorkloads>;
  serviceMap(cluster: string, project: string, range: string): Promise<ObsServiceMap>;
  synthetics(cluster: string, project: string, range: string): Promise<ObsSynthetics>;
  databases(cluster: string, project: string, range: string): Promise<ObsDatabases>;
  queues(cluster: string, project: string, range: string): Promise<ObsQueues>;
  logs(cluster: string, project: string, range: string, filter: ObsLogFilter): Promise<ObsLogs>;
  traces(cluster: string, project: string, range: string, filter: ObsTraceFilter): Promise<ObsTraces>;
  spans(cluster: string, project: string, range: string, search: string, round?: number): Promise<ObsSpanHits>;
  traceFlow(cluster: string, project: string, range: string, search: string): Promise<ObsTraceFlow>;
  trace(cluster: string, project: string, traceId: string, connected?: boolean): Promise<ObsTraceDetail>;
  rum(cluster: string, project: string, range: string): Promise<ObsRum>;
  rumExplorer(cluster: string, project: string, range: string, app?: string, session?: string): Promise<ObsRumExplorer>;
  mobile(cluster: string, project: string, range: string, app?: string, session?: string, search?: string): Promise<ObsMobile>;
  mobileCounts(cluster: string, project: string, range: string, app?: string, search?: string): Promise<ObsMobileCounts>;
  mobileFacets(cluster: string, project: string, range: string, app?: string, search?: string): Promise<ObsMobileFacets>;
  mobileIssues(cluster: string, project: string, range: string, app?: string, search?: string): Promise<ObsMobileIssues>;
  mobileIssue(cluster: string, project: string, range: string, id: string, app?: string, search?: string): Promise<{ detail: ObsMobileIssueDetail; can_edit: boolean }>;
  mobileSummary(cluster: string, project: string, range: string, app?: string, search?: string): Promise<ObsMobileSummary>;
  mobileVital(cluster: string, project: string, range: string, vital: string, app?: string, search?: string): Promise<ObsMobileVitalDetail>;
  mobileExplorer(cluster: string, project: string, range: string, q: ObsMobileExplorerQuery, app?: string, search?: string): Promise<ObsMobileExplorer>;
  mobileReplay(cluster: string, project: string, range: string, app: string, session: string): Promise<ObsMobileReplay>;
  mobileReplayData(cluster: string, project: string, range: string, app: string, session: string, from: number, to: number): Promise<ObsMobileReplay>;
  /** where: the stretch (ms since the epoch) the session lies in, so the API reads only that part of the range. */
  webReplay(cluster: string, project: string, range: string, session: string, where?: { since: number; until: number }): Promise<ObsWebReplay>;
  webReplayData(cluster: string, project: string, range: string, session: string, from: number, to: number, where?: { since: number; until: number }): Promise<ObsWebReplay>;
  errors(cluster: string, project: string, range: string): Promise<ObsErrors>;
  errorSamples(cluster: string, project: string, range: string, issue: ObsIssue): Promise<ObsTraces>;
  hosts(cluster: string, project: string, range: string): Promise<ObsHosts>;
  processes(cluster: string, project: string, node?: string): Promise<ObsProcesses>;
  agents(): Promise<ObsAgents>;
  hub(): Promise<ObsHub>;
  agent(cluster: string, name: string, range: string): Promise<ObsAgentDetail>;
  azure(cluster: string, project: string): Promise<ObsAzure>;
  azureResource(cluster: string, project: string, id: string, range: string): Promise<ObsAzureDetail>;
  azureEndpoints(cluster: string, project: string, id: string, range: string): Promise<ObsAzureEndpoints>;
  azureCatalog(refresh?: boolean): Promise<ObsAzureCatalog>;
  /** projectId undefined: every check of the workspace; 0: the whole workspace's own. */
  azureSelection(workspaceId: number, projectId?: number): Promise<ObsAzureSelection>;
  setAzureSelection(workspaceId: number, projectId: number, ids: string[]): Promise<ObsAzureSelection>;
  azureCost(): Promise<ObsAzureCost>;
  profiling(cluster: string, project: string, range: string): Promise<ObsProfiling>;
  profile(cluster: string, project: string, range: string, service: string, filter?: ObsProfileFilter): Promise<ObsProfile>;
  deployments(cluster: string, project: string, range: string): Promise<ObsDeployments>;
  slos(cluster: string, project: string, range: string): Promise<ObsSlos>;
  sloBudget(cluster: string, project: string, service: string): Promise<ObsSloBudget>;
  setSloTarget(cluster: string, project: string, target: Omit<ObsSloTarget, "custom" | "updated_by" | "updated_at">): Promise<ObsSloTarget>;
  resetSloTarget(cluster: string, project: string, service: string): Promise<void>;
  security(cluster: string, project: string, range: string): Promise<ObsSecurity>;
  securityWorkload(cluster: string, project: string, range: string, namespace: string, workload: string, kind: string): Promise<ObsSecurityWorkload>;
  securityPriorities(cluster: string, project: string, range: string): Promise<ObsSecurityPriorities>;
  securityTrend(cluster: string, project: string, range: string): Promise<ObsSecurityTrend>;
  securityOverview(cluster: string, project: string, range: string): Promise<ObsSecurityOverview>;
  securityCluster(cluster: string, project: string, range: string): Promise<{ findings: ObsClusterFinding[] }>;
  securityPrograms(cluster: string, project: string, range: string): Promise<ObsRuntimePrograms>;
  securityChecks(cluster: string, project: string, range: string): Promise<ObsSecurityChecks>;
  securityCheck(cluster: string, project: string, range: string, control: string): Promise<ObsSecurityCheckDetail>;
  securityDecisions(cluster: string, project: string): Promise<{ decisions: ObsFindingDecision[] }>;
  /** One decision on many findings at once. */
  setFindingStates(cluster: string, project: string, keys: string[], status: ObsFindingStatus, reason: string, expiresAt?: string): Promise<void>;
  vulnerability(cluster: string, project: string, range: string, id: string): Promise<ObsVulnerabilityUsage>;
  advisory(cluster: string, project: string, id: string): Promise<ObsAdvisory>;
  hostDetail(cluster: string, project: string, range: string, node: string): Promise<ObsHostDetail>;
  image(cluster: string, project: string, range: string, image: string): Promise<ObsImageUsage>;
  podDetail(cluster: string, project: string, range: string, namespace: string, pod: string): Promise<ObsPodDetail>;
  serviceLinks(cluster: string, project: string, range: string, service: string): Promise<ObsServiceLinks>;
  serviceInsights(cluster: string, project: string, range: string, service: string, filter?: { env?: string; version?: string }): Promise<ObsServiceInsights>;
  setFindingState(cluster: string, project: string, key: string, status: ObsFindingStatus, reason: string, expiresAt?: string): Promise<void>;
  network(cluster: string, project: string, range: string): Promise<ObsNetwork>;
  networkFlows(cluster: string, project: string, range: string): Promise<ObsNetworkFlows>;
  dns(cluster: string, project: string, range: string): Promise<ObsDns>;
  kubernetes(cluster: string, project: string, range: string): Promise<ObsKubernetes>;
  events(cluster: string, project: string, range: string): Promise<ObsEvents>;
  siemSignals(cluster: string, project: string, range: string): Promise<ObsSiemSignals>;
  siemPaths(cluster: string, project: string, range: string): Promise<ObsSiemPaths>;
  siemSignal(cluster: string, project: string, id: number): Promise<ObsSiemSignalDetail>;
  changeSiemSignal(cluster: string, project: string, change: ObsSiemChange): Promise<ObsSiemSignalDetail>;
  siemRules(cluster: string, project: string): Promise<ObsSiemRulesPage>;
  setSiemRuleEnabled(cluster: string, project: string, rule: string, enabled: boolean): Promise<void>;
  saveSiemRule(cluster: string, project: string, rule: ObsSiemRuleDraft): Promise<ObsSiemDetectionRule>;
  deleteSiemRule(cluster: string, project: string, id: string): Promise<void>;
  testSiemRule(cluster: string, project: string, rule: ObsSiemRuleDraft): Promise<ObsSiemRuleTest>;
  watchdog(cluster: string, project: string): Promise<ObsWatchdog>;
  catalog(cluster: string, project: string): Promise<ObsCatalog>;
  saveCatalog(cluster: string, project: string, entry: ObsCatalogEntry): Promise<ObsCatalog>;
  metricsCatalog(cluster: string, project: string): Promise<ObsMetricCatalog>;
  metricLabels(cluster: string, project: string, metric: string): Promise<ObsMetricLabels>;
  metricQuery(cluster: string, project: string, range: string, query: ObsMetricQuery): Promise<ObsMetricResult>;
  dashboards(cluster: string, project: string): Promise<{ dashboards: ObsDashboard[]; can_create: boolean }>;
  dashboard(cluster: string, project: string, id: number): Promise<{ dashboard: ObsDashboard; can_edit: boolean }>;
  saveDashboard(cluster: string, project: string, dashboard: Pick<ObsDashboard, "name" | "widgets" | "variables"> & { id?: number }): Promise<{ dashboard: ObsDashboard; can_edit: boolean }>;
  deleteDashboard(cluster: string, project: string, id: number): Promise<void>;
  logPatterns(cluster: string, project: string, range: string, filter: ObsLogFilter): Promise<ObsLogPatterns>;
  logAnalytics(cluster: string, project: string, range: string, filter: ObsLogFilter, groupBy: string): Promise<ObsLogAnalytics>;
  traceAnalytics(cluster: string, project: string, range: string, groupBy: string, measure: string, service?: string, search?: string): Promise<ObsTraceAnalytics>;
  endpoint(cluster: string, project: string, range: string, service: string, endpoint: string, compare?: ObsCompareMode): Promise<ObsEndpointDetail>;
  endpointBreakdown(cluster: string, project: string, range: string, service: string, endpoint: string): Promise<ObsRequestBreakdown>;
  serviceCalls(cluster: string, project: string, range: string, service: string): Promise<ObsServiceCalls>;
  universalServices(cluster: string, project: string, range: string): Promise<ObsUniversalServices>;
  scorecards(cluster: string, project: string): Promise<ObsScorecards>;
  savedViews(cluster: string, project: string, page: ObsSavedViewPage): Promise<{ views: ObsSavedView[]; can_create: boolean }>;
  saveView(cluster: string, project: string, view: Pick<ObsSavedView, "page" | "name" | "state" | "shared"> & { id?: number }): Promise<{ view: ObsSavedView }>;
  deleteView(cluster: string, project: string, id: number): Promise<void>;
  monitors(cluster: string, project: string): Promise<ObsMonitors>;
  monitorHistory(cluster: string, project: string, range: string, template: string, service: string, pattern: string): Promise<ObsMonitorHistory>;
  saveMonitor(cluster: string, project: string, monitor: ObsMonitorInput, id?: number): Promise<void>;
  deleteMonitor(cluster: string, project: string, id: number): Promise<void>;
  saveSilence(cluster: string, project: string, silence: ObsSilenceInput, id?: number): Promise<void>;
  deleteSilence(cluster: string, project: string, id: number): Promise<void>;
  notebooks(cluster: string, project: string): Promise<{ notebooks: ObsNotebookSummary[]; can_create: boolean }>;
  notebook(cluster: string, project: string, id: number): Promise<{ notebook: ObsNotebook; can_edit: boolean }>;
  saveNotebook(cluster: string, project: string, notebook: Pick<ObsNotebook, "title" | "cells"> & { id?: number }): Promise<{ notebook: ObsNotebook; can_edit: boolean }>;
  deleteNotebook(cluster: string, project: string, id: number): Promise<void>;
  traceFacets(cluster: string, project: string, range: string, search: string): Promise<ObsFacets>;
  logFacets(cluster: string, project: string, range: string, search: string): Promise<ObsFacets>;
  /** part "summary": the samples and stack only (partial), answered before the count is read. */
  issue(cluster: string, project: string, range: string, issue: ObsIssue, part?: "summary"): Promise<{ detail: ObsIssueDetail; state: { status: ObsIssueStatus; updated_by: string; updated_at: string }; can_edit: boolean }>;
  /** Every request to the issue's operation; an older server answers without `traffic`. */
  issueTraffic(cluster: string, project: string, range: string, issue: ObsIssue): Promise<{ traffic?: ObsIssueTraffic }>;
  setIssueStatus(cluster: string, project: string, id: string, status: ObsIssueStatus): Promise<void>;
  incidents(cluster: string, project: string): Promise<{ incidents: ObsIncident[]; can_edit: boolean }>;
  openIncident(cluster: string, project: string, draft: ObsIncidentDraft): Promise<{ incident: ObsIncident; can_edit: boolean }>;
  changeIncident(cluster: string, project: string, id: number, change: ObsIncidentChange): Promise<{ incident: ObsIncident; can_edit: boolean }>;
  source(cluster: string, project: string, ref: ObsSourceRef, frame: { file: string; fn: string; line: number | null }): Promise<ObsSourceAnswer>;
  dbQuery(cluster: string, project: string, range: string, queryId: string): Promise<ObsQueryDetail>;
  dbQueries(cluster: string, project: string, range: string): Promise<ObsQueryMetrics>;
  dbInstance(cluster: string, project: string, range: string, instance: string): Promise<ObsDatabaseInstance>;
  dbQueryMatch(cluster: string, project: string, range: string, traceId: string, spanId: string): Promise<ObsQueryMatch>;
  spanPercentile(cluster: string, project: string, service: string, name: string, durationMs: number, at: number): Promise<{ percentile: number | null }>;
  pod(cluster: string, project: string, range: string, namespace: string, pod: string): Promise<ObsPodMetrics>;
  enrollTokens(): Promise<ObsEnrollToken[]>;
  createEnrollToken(cluster: string, validityDays: number, kind?: ObsEnrollKind): Promise<{ token: string; item: ObsEnrollToken }>;
  revokeEnrollToken(id: number): Promise<void>;
  agentClusters(): Promise<ObsAgentClusters>;
  agentClusterAction(cluster: string, action: ObsAgentAction): Promise<void>;
  forgetAgentHost(cluster: string, host: string): Promise<void>;
  /** The newest host package for an OS, as a .tar.gz. */
  hostPackage(os: "linux" | "windows"): Promise<Blob>;
  setAgentNamespaces(cluster: string, mode: ObsNamespaceMode, namespaces: string[]): Promise<ObsNamespacePolicy>;
  agentApm(cluster: string): Promise<ObsAgentApm>;
  setHostApm(cluster: string, target: string, on: boolean, lang?: string): Promise<Record<string, ObsHostApmChoice>>;
  setAgentApm(cluster: string, namespaces: string[], overrides: Record<string, string>): Promise<ObsApmPolicy>;
  restartApmWorkloads(cluster: string, workloads: ObsApmRestartTarget[]): Promise<{ queued: number }>;
  hubSettings(): Promise<ObsHubSettingsState>;
  syntheticChecks(): Promise<ObsSyntheticChecksState>;
  addSyntheticCheck(check: ObsSyntheticCheck): Promise<ObsSyntheticCheck>;
  updateSyntheticCheck(id: number, check: ObsSyntheticCheck): Promise<ObsSyntheticCheck>;
  deleteSyntheticCheck(id: number): Promise<void>;
  managedDatabases(): Promise<{ databases: ObsManagedDatabase[] }>;
  addManagedDatabase(input: ObsManagedDatabaseInput): Promise<ObsManagedDatabase>;
  /** An empty password keeps the saved one (same monitoring user). */
  updateManagedDatabase(id: number, input: ObsManagedDatabaseInput): Promise<ObsManagedDatabase>;
  deleteManagedDatabase(id: number): Promise<void>;
  addGatusSource(source: ObsGatusSourceInput): Promise<ObsGatusSource>;
  deleteGatusSource(id: number): Promise<void>;
  saveHubSettings(settings: ObsHubSettings): Promise<ObsHubSettingsState>;
  notifySettings(): Promise<ObsNotifySettings>;
  setNotifyEnabled(enabled: boolean, confirm: boolean): Promise<ObsNotifySettings>;
  saveNotifyRoute(route: { team_id: string; chat_id: string }): Promise<ObsNotifyRoute[]>;
  notifyOutbox(): Promise<ObsNotifyMessage[]>;
  notifyChannels(): Promise<{ channels: ObsNotifyChannel[]; email_ready: boolean }>;
  saveNotifyChannel(channel: ObsNotifyChannelInput, id?: number): Promise<ObsNotifyChannel>;
  deleteNotifyChannel(id: number): Promise<void>;
  /** Sends a test message now; sent false carries what the other side said. */
  testNotifyChannel(id: number): Promise<{ sent: boolean; error: string }>;
  grants(): Promise<ObsGrant[]>;
  setGrant(teamId: string, cluster: string, project: string, allowed: boolean): Promise<ObsGrant[]>;
  registry(): Promise<ObsRegistry>;
  createWorkspace(name: string): Promise<ObsRegistry>;
  renameWorkspace(id: number, name: string): Promise<ObsRegistry>;
  deleteWorkspace(id: number): Promise<ObsRegistry>;
  createProject(input: ObsProjectInput): Promise<ObsRegistry>;
  updateProject(id: number, workspaceId: number, name: string): Promise<ObsRegistry>;
  deleteProject(id: number): Promise<ObsRegistry>;
  setWorkspaceTeam(workspaceId: number, teamId: string, allowed: boolean): Promise<ObsRegistry>;
  /** graceHours: how long the project's current keys keep working (0 = stop now). */
  createAppKey(projectId: number, graceHours: number, kind?: "web" | "mobile"): Promise<ObsRegistry>;
  revokeAppKey(id: number): Promise<ObsRegistry>;
  setProjectOrigins(id: number, origins: string[]): Promise<ObsRegistry>;
  setProjectNamespaces(id: number, namespaces: string[]): Promise<ObsRegistry>;
  setMobileSettings(id: number, settings: ObsMobileSettings): Promise<ObsRegistry>;
  /** Folds a web project into a cluster project of its workspace: keys and sites move, the web project goes. */
  mergeProject(id: number, into: number): Promise<ObsRegistry>;
  /** Takes a cluster project's web RUM out into a web project of its own named `name`. */
  splitProject(id: number, name: string, kind: "web" | "mobile"): Promise<ObsRegistry>;
}

const query = (params: Record<string, string>) => new URLSearchParams(params).toString();

/** Drops empty filter fields so they are not sent. */
function defined(params: Record<string, string | undefined>): Record<string, string> {
  return Object.fromEntries(Object.entries(params).filter((entry): entry is [string, string] => Boolean(entry[1])));
}

export const observabilityApi: ObservabilityApi = {
  workspaces: () => apiRequest<ObsWorkspaces>(`${BASE}/workspaces`),
  health: (cluster, project, range) => apiRequest<ObsHealth>(`${BASE}/health?${query({ cluster, project, range })}`),
  // Lists come back null from an API older than the fix for a workspace with no services
  // (a mobile project has no APM); the page reads .length on them.
  overview: (cluster, project, range) => apiRequest<ObsOverview>(`${BASE}/overview?${query({ cluster, project, range })}`)
    .then((o) => ({ ...o, services: o.services ?? [], traffic: o.traffic ?? [], errors: o.errors ?? [], latency: o.latency ?? [] })),
  service: (cluster, project, service, range, filter) => apiRequest<ObsServiceDetail>(`${BASE}/service?${query({ cluster, project, service, range, ...defined({ env: filter?.env, version: filter?.version, compare: filter?.compare }) })}`),
  workloads: (cluster, project, range) => apiRequest<ObsWorkloads>(`${BASE}/workloads?${query({ cluster, project, range })}`),
  serviceMap: (cluster, project, range) => apiRequest<ObsServiceMap>(`${BASE}/map?${query({ cluster, project, range })}`),
  synthetics: (cluster, project, range) => apiRequest<ObsSynthetics>(`${BASE}/synthetics?${query({ cluster, project, range })}`),
  databases: (cluster, project, range) => apiRequest<ObsDatabases>(`${BASE}/databases?${query({ cluster, project, range })}`),
  queues: (cluster, project, range) => apiRequest<ObsQueues>(`${BASE}/queues?${query({ cluster, project, range })}`),
  logs: (cluster, project, range, filter) => apiRequest<ObsLogs>(`${BASE}/logs?${query({ cluster, project, range, ...defined({ service: filter.service, level: filter.level, q: filter.q, trace_id: filter.trace_id, live: filter.live ? "1" : undefined, search: filter.search, before: filter.before }) })}`),
  traces: (cluster, project, range, filter) => apiRequest<ObsTraces>(`${BASE}/traces?${query({ cluster, project, range, ...defined({ service: filter.service, errors: filter.errors ? "1" : undefined, min_ms: filter.min_ms ? String(filter.min_ms) : undefined, search: filter.search, polls: filter.polls ? "1" : undefined, round: filter.round ? String(filter.round) : undefined }) })}`).then(withTraceList),
  spans: (cluster, project, range, search, round) => apiRequest<ObsSpanHits>(`${BASE}/spans?${query({ cluster, project, range, ...defined({ search, round: round ? String(round) : undefined }) })}`).then((b) => ({ ...b, spans: b.spans ?? [] })),
  traceFlow: (cluster, project, range, search) => apiRequest<ObsTraceFlow>(`${BASE}/trace-flow?${query({ cluster, project, range, ...defined({ search }) })}`),
  trace: (cluster, project, traceId, connected) => apiRequest<ObsTraceDetail>(`${BASE}/trace?${query({ cluster, project, trace_id: traceId, ...(connected ? { connected: "1" } : {}) })}`),
  rum: (cluster, project, range) => apiRequest<ObsRum>(`${BASE}/rum?${query({ cluster, project, range })}`),
  mobile: (cluster, project, range, app, session, search) => apiRequest<ObsMobile>(`${BASE}/mobile?${query({ cluster, project, range, ...defined({ app, session_id: session, search: search || undefined }) })}`),
  mobileCounts: (cluster, project, range, app, search) => apiRequest<ObsMobileCounts>(`${BASE}/mobile-counts?${query({ cluster, project, range, ...defined({ app, search: search || undefined }) })}`),
  mobileFacets: (cluster, project, range, app, search) => apiRequest<ObsMobileFacets>(`${BASE}/mobile-facets?${query({ cluster, project, range, ...defined({ app, search: search || undefined }) })}`),
  mobileIssues: (cluster, project, range, app, search) => apiRequest<ObsMobileIssues>(`${BASE}/mobile-issues?${query({ cluster, project, range, ...defined({ app, search: search || undefined }) })}`),
  mobileIssue: (cluster, project, range, id, app, search) => apiRequest(`${BASE}/mobile-issue?${query({ cluster, project, range, id, ...defined({ app, search: search || undefined }) })}`),
  mobileSummary: (cluster, project, range, app, search) => apiRequest<ObsMobileSummary>(`${BASE}/mobile-summary?${query({ cluster, project, range, ...defined({ app, search: search || undefined }) })}`),
  mobileVital: (cluster, project, range, vital, app, search) => apiRequest<ObsMobileVitalDetail>(`${BASE}/mobile-vital?${query({ cluster, project, range, vital, ...defined({ app, search: search || undefined }) })}`),
  mobileExplorer: (cluster, project, range, q, app, search) => {
    const params = new URLSearchParams(query({ cluster, project, range, ...defined({ app, search: search || undefined, type: q.type, viz: q.viz, group: q.group || undefined, measure: q.measure, with: q.with?.length ? q.with.join(",") : undefined }) }));
    for (const step of q.steps ?? []) params.append("step", step);
    return apiRequest<ObsMobileExplorer>(`${BASE}/mobile-explorer?${params.toString()}`);
  },
  mobileReplay: (cluster, project, range, app, session) => apiRequest<ObsMobileReplay>(`${BASE}/mobile-replay?${query({ cluster, project, range, app, session_id: session })}`),
  mobileReplayData: (cluster, project, range, app, session, from, to) => apiRequest<ObsMobileReplay>(`${BASE}/mobile-replay-data?${query({ cluster, project, range, app, session_id: session, from: String(from), to: String(to) })}`),
  webReplay: (cluster, project, range, session, where) => apiRequest<ObsWebReplay>(`${BASE}/web-replay?${query({ cluster, project, range, session_id: session, ...whereOf(where) })}`),
  webReplayData: (cluster, project, range, session, from, to, where) => apiRequest<ObsWebReplay>(`${BASE}/web-replay-data?${query({ cluster, project, range, session_id: session, from: String(from), to: String(to), ...whereOf(where) })}`),
  rumExplorer: (cluster, project, range, app, session) => apiRequest<ObsRumExplorer>(`${BASE}/rum-explorer?${query({ cluster, project, range, ...defined({ app, session_id: session }) })}`),
  errors: (cluster, project, range) => apiRequest<ObsErrors>(`${BASE}/errors?${query({ cluster, project, range })}`),
  errorSamples: (cluster, project, range, issue) => apiRequest<ObsTraces>(`${BASE}/error-samples?${query({ cluster, project, range, service: issue.service, operation: issue.operation, message: issue.message, status: issue.http_status })}`).then(withTraceList),
  hosts: (cluster, project, range) => apiRequest<ObsHosts>(`${BASE}/hosts?${query({ cluster, project, range })}`),
  processes: (cluster, project, node) => apiRequest<ObsProcesses>(`${BASE}/processes?${query({ cluster, project, ...(node ? { node } : {}) })}`),
  agents: () => apiRequest<ObsAgents>(`${BASE}/agents`),
  hub: () => apiRequest<ObsHub>(`${BASE}/hub`),
  agent: (cluster, name, range) => apiRequest<ObsAgentDetail>(`${BASE}/agent?${query({ cluster, name, range })}`),
  azure: (cluster, project) => apiRequest<ObsAzure>(`${BASE}/azure?${query({ cluster, project })}`),
  azureCatalog: (refresh) => apiRequest<ObsAzureCatalog>(`${BASE}/azure-catalog${refresh ? "?refresh=1" : ""}`),
  azureSelection: (workspaceId, projectId) => apiRequest<ObsAzureSelection>(`${BASE}/azure-selection?${query({ workspace_id: String(workspaceId), ...(projectId === undefined ? {} : { project_id: String(projectId) }) })}`),
  setAzureSelection: (workspaceId, projectId, ids) => apiRequest<ObsAzureSelection>(`${BASE}/azure-selection`, { method: "PUT", body: JSON.stringify({ workspace_id: workspaceId, project_id: projectId, ids }) }),
  azureCost: () => apiRequest<ObsAzureCost>(`${BASE}/azure-cost`),
  azureResource: (cluster, project, id, range) => apiRequest<ObsAzureDetail>(`${BASE}/azure-resource?${query({ cluster, project, id, range })}`),
  azureEndpoints: (cluster, project, id, range) => apiRequest<ObsAzureEndpoints>(`${BASE}/azure-endpoints?${query({ cluster, project, id, range })}`),
  profiling: (cluster, project, range) => apiRequest<ObsProfiling>(`${BASE}/profiling?${query({ cluster, project, range })}`),
  profile: (cluster, project, range, service, filter) => apiRequest<ObsProfile>(`${BASE}/profile?${query({ cluster, project, range, service, ...defined({ ...filter, type: filter?.type && filter.type !== "cpu" ? filter.type : undefined, baseline: filter?.baseline === "previous" ? undefined : filter?.baseline }) })}`),
  deployments: (cluster, project, range) => apiRequest<ObsDeployments>(`${BASE}/deployments?${query({ cluster, project, range })}`),
  slos: (cluster, project, range) => apiRequest<ObsSlos>(`${BASE}/slos?${query({ cluster, project, range })}`),
  sloBudget: (cluster, project, service) => apiRequest<ObsSloBudget>(`${BASE}/slo-budget?${query({ cluster, project, service })}`),
  setSloTarget: (cluster, project, target) => apiRequest<ObsSloTarget>(`${BASE}/slo-target?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify(target) }),
  resetSloTarget: async (cluster, project, service) => { await apiRequest(`${BASE}/slo-target?${query({ cluster, project, service })}`, { method: "DELETE" }); },
  security: (cluster, project, range) => apiRequest<ObsSecurity>(`${BASE}/security?${query({ cluster, project, range })}`),
  securityWorkload: (cluster, project, range, namespace, workload, kind) => apiRequest<ObsSecurityWorkload>(`${BASE}/security-workload?${query({ cluster, project, range, namespace, workload, kind })}`),
  securityPriorities: (cluster, project, range) => apiRequest<ObsSecurityPriorities>(`${BASE}/security-priorities?${query({ cluster, project, range })}`),
  securityTrend: (cluster, project, range) => apiRequest<ObsSecurityTrend>(`${BASE}/security-trend?${query({ cluster, project, range })}`),
  securityOverview: (cluster, project, range) => apiRequest<ObsSecurityOverview>(`${BASE}/security-overview?${query({ cluster, project, range })}`),
  securityCluster: (cluster, project, range) => apiRequest<{ findings: ObsClusterFinding[] }>(`${BASE}/security-cluster?${query({ cluster, project, range })}`),
  securityPrograms: (cluster, project, range) => apiRequest<ObsRuntimePrograms>(`${BASE}/security-programs?${query({ cluster, project, range })}`),
  securityChecks: (cluster, project, range) => apiRequest<ObsSecurityChecks>(`${BASE}/security-checks?${query({ cluster, project, range })}`),
  securityCheck: (cluster, project, range, control) => apiRequest<ObsSecurityCheckDetail>(`${BASE}/security-check?${query({ cluster, project, range, control })}`),
  securityDecisions: (cluster, project) => apiRequest<{ decisions: ObsFindingDecision[] }>(`${BASE}/security-decisions?${query({ cluster, project, range: "1h" })}`),
  setFindingStates: async (cluster, project, keys, status, reason, expiresAt) => { await apiRequest(`${BASE}/security-state?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify({ keys, status, reason, expires_at: expiresAt }) }); },
  vulnerability: (cluster, project, range, id) => apiRequest<ObsVulnerabilityUsage>(`${BASE}/vulnerability?${query({ cluster, project, range, id })}`),
  hostDetail: (cluster, project, range, node) => apiRequest<ObsHostDetail>(`${BASE}/host-detail?${query({ cluster, project, range, node })}`),
  advisory: (cluster, project, id) => apiRequest<ObsAdvisory>(`${BASE}/advisory?${query({ cluster, project, id })}`),
  image: (cluster, project, range, image) => apiRequest<ObsImageUsage>(`${BASE}/image?${query({ cluster, project, range, image })}`),
  serviceLinks: (cluster, project, range, service) => apiRequest<ObsServiceLinks>(`${BASE}/service-links?${query({ cluster, project, range, service })}`),
  serviceInsights: (cluster, project, range, service, filter) => apiRequest<ObsServiceInsights>(`${BASE}/service-insights?${query({ cluster, project, range, service, ...(filter?.env ? { env: filter.env } : {}), ...(filter?.version ? { version: filter.version } : {}) })}`),
  podDetail: (cluster, project, range, namespace, pod) => apiRequest<ObsPodDetail>(`${BASE}/pod-detail?${query({ cluster, project, range, namespace, pod })}`),
  setFindingState: async (cluster, project, key, status, reason, expiresAt) => { await apiRequest(`${BASE}/security-state?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify({ key, status, reason, expires_at: expiresAt }) }); },
  network: (cluster, project, range) => apiRequest<ObsNetwork>(`${BASE}/network?${query({ cluster, project, range })}`),
  networkFlows: (cluster, project, range) => apiRequest<ObsNetworkFlows>(`${BASE}/network-flows?${query({ cluster, project, range })}`),
  dns: (cluster, project, range) => apiRequest<ObsDns>(`${BASE}/dns?${query({ cluster, project, range })}`),
  kubernetes: (cluster, project, range) => apiRequest<ObsKubernetes>(`${BASE}/kubernetes?${query({ cluster, project, range })}`),
  events: (cluster, project, range) => apiRequest<ObsEvents>(`${BASE}/events?${query({ cluster, project, range })}`),
  siemSignals: (cluster, project, range) => apiRequest<ObsSiemSignals>(`${BASE}/siem-signals?${query({ cluster, project, range })}`),
  siemPaths: (cluster, project, range) => apiRequest<ObsSiemPaths>(`${BASE}/siem-paths?${query({ cluster, project, range })}`),
  siemSignal: (cluster, project, id) => apiRequest<ObsSiemSignalDetail>(`${BASE}/siem-signal?${query({ cluster, project, id: String(id) })}`),
  changeSiemSignal: (cluster, project, change) => apiRequest<ObsSiemSignalDetail>(`${BASE}/siem-signal?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify(change) }),
  siemRules: (cluster, project) => apiRequest<ObsSiemRulesPage>(`${BASE}/siem-rules?${query({ cluster, project })}`),
  setSiemRuleEnabled: async (cluster, project, rule, enabled) => { await apiRequest(`${BASE}/siem-rule-setting?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify({ rule, enabled }) }); },
  saveSiemRule: (cluster, project, rule) => apiRequest<ObsSiemDetectionRule>(`${BASE}/siem-rule?${query({ cluster, project })}`, { method: rule.id ? "PUT" : "POST", body: JSON.stringify(rule) }),
  deleteSiemRule: async (cluster, project, id) => { await apiRequest(`${BASE}/siem-rule?${query({ cluster, project, id })}`, { method: "DELETE" }); },
  testSiemRule: (cluster, project, rule) => apiRequest<ObsSiemRuleTest>(`${BASE}/siem-rule-test?${query({ cluster, project })}`, { method: "POST", body: JSON.stringify(rule) }),
  watchdog: (cluster, project) => apiRequest<ObsWatchdog>(`${BASE}/watchdog?${query({ cluster, project })}`),
  catalog: (cluster, project) => apiRequest<ObsCatalog>(`${BASE}/catalog?${query({ cluster, project })}`),
  saveCatalog: (cluster, project, entry) => apiRequest<ObsCatalog>(`${BASE}/catalog?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify(entry) }),
  metricsCatalog: (cluster, project) => apiRequest<ObsMetricCatalog>(`${BASE}/metrics-catalog?${query({ cluster, project })}`),
  metricLabels: (cluster, project, metric) => apiRequest<ObsMetricLabels>(`${BASE}/metrics-labels?${query({ cluster, project, metric })}`),
  metricQuery: (cluster, project, range, spec) => apiRequest<ObsMetricResult>(`${BASE}/metrics-query?${query({ cluster, project, range })}`, { method: "POST", body: JSON.stringify(spec) }),
  dashboards: (cluster, project) => apiRequest(`${BASE}/dashboards?${query({ cluster, project })}`),
  dashboard: (cluster, project, id) => apiRequest(`${BASE}/dashboard?${query({ cluster, project, id: String(id) })}`),
  saveDashboard: (cluster, project, dashboard) => apiRequest(`${BASE}/dashboard?${query({ cluster, project, ...defined({ id: dashboard.id ? String(dashboard.id) : undefined }) })}`, {
    method: "PUT",
    body: JSON.stringify({ name: dashboard.name, widgets: dashboard.widgets, variables: dashboard.variables ?? [] }),
  }),
  deleteDashboard: async (cluster, project, id) => { await apiRequest(`${BASE}/dashboard?${query({ cluster, project, id: String(id) })}`, { method: "DELETE" }); },
  logPatterns: (cluster, project, range, filter) => apiRequest<ObsLogPatterns>(`${BASE}/log-patterns?${query({ cluster, project, range, ...defined({ service: filter.service, level: filter.level, q: filter.q, search: filter.search }) })}`),
  logAnalytics: (cluster, project, range, filter, groupBy) => apiRequest<ObsLogAnalytics>(`${BASE}/log-analytics?${query({ cluster, project, range, group_by: groupBy, ...defined({ service: filter.service, level: filter.level, q: filter.q, search: filter.search }) })}`),
  traceAnalytics: (cluster, project, range, groupBy, measure, service, search) => apiRequest<ObsTraceAnalytics>(`${BASE}/trace-analytics?${query({ cluster, project, range, group_by: groupBy, measure, ...defined({ service, search }) })}`),
  traceFacets: (cluster, project, range, search) => apiRequest<ObsFacets>(`${BASE}/trace-facets?${query({ cluster, project, range, ...defined({ search }) })}`),
  logFacets: (cluster, project, range, search) => apiRequest<ObsFacets>(`${BASE}/log-facets?${query({ cluster, project, range, ...defined({ search }) })}`),
  issue: (cluster, project, range, issue, part) => apiRequest(`${BASE}/issue?${query({ cluster, project, range, service: issue.service, operation: issue.operation, message: issue.message, status: issue.http_status, ...defined({ part }) })}`),
  issueTraffic: (cluster, project, range, issue) => apiRequest<{ traffic?: ObsIssueTraffic }>(`${BASE}/issue?${query({ cluster, project, range, service: issue.service, operation: issue.operation, message: issue.message, status: issue.http_status, part: "traffic" })}`),
  source: (cluster, project, ref, frame) => apiRequest<ObsSourceAnswer>(`${BASE}/source?${query({ cluster, project, repository: ref.repository, commit: ref.commit, file: frame.file, fn: frame.fn, line: String(frame.line ?? 0), ...defined({ trace_id: ref.trace_id }) })}`),
  incidents: (cluster, project) => apiRequest(`${BASE}/incidents?${query({ cluster, project })}`),
  openIncident: (cluster, project, draft) => apiRequest(`${BASE}/incident?${query({ cluster, project })}`, { method: "POST", body: JSON.stringify(draft) }),
  changeIncident: (cluster, project, id, change) => apiRequest(`${BASE}/incident?${query({ cluster, project, id: String(id) })}`, { method: "PATCH", body: JSON.stringify(change) }),
  setIssueStatus: async (cluster, project, id, status) => { await apiRequest(`${BASE}/issue-status?${query({ cluster, project })}`, { method: "PUT", body: JSON.stringify({ id, status }) }); },
  endpoint: (cluster, project, range, service, endpoint, compare) => apiRequest<ObsEndpointDetail>(`${BASE}/endpoint?${query({ cluster, project, range, service, endpoint, ...(compare ? { compare } : {}) })}`),
  endpointBreakdown: (cluster, project, range, service, endpoint) => apiRequest<ObsRequestBreakdown>(`${BASE}/endpoint-breakdown?${query({ cluster, project, range, service, endpoint })}`),
  serviceCalls: (cluster, project, range, service) => apiRequest<ObsServiceCalls>(`${BASE}/service-calls?${query({ cluster, project, range, service })}`),
  universalServices: (cluster, project, range) => apiRequest<ObsUniversalServices>(`${BASE}/usm?${query({ cluster, project, range })}`),
  scorecards: (cluster, project) => apiRequest<ObsScorecards>(`${BASE}/scorecards?${query({ cluster, project })}`),
  savedViews: (cluster, project, page) => apiRequest(`${BASE}/saved-views?${query({ cluster, project, page })}`),
  saveView: (cluster, project, view) => apiRequest(`${BASE}/saved-views?${query({ cluster, project, ...defined({ id: view.id ? String(view.id) : undefined }) })}`, {
    method: "PUT",
    body: JSON.stringify({ page: view.page, name: view.name, state: view.state, shared: view.shared }),
  }),
  deleteView: async (cluster, project, id) => { await apiRequest(`${BASE}/saved-views?${query({ cluster, project, id: String(id) })}`, { method: "DELETE" }); },
  monitors: (cluster, project) => apiRequest(`${BASE}/monitors?${query({ cluster, project })}`),
  monitorHistory: (cluster, project, range, template, service, pattern) => apiRequest(`${BASE}/monitor-history?${query({ cluster, project, range, template, ...defined({ service: service || undefined, pattern: pattern || undefined }) })}`),
  saveMonitor: async (cluster, project, monitor, id) => {
    await apiRequest(`${BASE}/monitor?${query({ cluster, project, ...defined({ id: id ? String(id) : undefined }) })}`, { method: "PUT", body: JSON.stringify(monitor) });
  },
  deleteMonitor: async (cluster, project, id) => { await apiRequest(`${BASE}/monitor?${query({ cluster, project, id: String(id) })}`, { method: "DELETE" }); },
  saveSilence: async (cluster, project, silence, id) => {
    await apiRequest(`${BASE}/monitor-silence?${query({ cluster, project, ...defined({ id: id ? String(id) : undefined }) })}`, { method: "PUT", body: JSON.stringify(silence) });
  },
  deleteSilence: async (cluster, project, id) => { await apiRequest(`${BASE}/monitor-silence?${query({ cluster, project, id: String(id) })}`, { method: "DELETE" }); },
  notebooks: (cluster, project) => apiRequest(`${BASE}/notebooks?${query({ cluster, project })}`),
  notebook: (cluster, project, id) => apiRequest(`${BASE}/notebook?${query({ cluster, project, id: String(id) })}`),
  saveNotebook: (cluster, project, notebook) => apiRequest(`${BASE}/notebook?${query({ cluster, project, ...defined({ id: notebook.id ? String(notebook.id) : undefined }) })}`, {
    method: "PUT",
    body: JSON.stringify({ title: notebook.title, cells: notebook.cells }),
  }),
  deleteNotebook: async (cluster, project, id) => { await apiRequest(`${BASE}/notebook?${query({ cluster, project, id: String(id) })}`, { method: "DELETE" }); },
  dbQuery: (cluster, project, range, queryId) => apiRequest<ObsQueryDetail>(`${BASE}/db-query?${query({ cluster, project, range, query_id: queryId })}`),
  dbQueries: (cluster, project, range) => apiRequest<ObsQueryMetrics>(`${BASE}/db-queries?${query({ cluster, project, range })}`),
  dbInstance: (cluster, project, range, instance) => apiRequest<ObsDatabaseInstance>(`${BASE}/db-instance?${query({ cluster, project, range, instance })}`),
  dbQueryMatch: (cluster, project, range, traceId, spanId) => apiRequest<ObsQueryMatch>(`${BASE}/db-query-match?${query({ cluster, project, range, trace_id: traceId, span_id: spanId })}`),
  spanPercentile: (cluster, project, service, name, durationMs, at) => apiRequest(`${BASE}/span-percentile?${query({ cluster, project, service, name, duration_ms: String(durationMs), at: String(Math.floor(at)) })}`),
  pod: (cluster, project, range, namespace, pod) => apiRequest<ObsPodMetrics>(`${BASE}/pod?${query({ cluster, project, range, namespace, pod })}`),
  enrollTokens: async () => (await apiRequest<{ tokens?: ObsEnrollToken[] }>(`${BASE}/enrollment-tokens`)).tokens ?? [],
  createEnrollToken: (cluster, validity_days, kind = "cluster") => apiRequest<{ token: string; item: ObsEnrollToken }>(`${BASE}/enrollment-tokens`, { method: "POST", body: JSON.stringify({ cluster, validity_days, kind }) }),
  revokeEnrollToken: async (id) => { await apiRequest<unknown>(`${BASE}/enrollment-tokens`, { method: "DELETE", body: JSON.stringify({ id }) }); },
  agentClusters: () => apiRequest<ObsAgentClusters>(`${BASE}/agent-clusters`),
  agentClusterAction: async (cluster, action) => { await apiRequest<unknown>(`${BASE}/agent-clusters`, { method: "POST", body: JSON.stringify({ cluster, action }) }); },
  forgetAgentHost: async (cluster, host) => { await apiRequest<unknown>(`${BASE}/agent-clusters?${new URLSearchParams({ cluster, host })}`, { method: "DELETE" }); },
  hostPackage: (os) => apiBlob(`${BASE}/agent-package?os=${os}`),
  setAgentNamespaces: (cluster, mode, namespaces) => apiRequest<ObsNamespacePolicy>(`${BASE}/agent-clusters`, { method: "PUT", body: JSON.stringify({ cluster, mode, namespaces }) }),
  agentApm: (cluster) => apiRequest<ObsAgentApm>(`${BASE}/agent-apm?${query({ cluster })}`),
  setHostApm: (cluster, target, on, lang = "") => apiRequest<{ host_apm: Record<string, ObsHostApmChoice> }>(`${BASE}/agent-clusters`, { method: "PATCH", body: JSON.stringify({ cluster, target, on, lang }) }).then((r) => r.host_apm ?? {}),
  setAgentApm: (cluster, namespaces, overrides) => apiRequest<ObsApmPolicy>(`${BASE}/agent-apm`, { method: "PUT", body: JSON.stringify({ cluster, namespaces, overrides }) }),
  restartApmWorkloads: (cluster, workloads) => apiRequest<{ queued: number }>(`${BASE}/agent-apm`, { method: "POST", body: JSON.stringify({ cluster, workloads: workloads.map(({ namespace, kind, name }) => ({ namespace, kind, name })) }) }),
  hubSettings: () => apiRequest<ObsHubSettingsState>(`${BASE}/hub-settings`),
  syntheticChecks: () => apiRequest<ObsSyntheticChecksState>(`${BASE}/synthetic-checks`),
  addSyntheticCheck: (check) => apiRequest<ObsSyntheticCheck>(`${BASE}/synthetic-checks`, { method: "POST", body: JSON.stringify(check) }),
  updateSyntheticCheck: (id, check) => apiRequest<ObsSyntheticCheck>(`${BASE}/synthetic-checks?${query({ id: String(id) })}`, { method: "PUT", body: JSON.stringify(check) }),
  deleteSyntheticCheck: async (id) => { await apiRequest(`${BASE}/synthetic-checks?${query({ id: String(id) })}`, { method: "DELETE" }); },
  managedDatabases: () => apiRequest<{ databases: ObsManagedDatabase[] }>(`${BASE}/managed-databases`),
  addManagedDatabase: (input) => apiRequest<ObsManagedDatabase>(`${BASE}/managed-databases`, { method: "POST", body: JSON.stringify(input) }),
  updateManagedDatabase: (id, input) => apiRequest<ObsManagedDatabase>(`${BASE}/managed-databases?${query({ id: String(id) })}`, { method: "PUT", body: JSON.stringify(input) }),
  deleteManagedDatabase: async (id) => { await apiRequest(`${BASE}/managed-databases?${query({ id: String(id) })}`, { method: "DELETE" }); },
  addGatusSource: (source) => apiRequest<ObsGatusSource>(`${BASE}/synthetic-checks/gatus`, { method: "POST", body: JSON.stringify(source) }),
  deleteGatusSource: async (id) => { await apiRequest(`${BASE}/synthetic-checks/gatus?${query({ id: String(id) })}`, { method: "DELETE" }); },
  saveHubSettings: (settings) => apiRequest<ObsHubSettingsState>(`${BASE}/hub-settings`, { method: "PUT", body: JSON.stringify(settings) }),
  notifySettings: () => apiRequest<ObsNotifySettings>(`${BASE}/notify-settings`),
  setNotifyEnabled: (enabled, confirm) => apiRequest<ObsNotifySettings>(`${BASE}/notify-settings`, { method: "PUT", body: JSON.stringify({ enabled, confirm }) }),
  saveNotifyRoute: async (route) => (await apiRequest<{ routes?: ObsNotifyRoute[] }>(`${BASE}/notify-routes`, { method: "PUT", body: JSON.stringify(route) })).routes ?? [],
  notifyOutbox: async () => (await apiRequest<{ messages?: ObsNotifyMessage[] }>(`${BASE}/notify-outbox`)).messages ?? [],
  notifyChannels: () => apiRequest(`${BASE}/notify-channels`),
  saveNotifyChannel: async (channel, id) => (await apiRequest<{ channel: ObsNotifyChannel }>(`${BASE}/notify-channel${id ? `?${query({ id: String(id) })}` : ""}`, { method: "PUT", body: JSON.stringify(channel) })).channel,
  deleteNotifyChannel: async (id) => { await apiRequest(`${BASE}/notify-channel?${query({ id: String(id) })}`, { method: "DELETE" }); },
  testNotifyChannel: (id) => apiRequest(`${BASE}/notify-channel-test?${query({ id: String(id) })}`, { method: "POST" }),
  grants: async () => (await apiRequest<{ grants?: ObsGrant[] }>(`${BASE}/access`)).grants ?? [],
  setGrant: async (team_id, cluster, project, allowed) => (await apiRequest<{ grants?: ObsGrant[] }>(`${BASE}/access`, {
    method: "PUT",
    body: JSON.stringify({ team_id, cluster, project, allowed }),
  })).grants ?? [],
  registry: () => apiRequest<ObsRegistry>(`${BASE}/registry`),
  createWorkspace: (name) => apiRequest<ObsRegistry>(`${BASE}/registry-workspace`, { method: "POST", body: JSON.stringify({ name }) }),
  renameWorkspace: (id, name) => apiRequest<ObsRegistry>(`${BASE}/registry-workspace`, { method: "PUT", body: JSON.stringify({ id, name }) }),
  deleteWorkspace: (id) => apiRequest<ObsRegistry>(`${BASE}/registry-workspace?${query({ id: String(id) })}`, { method: "DELETE" }),
  createProject: (input) => apiRequest<ObsRegistry>(`${BASE}/registry-project`, { method: "POST", body: JSON.stringify(input) }),
  updateProject: (id, workspace_id, name) => apiRequest<ObsRegistry>(`${BASE}/registry-project`, { method: "PUT", body: JSON.stringify({ id, workspace_id, name }) }),
  deleteProject: (id) => apiRequest<ObsRegistry>(`${BASE}/registry-project?${query({ id: String(id) })}`, { method: "DELETE" }),
  setWorkspaceTeam: (workspace_id, team_id, allowed) => apiRequest<ObsRegistry>(`${BASE}/registry-team`, { method: "PUT", body: JSON.stringify({ workspace_id, team_id, allowed }) }),
  createAppKey: (project_id, grace_hours, kind) => apiRequest<ObsRegistry>(`${BASE}/registry-app-key`, { method: "POST", body: JSON.stringify({ project_id, grace_hours, kind }) }),
  revokeAppKey: (id) => apiRequest<ObsRegistry>(`${BASE}/registry-app-key?${query({ id: String(id) })}`, { method: "DELETE" }),
  setProjectOrigins: (id, origins) => apiRequest<ObsRegistry>(`${BASE}/registry-origins`, { method: "PUT", body: JSON.stringify({ id, origins }) }),
  setProjectNamespaces: (id, namespaces) => apiRequest<ObsRegistry>(`${BASE}/registry-project-namespaces`, { method: "PUT", body: JSON.stringify({ id, namespaces }) }),
  setMobileSettings: (id, settings) => apiRequest<ObsRegistry>(`${BASE}/registry-mobile-settings`, { method: "PUT", body: JSON.stringify({ id, settings }) }),
  mergeProject: (id, into) => apiRequest<ObsRegistry>(`${BASE}/registry-project-merge`, { method: "POST", body: JSON.stringify({ id, into }) }),
  splitProject: (id, name, kind) => apiRequest<ObsRegistry>(`${BASE}/registry-project-split`, { method: "POST", body: JSON.stringify({ id, name, kind }) }),
};
