// The title an error issue shows: its message, else its HTTP status with the
// status's name, else what failed. Agent spans carry no message, so the status
// is usually what names an issue ("HTTP 502 Bad Gateway").

const STATUS_NAMES: Record<string, string> = {
  "400": "Bad Request", "401": "Unauthorized", "403": "Forbidden", "404": "Not Found", "405": "Method Not Allowed",
  "408": "Request Timeout", "409": "Conflict", "413": "Payload Too Large", "422": "Unprocessable Entity", "429": "Too Many Requests",
  "499": "Client Closed Request", "500": "Internal Server Error", "501": "Not Implemented", "502": "Bad Gateway",
  "503": "Service Unavailable", "504": "Gateway Timeout",
};

export function httpStatusLabel(code: string): string {
  const name = STATUS_NAMES[code];
  return name ? `HTTP ${code} ${name}` : `HTTP ${code}`;
}

export function issueTitle(issue: { message?: string | null; http_status?: string | null }): string {
  // Some frameworks record only the status as the message ("401"): it reads like the others.
  if (issue.message && /^\s*[1-5]\d\d\s*$/.test(issue.message)) return httpStatusLabel(issue.message.trim());
  if (issue.message) return issue.message;
  if (issue.http_status) return httpStatusLabel(issue.http_status);
  return "Failed request (no status or message recorded)";
}
