import { type ApiClient } from "./client.ts";

/**
 * Third native (non-iframe) lab-pm module client: Incident Management.
 * Talks to /api/console/incident-management/* on this app's own Go
 * core -- see
 * services/core-api/internal/operationhttp/console_pm_incidents_handler.go.
 * Contract source of truth is lab-pm's own
 * backend/src/routes/incidents.js.
 */

const BASE_PATH = "/api/console/incident-management";
const INCIDENTS_PATH = `${BASE_PATH}/incidents`;
const SEVERITY_RULES_PATH = `${BASE_PATH}/severity-rules`;

/** The only values the Rules Set form's Type dropdown offers. */
export const SEVERITY_RULE_TYPES = ["Availability", "Utilization", "Performance", "Errors"] as const;
export type SeverityRuleType = (typeof SEVERITY_RULE_TYPES)[number];

export interface ConsoleIncidentEntry {
  tag_id: string;
  ip: string;
  issue_type: string;
  hostname: string;
  source: string;
  category: string;
  env: string;
  id: number;
  issue_time?: string;
  updated_at?: string;
  updated_time?: string;
  title?: string;
  status?: string;
  pic?: string;
  requester?: string;
  product?: string;
  project_name?: string;
  service?: string;
  resource?: string;
  url_monitoring?: string;
  usage?: string;
  notes?: string;
  work_status?: string;
  severity?: string;
  issue_details_rca?: string;
  troubleshoot?: string;
}

export interface ConsoleIncidentEvent {
  id: number;
  tag_id: string;
  case_id?: number;
  title?: string;
  alert_status?: string;
  severity?: string;
  issue_time?: string;
  source?: string;
}

export interface ConsoleIncidentHourlyStat {
  hour: number;
  count: number;
}

export interface ConsoleIncidentDetail extends ConsoleIncidentEntry {
  incident_description?: string;
  incident_message?: string;
  issue_details_rca?: string;
  troubleshoot?: string;
  troubleshoot_suggestions?: string[];
  history: ConsoleIncidentEntry[];
  events?: ReadonlyArray<ConsoleIncidentEvent>;
  hourlyStats: ConsoleIncidentHourlyStat[];
  url_autofixing: string | null;
}

export interface ConsoleIncidentSeverityStats {
  critical: number;
  high: number;
  medium: number;
  low: number;
}

export interface ConsoleIncidentStats {
  total_alerts?: number;
  total: number;
  firing: number;
  acknowledge: number;
  autofixing: number;
  resolved: number;
  severities?: ConsoleIncidentSeverityStats;
  sources: { source: string; count: number }[];
  types: { type: string; count: number }[];
  categories: { category: string; count: number }[];
}

export interface ConsoleIncidentFilters {
  status?: string;
  source?: string;
  type?: string;
  category?: string;
  search?: string;
  time_range?: string;
  start_date?: string;
  end_date?: string;
  page?: number;
  limit?: number;
}

export interface ConsoleIncidentListResult {
  total: number;
  page: number;
  limit: number;
  incidents: ConsoleIncidentEntry[];
}

export interface ConsoleIncidentCreatePayload {
  hostname?: string;
  ip?: string;
  category?: string;
  issue_type?: string;
  title?: string;
  source?: string;
  status?: string;
  pic?: string;
  requester?: string;
  product?: string;
  project_name?: string;
  severity?: string;
  notes?: string;
  issue_details?: string;
}

export interface ConsoleIncidentUpdatePayload {
  pic?: string | null;
  work_status?: string | null;
  troubleshoot?: string | null;
  issue_details_rca?: string | null;
  status?: string | null;
  category?: string | null;
  product?: string | null;
  project_name?: string | null;
  requester?: string | null;
  issue_type?: string | null;
  notes?: string | null;
}

export interface OpsChatMessageDto {
  id: number;
  session_id: string;
  user_message: string;
  ai_response: string;
  created_at: string;
}

export interface OpsChatPayload {
  session_id: string;
  message: string;
  context?: {
    tag_id?: string;
    hostname?: string;
    issue_type?: string;
    category?: string;
    ip?: string;
    source?: string;
    status?: string;
    incident_description?: string;
    rca?: string;
    troubleshoot?: string;
  };
}

export interface OpsChatResponseDto {
  session_id: string;
  reply: string;
}

