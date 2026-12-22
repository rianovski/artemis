/** How each AI assistant is told about Artemis's MCP endpoint. */
export interface McpClient { id: string; label: string; where: string; code: string }

const PLACEHOLDER = "<your access token>";
const json = (value: unknown) => JSON.stringify(value, null, 2);

/**
 * Setup per client. Files name the token by reference (an environment
 * variable, VS Code's prompt) because they are often committed; only the
 * commands typed in a terminal carry it.
 */
export function mcpClients(origin: string, secret?: string): McpClient[] {
  const url = `${origin}/api/mcp`;
  const token = secret ?? PLACEHOLDER;
  return [
    { id: "claude", label: "Claude Code", where: "Run in a terminal",
      code: `claude mcp add --transport http artemis ${url} \\\n  --header "Authorization: Bearer ${token}"` },
    { id: "cursor", label: "Cursor", where: "Add to ~/.cursor/mcp.json, and set ARTEMIS_MCP_TOKEN to your token",
      code: json({ mcpServers: { artemis: { url, headers: { Authorization: "Bearer ${env:ARTEMIS_MCP_TOKEN}" } } } }) },
    { id: "vscode", label: "VS Code", where: "Add to .vscode/mcp.json; VS Code asks for your token once",
      code: json({
        inputs: [{ type: "promptString", id: "artemis-token", description: "Artemis access token", password: true }],
        servers: { artemis: { type: "http", url, headers: { Authorization: "Bearer ${input:artemis-token}" } } },
      }) },
    { id: "other", label: "Other", where: "Any client that speaks MCP over streamable HTTP and can send a header",
      code: `URL     ${url}\nHeader  Authorization: Bearer ${token}` },
  ];
}

const DAY = 86_400_000;

/** "Expires in 12 days", for a token's row. */
export function expiryText(expiresAt: string, now = Date.now()): { text: string; soon: boolean } {
  const left = Date.parse(expiresAt) - now;
  if (left <= 0) return { text: "Expired", soon: true };
  const days = Math.ceil(left / DAY);
  return { text: days === 1 ? "Expires within a day" : `Expires in ${days} days`, soon: days <= 3 };
}

/** "Used 3 hours ago"; a token nobody used is worth noticing. */
export function usedText(usedAt: string | null, now = Date.now()): string {
  if (!usedAt) return "Never used";
  const minutes = Math.floor((now - Date.parse(usedAt)) / 60_000);
  if (minutes < 5) return "Used just now";
  if (minutes < 60) return `Used ${minutes} minutes ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `Used ${hours} ${hours === 1 ? "hour" : "hours"} ago`;
  const days = Math.floor(hours / 24);
  return `Used ${days} ${days === 1 ? "day" : "days"} ago`;
}
