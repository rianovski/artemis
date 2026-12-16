// The HTTP request a span describes, as Datadog's "HTTP Requests" section
// shows it: method, status, the URL as requested and the User-Agent.
//
// Agent spans (0.16.7+) carry `url.path` as requested, `http.route` (its
// shape), `url.query` with secret values already replaced, `artemis.http.host`
// and `user_agent.original`. SDK spans carry `url.full`/`http.url` or the
// older `http.target`/`http.host`/`http.user_agent`. Whatever the source, a
// query value whose key or shape looks secret is redacted again here, so an
// SDK that sends a token in its URL does not put it on the page.

export type HttpRequest = {
  method: string;
  status: string;
  /** host + path + ?query, as the request named it; "" when no path is known. */
  url: string;
  host: string;
  path: string;
  route: string;
  query: Array<[string, string]>;
  userAgent: string;
  client: ClientKind | null;
};

export type ClientKind = { kind: "bot" | "probe" | "tool" | "browser" | "app"; name: string };

const SECRET_PARTS = ["pass", "pwd", "secret", "token", "auth", "signature", "signed", "session", "cookie", "jwt", "bearer", "credential"];
const SECRET_KEYS = ["key", "code", "otp", "pin", "sig", "nik", "ssn", "ticket"];
export const REDACTED = "<redacted>";

export function secretKey(key: string): boolean {
  const k = key.toLowerCase();
  return SECRET_PARTS.some((p) => k.includes(p)) || SECRET_KEYS.includes(k) || k.endsWith("_key") || k.endsWith("-key") || k.endsWith("apikey");
}

function secretValue(value: string): boolean {
  if (value === REDACTED) return false;
  const v = value.replace(/%40/gi, "@");
  return v.startsWith("eyJ") || v.includes("@") || (value.length >= 32 && /^[A-Za-z0-9\-_.%+/=]+$/.test(value));
}

function decode(text: string): string {
  try {
    return decodeURIComponent(text.replace(/\+/g, " "));
  } catch {
    return text;
  }
}

/** A query string's parameters, decoded, secret values replaced. */
export function queryParams(query: string): Array<[string, string]> {
  return query.replace(/^\?/, "").split("#")[0].split("&").filter(Boolean).map((pair) => {
    const at = pair.indexOf("=");
    const key = decode(at < 0 ? pair : pair.slice(0, at));
    const raw = at < 0 ? "" : pair.slice(at + 1);
    return [key, secretKey(key) || secretValue(raw) ? REDACTED : decode(raw)] as [string, string];
  });
}

function encodeQuery(params: Array<[string, string]>): string {
  return params.map(([k, v]) => (v === "" ? encodeURIComponent(k) : `${encodeURIComponent(k)}=${v === REDACTED ? v : encodeURIComponent(v)}`)).join("&");
}

/** Bots, probes and tools first: a crawler hitting page 378 reads differently from a person. */
export function clientOf(userAgent: string): ClientKind | null {
  const ua = userAgent.trim();
  if (!ua) return null;
  const probe = /kube-probe|elb-healthchecker|googlehc|health ?check|blackbox exporter|uptime|pingdom|statuscake|gatus/i.exec(ua);
  if (probe) return { kind: "probe", name: probe[0] };
  const bot = /([A-Za-z0-9._-]*(?:bot|crawler|spider|slurp|crawl)[A-Za-z0-9._-]*)(?:\/[\w.]+)?/i.exec(ua);
  if (bot) return { kind: "bot", name: bot[1] };
  const tool = /^(curl|wget|python-requests|python-urllib|go-http-client|okhttp|axios|node-fetch|undici|java|apache-httpclient|postmanruntime|insomnia|dart|reactornetty|got)\b/i.exec(ua);
  if (tool) return { kind: /okhttp|dart/i.test(tool[1]) ? "app" : "tool", name: tool[1] };
  if (/mozilla\//i.test(ua)) {
    // Edge and Opera also say Chrome and Safari, so the more specific name wins.
    const browsers: Array<[string, string]> = [["Edg", "Edge"], ["OPR", "Opera"], ["SamsungBrowser", "Samsung Internet"], ["Firefox", "Firefox"], ["CriOS", "Chrome"], ["Chrome", "Chrome"], ["Safari", "Safari"]];
    const browser = browsers.find(([token]) => ua.includes(`${token}/`));
    return { kind: "browser", name: browser ? browser[1] : "Browser" };
  }
  return { kind: "app", name: ua.split(/[\s/;(]/)[0] || ua };
}

function hostOf(raw: string): string {
  return raw.trim().toLowerCase().replace(/:\d+$/, "").replace(/\.$/, "");
}

/** The span's HTTP request, or null when it is not an HTTP span. */
export function httpRequestOf(attributes: Record<string, string>): HttpRequest | null {
  const a = attributes;
  const method = a["http.request.method"] || a["http.method"] || "";
  const status = a["http.response.status_code"] || a["http.status_code"] || "";
  const full = a["url.full"] || a["http.url"] || "";
  let host = "";
  let path = a["url.path"] || "";
  let query = a["url.query"] || "";
  if (full) {
    try {
      const u = new URL(full);
      host = u.host;
      path = path || u.pathname;
      query = query || u.search.slice(1);
    } catch {
      /* not absolute: read below as a target */
    }
  }
  const target = a["http.target"] || (!path && full && !full.includes("://") ? full : "");
  if (target) {
    const at = target.indexOf("?");
    path = path || (at < 0 ? target : target.slice(0, at)).split("#")[0];
    query = query || (at < 0 ? "" : target.slice(at + 1));
  }
  host = hostOf(host || a["artemis.http.host"] || a["http.host"] || a["url.domain"] || "");
  const route = a["http.route"] || "";
  const userAgent = a["user_agent.original"] || a["http.user_agent"] || "";
  if (!method && !path && !status && !route) return null;
  const params = queryParams(query);
  const qs = encodeQuery(params);
  const url = path ? `${host}${path}${qs ? `?${qs}` : ""}` : "";
  return { method, status, url, host, path, route, query: params, userAgent, client: clientOf(userAgent) };
}

/** Attributes the HTTP section already shows, left out of the generic list below it. */
export const HTTP_SHOWN = new Set([
  "http.request.method", "http.method", "http.response.status_code", "http.status_code", "url.full", "http.url",
  "url.path", "url.query", "http.target", "http.route", "user_agent.original", "http.user_agent", "artemis.http.host", "http.host", "url.domain",
]);