/** One row of incident_management.severity_rules -- the Rules Set CMS. */
export interface SeverityRuleDto {
  id: number;
  category: string;
  type: string;
  tools: string;
  parameter_name: string;
  threshold_rule: string;
  evaluation_frequency: string;
  alert_condition: string;
  metric_type: string;
  source: string;
  severity: string;
  created_at?: string;
}

export interface SeverityRulePayload {
  category: string;
  type: string;
  tools: string;
  parameter_name: string;
  threshold_rule: string;
  evaluation_frequency: string;
  alert_condition: string;
  metric_type: string;
  source: string;
  severity: string;
}

export interface ConsoleIncidentApi {
  stats(filters?: ConsoleIncidentFilters): Promise<ConsoleIncidentStats>;
  list(filters?: ConsoleIncidentFilters): Promise<ConsoleIncidentListResult>;
  get(id: string | number, statsDate?: string): Promise<ConsoleIncidentDetail>;
  create(payload: ConsoleIncidentCreatePayload): Promise<ConsoleIncidentEntry>;
  update(id: string | number, payload: ConsoleIncidentUpdatePayload): Promise<ConsoleIncidentEntry>;
  remove(id: string | number): Promise<void>;
  rcaSuggestions(): Promise<string[]>;
  troubleshootSuggestions(params: { hostname?: string; issue_type?: string }): Promise<string[]>;
  saveAutofixing(payload: { hostname: string; issue_type: string; url_autofixing: string }): Promise<void>;
  chat(payload: OpsChatPayload): Promise<OpsChatResponseDto>;
  chatHistory(sessionId: string): Promise<OpsChatMessageDto[]>;
  clearChatHistory(sessionId: string): Promise<void>;
  autoAssignActive(): Promise<{ assigned: number }>;
  listSeverityRules(): Promise<SeverityRuleDto[]>;
  createSeverityRule(payload: SeverityRulePayload): Promise<SeverityRuleDto>;
  updateSeverityRule(id: number, payload: SeverityRulePayload): Promise<SeverityRuleDto>;
  deleteSeverityRule(id: number): Promise<void>;
}

const JSON_HEADERS = { "Content-Type": "application/json" } as const;

async function readJsonOrThrow<T>(response: Response, fallbackMessage: string): Promise<T> {
  const data = (await response.json().catch(() => null)) as (T & { error?: string }) | null;
  if (!response.ok) {
    throw new Error((data && typeof data === "object" && "error" in data && typeof data.error === "string" && data.error) || fallbackMessage);
  }
  return data as T;
}

