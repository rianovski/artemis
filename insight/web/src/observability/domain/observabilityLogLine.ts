/**
 * How a log line reads in a table: Loki's level detector often answers
 * "unknown", and structured loggers write one JSON object per line. The row
 * shows the level the line itself names and its message, not the raw object;
 * the side panel still shows the whole line and every field.
 */
export interface LogLineView {
  level: string;
  /** True when the level came from the line rather than from Loki. */
  inferred: boolean;
  message: string;
  /** Fields of a JSON line besides the message and level (0 for plain text). */
  fields: number;
}

const UNSET = new Set(["", "unknown", "unspecified", "none", "-"]);
const LEVEL_KEYS = ["level", "severity", "lvl", "loglevel", "log.level", "levelname", "@l", "severity_text", "SeverityText"];
const MESSAGE_KEYS = ["msg", "message", "@m", "@mt", "text", "Message", "log", "body", "error"];

/** One spelling per level, matching what the level colours understand. */
export function normalLevel(raw: string): string {
  const l = raw.trim().toLowerCase();
  if (/^(err|error|fail|failed|fatal|panic|crit|critical|alert|emerg|emergency)$/.test(l)) return l === "fatal" || l === "panic" ? "fatal" : l.startsWith("crit") ? "critical" : "error";
  if (/^(warn|warning)$/.test(l)) return "warn";
  if (/^(info|information|informational|notice)$/.test(l)) return "info";
  if (/^(debug|dbug|trace|trce|verbose)$/.test(l)) return l.startsWith("tr") ? "trace" : "debug";
  // Numeric levels: pino/bunyan (10..60) and syslog (0..7).
  const n = Number(l);
  if (l !== "" && Number.isFinite(n)) {
    if (n >= 10) return n >= 60 ? "fatal" : n >= 50 ? "error" : n >= 40 ? "warn" : n >= 30 ? "info" : n >= 20 ? "debug" : "trace";
    return n <= 3 ? "error" : n === 4 ? "warn" : n <= 6 ? "info" : "debug";
  }
  return "";
}

const TEXT_LEVEL = /(?:^|[\s[(|"'=:])(ERROR|ERR|FATAL|PANIC|CRITICAL|CRIT|WARN|WARNING|INFO|DEBUG|TRACE)(?=$|[\s\])|"':,])/;
// ASP.NET's console logger and similar: "info: Microsoft.Hosting…", "fail: …".
const PREFIX_LEVEL = /^(info|warn|fail|crit|dbug|trce|error|debug):/i;
// klog/glog: "E1111 06:29:05.123 …".
const KLOG_LEVEL = /^([IWEF])\d{4} \d{2}:\d{2}:\d{2}/;

function levelFromText(text: string): string {
  const head = text.slice(0, 160);
  const prefix = PREFIX_LEVEL.exec(head);
  if (prefix) return normalLevel(prefix[1]);
  const klog = KLOG_LEVEL.exec(head);
  if (klog) return { I: "info", W: "warn", E: "error", F: "fatal" }[klog[1]] ?? "";
  const pair = /\b(?:level|lvl|severity)=["']?([A-Za-z]+)/i.exec(head);
  if (pair) return normalLevel(pair[1]);
  const word = TEXT_LEVEL.exec(head);
  return word ? normalLevel(word[1]) : "";
}

function field(obj: Record<string, unknown>, key: string): unknown {
  if (key in obj) return obj[key];
  // "log.level" also as { log: { level } }.
  const [head, ...rest] = key.split(".");
  if (rest.length && obj[head] && typeof obj[head] === "object") return field(obj[head] as Record<string, unknown>, rest.join("."));
  return undefined;
}

// Access logs written as JSON (Echo, Gin, zap middleware, ingress) carry no
// message: the request itself is the message, and its status is the level.
const METHOD_KEYS = ["method", "http_method", "request_method", "http.method"];
const PATH_KEYS = ["uri", "path", "url", "request_uri", "http.target", "http.url"];
const STATUS_KEYS = ["status", "status_code", "http_status", "http.status_code"];
const LATENCY_KEYS = ["latency_human", "duration_human", "latency", "duration", "elapsed"];

function first(obj: Record<string, unknown>, keys: string[]): { key: string; value: string } | null {
  for (const k of keys) {
    const v = field(obj, k);
    if ((typeof v === "string" && v.trim() !== "") || typeof v === "number") return { key: k, value: String(v) };
  }
  return null;
}

function accessLine(obj: Record<string, unknown>): { message: string; level: string; used: number } | null {
  const method = first(obj, METHOD_KEYS);
  const path = first(obj, PATH_KEYS);
  const status = first(obj, STATUS_KEYS);
  if (!method || !path || !status || !/^\d{3}$/.test(status.value)) return null;
  const latency = first(obj, LATENCY_KEYS);
  // A bare number is nanoseconds in Echo and zap; a string already has its unit.
  const took = latency ? (/^\d+$/.test(latency.value) ? `${(Number(latency.value) / 1e6).toFixed(Number(latency.value) < 1e7 ? 1 : 0)} ms` : latency.value) : "";
  const code = Number(status.value);
  return {
    message: `${method.value.toUpperCase()} ${path.value.split("?")[0]} → ${code}${took ? ` · ${took}` : ""}`,
    level: code >= 500 ? "error" : code >= 400 ? "warn" : "info",
    used: 3 + (latency ? 1 : 0),
  };
}

export function readLogLine(level: string, message: string): LogLineView {
  const given = normalLevel(level) || (UNSET.has(level.trim().toLowerCase()) ? "" : level.trim().toLowerCase());
  const text = message.trim();
  if (text.startsWith("{") && text.endsWith("}")) {
    try {
      const obj = JSON.parse(text) as Record<string, unknown>;
      if (obj && typeof obj === "object" && !Array.isArray(obj)) {
        const levelKey = LEVEL_KEYS.find((k) => typeof field(obj, k) === "string" || typeof field(obj, k) === "number");
        const messageKey = MESSAGE_KEYS.find((k) => typeof obj[k] === "string" && (obj[k] as string).trim() !== "");
        const fromJson = levelKey ? normalLevel(String(field(obj, levelKey))) : "";
        const access = messageKey ? null : accessLine(obj);
        if (access) {
          const lvl = given || fromJson || access.level;
          return { level: lvl, inferred: !given && Boolean(lvl), message: access.message, fields: Math.max(0, Object.keys(obj).length - access.used - (levelKey ? 1 : 0)) };
        }
        const used = [levelKey, messageKey].filter(Boolean).length;
        const msg = messageKey ? (obj[messageKey] as string) : text;
        const lvl = given || fromJson || (messageKey ? levelFromText(msg) : "");
        return { level: lvl, inferred: !given && Boolean(lvl), message: msg, fields: messageKey ? Math.max(0, Object.keys(obj).length - used) : 0 };
      }
    } catch { /* not JSON: read as text */ }
  }
  const lvl = given || levelFromText(text);
  return { level: lvl, inferred: !given && Boolean(lvl), message, fields: 0 };
}
