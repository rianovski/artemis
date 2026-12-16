// Observability phase 13.2 (and 13.6): why a request failed, read from what
// the error itself says. Deterministic rules over the exception type, its
// message and the HTTP status; each answer names the evidence it matched so
// a reader can tell a certain match from a guess.

import { sqlstateOf } from "./observabilityExplain.ts";

export interface Diagnosis {
  /** What kind of failure this is, in a few words. */
  title: string;
  /** What it means. */
  meaning: string;
  /** What to check, in order. */
  steps: string[];
  /** Where the failure most likely sits. */
  side: "this service" | "a dependency" | "the caller" | "the platform" | "unknown";
  /** The text the rule matched. */
  evidence: string;
}

type Rule = { test: RegExp; title: string; meaning: string; steps: string[]; side: Diagnosis["side"] };

// Ordered: the first rule whose pattern is found in "type: message" wins.
const RULES: Rule[] = [
  { test: /OutOfMemory|OOMKilled|heap out of memory|MemoryError|Cannot allocate memory/i, title: "Out of memory", side: "this service",
    meaning: "The process ran out of memory, either its heap or the container's limit.",
    steps: ["Open the pod (Infrastructure tab of the trace) and compare memory with its limit.", "A steady climb across hours is a leak: take a heap profile.", "A jump on one request is a large payload or query: page or stream it."] },
  { test: /deadline exceeded|DeadlineExceeded|context deadline|timed? ?out|Timeout(Exception|Error)?|ETIMEDOUT|ESOCKETTIMEDOUT|read timeout|\b504\b/i, title: "Timeout", side: "a dependency",
    meaning: "A call waited longer than its time limit. The slow part is usually the callee, not the caller that reported it.",
    steps: ["In the trace below, find the longest child span under the failing one: that is what it waited for.", "Check that dependency's p95 latency and saturation at the same time.", "If the dependency is healthy, the timeout may be shorter than its normal latency."] },
  { test: /ECONNREFUSED|connection refused|Connection refused|ConnectException|actively refused/i, title: "Connection refused", side: "a dependency",
    meaning: "Nothing listened at the address called: the dependency was down, restarting, or the address or port is wrong.",
    steps: ["Check the dependency's pods were ready at that time (restarts, rollouts).", "Check the address and port in the service's configuration.", "Check its Service has ready endpoints."] },
  { test: /ECONNRESET|connection reset|broken pipe|EPIPE|reset by peer|unexpected EOF|EOF occurred|Connection closed/i, title: "Connection dropped", side: "a dependency",
    meaning: "The other side closed the connection mid-request: it restarted, crashed, or an idle timeout in between cut a pooled connection.",
    steps: ["Check whether the dependency restarted at that time.", "If errors cluster after idle periods, lower the client pool's idle timeout below the proxy's or server's."] },
  { test: /no such host|ENOTFOUND|EAI_AGAIN|UnknownHost|Name or service not known|Temporary failure in name resolution|getaddrinfo/i, title: "Name not resolved", side: "the platform",
    meaning: "DNS could not resolve the host name it called.",
    steps: ["Check the host name in configuration for typos and the namespace suffix.", "Check CoreDNS health and the node's DNS if many services see it at once."] },
  { test: /x509|certificate (verify|has expired|signed by unknown)|SSLHandshake|CERT_|SSL routines|TLS handshake/i, title: "TLS certificate problem", side: "a dependency",
    meaning: "The TLS handshake failed: an expired or untrusted certificate, or a name that does not match.",
    steps: ["Check the dependency's certificate expiry and chain (Configuration Mgmt › SSL Certificate).", "Check the client trusts the issuing CA."] },
  { test: /deadlock|Deadlock found|could not serialize|serialization failure|40001|40P01/i, title: "Database deadlock or serialization failure", side: "this service",
    meaning: "Two transactions waited on each other's locks and the database aborted one.",
    steps: ["Retry the transaction: this failure is expected under contention.", "Take locks in the same order in every code path.", "Keep transactions short; move slow work out of them."] },
  { test: /duplicate key|unique constraint|UniqueViolation|23505|Duplicate entry|already exists/i, title: "Duplicate record", side: "this service",
    meaning: "An insert broke a unique constraint: the record already exists.",
    steps: ["Check for retried or double-submitted requests (idempotency).", "Use an upsert where a repeat is legitimate."] },
  { test: /too many (connections|clients)|remaining connection slots|53300|pool (exhausted|timeout)|Timeout waiting for connection|connection pool/i, title: "Connection pool exhausted", side: "a dependency",
    meaning: "No database or HTTP connection was free: the pool or the server's limit is full.",
    steps: ["Check the database's active connections against its limit (Databases view).", "Look for slow queries holding connections.", "Sum every replica's pool size: replicas × pool must stay under the server limit."] },
  { test: /relation .* does not exist|column .* does not exist|no such table|Unknown column|42P01|42703|undefined_table/i, title: "Schema mismatch", side: "this service",
    meaning: "The query names a table or column the database does not have: a migration has not run, or code and schema are out of step.",
    steps: ["Check the latest deploy ran its migration.", "Check which version is live (Deployments) against the schema."] },
  { test: /syntax error at or near|SQLSyntaxError|You have an error in your SQL/i, title: "SQL syntax error", side: "this service",
    meaning: "The database refused the statement as malformed.", steps: ["Open the SQL Queries tab of the failing span to see the statement."] },
  { test: /NullPointer|null reference|NoneType|Cannot read propert(y|ies) of (undefined|null)|undefined is not|nil pointer|nil map|NullReference/i, title: "Null or missing value", side: "this service",
    meaning: "Code used a value that was null or missing. A bug in this service, usually on an input or a response field it assumed is always present.",
    steps: ["Go to the line the stack points at.", "Check what input reached it: the failing span's attributes show the request."] },
  { test: /index out of range|IndexOutOfBounds|ArrayIndexOutOfBounds|list index out of range|out of bounds/i, title: "Index out of range", side: "this service",
    meaning: "Code read past the end of a list or array.", steps: ["Go to the line the stack points at and check the length it assumed."] },
  { test: /ClassCastException|TypeError|InvalidCast|cannot unmarshal|JSON(Decode|Parse)|Unexpected token|json: cannot|is not valid JSON|MismatchedInput/i, title: "Unexpected data shape", side: "a dependency",
    meaning: "A value did not have the type or format the code expected, often a response or message from another service that changed.",
    steps: ["Compare the payload with what the code expects.", "Check whether the producing service deployed a new version just before."] },
  { test: /permission denied|access denied|AccessDenied|Forbidden|EACCES|not authorized|unauthori[sz]ed|\b40[13]\b/i, title: "Not allowed", side: "the caller",
    meaning: "The request was refused for lack of permission: missing or expired credentials, or a role without access.",
    steps: ["Check the token or secret the caller uses has not expired or rotated.", "Check the role or policy grants this operation."] },
  { test: /rate limit|too many requests|\b429\b|throttl/i, title: "Rate limited", side: "a dependency",
    meaning: "The dependency refused the call because the caller sent too many.", steps: ["Add backoff and retry with jitter.", "Check for a retry storm amplifying load."] },
  { test: /no space left|ENOSPC|disk full|DiskFull/i, title: "Disk full", side: "the platform",
    meaning: "A write failed because the disk or volume is full.", steps: ["Check the node's or volume's disk (Hosts, Kubernetes › PVCs).", "Rotate or clean what grows: logs, temp files."] },
  { test: /circuit (breaker )?(is )?open|CallNotPermitted|BrokenCircuit/i, title: "Circuit breaker open", side: "a dependency",
    meaning: "The client stopped calling a dependency after repeated failures. The cause is the dependency's earlier errors.",
    steps: ["Find the dependency the breaker guards and read its errors from just before."] },
  { test: /context canceled|CancelledError|OperationCanceled|AbortError|client disconnected|ClientAbort/i, title: "Cancelled by the caller", side: "the caller",
    meaning: "The caller gave up before the answer: it timed out, or the user navigated away. Usually a symptom of slowness, not a failure here.",
    steps: ["Check this endpoint's latency at that time: callers cancel slow requests.", "Check the caller's own timeout."] },
  { test: /panic|SIGSEGV|segmentation|fatal error/i, title: "Crash", side: "this service",
    meaning: "The process hit an unrecoverable error.", steps: ["Go to the line the stack points at.", "Check the pod's restarts and its last exit code."] },
  { test: /Validation|invalid argument|InvalidArgument|IllegalArgument|ValueError|BadRequest|\b(400|422)\b|unprocessable/i, title: "Invalid input", side: "the caller",
    meaning: "The request's input was rejected as invalid.", steps: ["Check the request the caller sent (span attributes).", "If the input is valid, the validation rule may be too strict."] },
  { test: /not ?found|NoSuchElement|NotFound|EntityNotFound|\b404\b|ENOENT|FileNotFound/i, title: "Not found", side: "the caller",
    meaning: "The requested record, file or route does not exist.", steps: ["Check the id or path in the request.", "If it should exist, check it was created and not deleted."] },
  { test: /unavailable|Service Unavailable|\b50[23]\b|UNAVAILABLE|upstream connect error|no healthy upstream|Bad Gateway/i, title: "Dependency unavailable", side: "a dependency",
    meaning: "A proxy or the dependency answered that it could not serve: no ready backend, or it was overloaded or restarting.",
    steps: ["Check the dependency's ready pods and restarts at that time.", "Check its Service endpoints and any rollout in progress."] },
];