export function createConsoleIncidentApi(client: ApiClient): ConsoleIncidentApi {
  return {
    async stats(filters = {}) {
      const params = new URLSearchParams();
      if (filters.status) params.set("status", filters.status);
      if (filters.source) params.set("source", filters.source);
      if (filters.type) params.set("type", filters.type);
      if (filters.category) params.set("category", filters.category);
      if (filters.search) params.set("search", filters.search);
      if (filters.time_range) params.set("time_range", filters.time_range);
      if (filters.start_date) params.set("start_date", filters.start_date);
      if (filters.end_date) params.set("end_date", filters.end_date);
      const query = params.toString();
      const response = await client.authorizedFetch(`${BASE_PATH}/stats${query ? `?${query}` : ""}`);
      return readJsonOrThrow<ConsoleIncidentStats>(response, "Failed to load incident stats.");
    },
    async list(filters = {}) {
      const params = new URLSearchParams();
      if (filters.status) params.set("status", filters.status);
      if (filters.source) params.set("source", filters.source);
      if (filters.type) params.set("type", filters.type);
      if (filters.category) params.set("category", filters.category);
      if (filters.search) params.set("search", filters.search);
      if (filters.time_range) params.set("time_range", filters.time_range);
      if (filters.start_date) params.set("start_date", filters.start_date);
      if (filters.end_date) params.set("end_date", filters.end_date);
      if (filters.page) params.set("page", String(filters.page));
      if (filters.limit) params.set("limit", String(filters.limit));
      const query = params.toString();
      const response = await client.authorizedFetch(`${INCIDENTS_PATH}${query ? `?${query}` : ""}`);
      return readJsonOrThrow<ConsoleIncidentListResult>(response, "Failed to load incidents.");
    },
    async get(id, statsDate) {
      const query = statsDate ? `?statsDate=${encodeURIComponent(statsDate)}` : "";
      const response = await client.authorizedFetch(`${INCIDENTS_PATH}/${encodeURIComponent(String(id))}${query}`);
      return readJsonOrThrow<ConsoleIncidentDetail>(response, "Failed to load incident detail.");
    },
    async create(payload) {
      const response = await client.authorizedFetch(INCIDENTS_PATH, {
        method: "POST",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      return readJsonOrThrow<ConsoleIncidentEntry>(response, "Failed to create incident.");
    },
    async update(id, payload) {
      const response = await client.authorizedFetch(`${INCIDENTS_PATH}/${encodeURIComponent(String(id))}`, {
        method: "PATCH",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      return readJsonOrThrow<ConsoleIncidentEntry>(response, "Failed to update incident.");
    },
    async remove(id) {
      const response = await client.authorizedFetch(`${INCIDENTS_PATH}/${encodeURIComponent(String(id))}`, {
        method: "DELETE",
      });
      if (!response.ok && response.status !== 204) {
        throw new Error("Failed to delete incident.");
      }
    },
    async rcaSuggestions() {
      const response = await client.authorizedFetch(`${BASE_PATH}/rca-suggestions`);
      return readJsonOrThrow<string[]>(response, "Failed to load RCA suggestions.");
    },
    async troubleshootSuggestions({ hostname, issue_type }) {
      const params = new URLSearchParams();
      if (hostname) params.set("hostname", hostname);
      if (issue_type) params.set("issue_type", issue_type);
      const query = params.toString();
      const response = await client.authorizedFetch(`${BASE_PATH}/troubleshoot-suggestions${query ? `?${query}` : ""}`);
      return readJsonOrThrow<string[]>(response, "Failed to load troubleshoot suggestions.");
    },
    async saveAutofixing(payload) {
      const response = await client.authorizedFetch(`${BASE_PATH}/autofixing`, {
        method: "POST",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      if (!response.ok) {
        throw new Error("Failed to save autofixing URL.");
      }
    },
    async chat(payload) {
      const response = await client.authorizedFetch(`${BASE_PATH}/chat`, {
        method: "POST",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      return readJsonOrThrow<OpsChatResponseDto>(response, "Failed to send chat message to Ops AI.");
    },
    async chatHistory(sessionId) {
      const response = await client.authorizedFetch(`${BASE_PATH}/chat/history?session_id=${encodeURIComponent(sessionId)}`);
      return readJsonOrThrow<OpsChatMessageDto[]>(response, "Failed to load Ops AI chat history.");
    },
    async clearChatHistory(sessionId) {
      const response = await client.authorizedFetch(`${BASE_PATH}/chat/history?session_id=${encodeURIComponent(sessionId)}`, {
        method: "DELETE",
      });
      if (!response.ok) {
        throw new Error("Failed to clear chat history.");
      }
    },
    async autoAssignActive() {
      const response = await client.authorizedFetch(`${INCIDENTS_PATH}/auto-assign`, {
        method: "POST",
        headers: { ...JSON_HEADERS },
      });
      return readJsonOrThrow<{ assigned: number }>(response, "Failed to auto-assign active incidents.");
    },
    async listSeverityRules() {
      const response = await client.authorizedFetch(SEVERITY_RULES_PATH);
      return readJsonOrThrow<SeverityRuleDto[]>(response, "Failed to load severity rules.");
    },
    async createSeverityRule(payload) {
      const response = await client.authorizedFetch(SEVERITY_RULES_PATH, {
        method: "POST",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      return readJsonOrThrow<SeverityRuleDto>(response, "Failed to create severity rule.");
    },
    async updateSeverityRule(id, payload) {
      const response = await client.authorizedFetch(`${SEVERITY_RULES_PATH}/${id}`, {
        method: "PUT",
        headers: { ...JSON_HEADERS },
        body: JSON.stringify(payload),
      });
      return readJsonOrThrow<SeverityRuleDto>(response, "Failed to update severity rule.");
    },
    async deleteSeverityRule(id) {
      const response = await client.authorizedFetch(`${SEVERITY_RULES_PATH}/${id}`, { method: "DELETE" });
      if (!response.ok) {
        throw new Error("Failed to delete severity rule.");
      }
    },
  };
}
