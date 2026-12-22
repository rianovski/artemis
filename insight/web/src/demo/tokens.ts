import { iso, now } from "./core";

// Demo access tokens: they can be created and revoked in this tab, and open nothing.

const KEY = "artemis-demo-tokens";
interface Token { id: number; name: string; scope: string; created_at: string; expires_at: string; last_used_at: string | null }

function read(): Token[] {
  const saved = sessionStorage.getItem(KEY);
  if (saved) return JSON.parse(saved) as Token[];
  const t = now(), day = 86_400;
  return [
    { id: 2, name: "Claude Code on my laptop", scope: "write", created_at: iso(t - 4 * day), expires_at: iso(t + 26 * day), last_used_at: iso(t - 1200) },
    { id: 1, name: "Cursor", scope: "read", created_at: iso(t - 25 * day), expires_at: iso(t + 5 * day), last_used_at: iso(t - 2 * day) },
  ];
}
const save = (tokens: Token[]) => sessionStorage.setItem(KEY, JSON.stringify(tokens));

export const tokens = () => ({ enabled: true, can_write: true, sign_in_days: 0, tokens: read() });

export function createToken(body: { name: string; scope: string; days: number }) {
  const list = read(), t = now();
  const token: Token = { id: Math.max(0, ...list.map((x) => x.id)) + 1, name: body.name, scope: body.scope, created_at: iso(t), expires_at: iso(t + body.days * 86_400), last_used_at: null };
  save([token, ...list]);
  return { token, secret: "artemis_mcp_demo-only-this-token-opens-nothing" };
}

export function revokeToken(id: number) {
  save(read().filter((x) => x.id !== id));
  return { ok: true };
}