const STATUS: Record<string, Omit<Rule, "test">> = {
  "500": { title: "Internal server error", side: "this service", meaning: "The service failed while handling the request; the cause is in its code or something it called.", steps: ["Read the exception and stack below.", "Check the child spans for a failed dependency call."] },
};

/** Why a request failed, from its exception type, message and HTTP status. */
export function diagnoseError(type: string, message: string, httpStatus = ""): Diagnosis | null {
  const text = `${type ?? ""}: ${message ?? ""}`.trim();
  for (const r of RULES) {
    const m = text.match(r.test);
    if (m) return { title: r.title, meaning: r.meaning, steps: r.steps, side: r.side, evidence: m[0] };
  }
  const sql = sqlstateOf(text);
  if (sql) return { title: `Database: ${sql.title.toLowerCase()}`, meaning: sql.meaning, side: sql.code.startsWith("08") || sql.code.startsWith("53") || sql.code.startsWith("57") || sql.code.startsWith("58") ? "a dependency" : "this service",
    steps: ["Open the SQL Queries tab of the failing span to see the statement.", "The SQLSTATE class names the kind of failure; the full code narrows it in the PostgreSQL documentation."], evidence: `SQLSTATE ${sql.code}` };
  const status = String(httpStatus ?? "").trim();
  if (status) {
    for (const r of RULES) if (r.test.test(status)) return { title: r.title, meaning: r.meaning, steps: r.steps, side: r.side, evidence: `HTTP ${status}` };
    const s = STATUS[status] ?? (Number(status) >= 500 ? STATUS["500"] : null);
    if (s) return { ...s, evidence: `HTTP ${status}` };
  }
  return null;
}

export interface SpanLike { id: string; parent_id: string; error: boolean; depth: number; start_ms: number }

/**
 * Where an error starts in a trace: a failed request usually marks every span
 * up its call chain as failed, so the cause is the deepest failing span with
 * no failing child (the earliest such one when several branches failed).
 * The chain runs from the root down to it, failing spans only.
 */
export function rootCause<T extends SpanLike>(spans: T[]): { cause: T | null; chain: T[]; branches: number } {
  const failing = spans.filter((s) => s.error);
  if (!failing.length) return { cause: null, chain: [], branches: 0 };
  const failingParents = new Set(failing.map((s) => s.parent_id));
  const leaves = failing.filter((s) => !failingParents.has(s.id));
  const cause = [...leaves].sort((a, b) => b.depth - a.depth || a.start_ms - b.start_ms)[0];
  const byId = new Map(spans.map((s) => [s.id, s]));
  const chain: T[] = [];
  for (let s: T | undefined = cause; s; s = byId.get(s.parent_id)) {
    if (s.error) chain.unshift(s);
    if (chain.length > 64) break;
  }
  return { cause, chain, branches: leaves.length };
}
