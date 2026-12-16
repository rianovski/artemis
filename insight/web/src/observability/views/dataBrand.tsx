// Small marks for the data stores the Databases and Queues pages list, so an
// engine reads at a glance the way a browser or OS logo does. Drawn as simple
// shapes in each project's colour, not copies of the trademarks.

type Mark = { size?: number };

function PostgresMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <ellipse cx="12" cy="6" rx="7.5" ry="3" fill="#336791" />
    <path d="M4.5 6v12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3V6c0 1.7-3.4 3-7.5 3S4.5 7.7 4.5 6Z" fill="#336791" />
    <path d="M4.5 12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3" fill="none" stroke="#fff" strokeWidth="1.3" />
    <ellipse cx="12" cy="6" rx="5.5" ry="1.7" fill="#fff" opacity=".35" />
  </svg>;
}

function MySQLMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <ellipse cx="12" cy="6" rx="7.5" ry="3" fill="#00758F" />
    <path d="M4.5 6v12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3V6c0 1.7-3.4 3-7.5 3S4.5 7.7 4.5 6Z" fill="#00758F" />
    <path d="M4.5 12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3" fill="none" stroke="#F29111" strokeWidth="1.5" />
    <ellipse cx="12" cy="6" rx="5.5" ry="1.7" fill="#fff" opacity=".35" />
  </svg>;
}

function SqlServerMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <ellipse cx="12" cy="6" rx="7.5" ry="3" fill="#A91D22" />
    <path d="M4.5 6v12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3V6c0 1.7-3.4 3-7.5 3S4.5 7.7 4.5 6Z" fill="#A91D22" />
    <path d="M4.5 12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3" fill="none" stroke="#fff" strokeWidth="1.3" />
    <ellipse cx="12" cy="6" rx="5.5" ry="1.7" fill="#fff" opacity=".35" />
  </svg>;
}

function RedisMark({ size = 16 }: Mark) {
  const layer = (y: number, o = 1) => <path d={`M12 ${y}l8.5 3.2L12 ${y + 6.4} 3.5 ${y + 3.2}Z`} fill="#D82C20" opacity={o} />;
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">{layer(11.2, 0.7)}{layer(7.6, 0.85)}{layer(4)}</svg>;
}

function RabbitMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <path d="M4 3h3.5v7H10V3h3.5v7H20a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Z" fill="#FF6600" />
    <rect x="14.5" y="13.5" width="3" height="3" rx=".6" fill="#fff" />
  </svg>;
}

function KafkaMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.8">
    <circle cx="9" cy="4.5" r="2.3" /><circle cx="9" cy="12" r="2.8" /><circle cx="9" cy="19.5" r="2.3" />
    <circle cx="18" cy="8" r="2.1" /><circle cx="18" cy="16" r="2.1" />
    <path d="M9 6.8v2.4M9 14.8v2.4M11.6 11l4.4-2.2M11.6 13l4.4 2.2" />
  </svg>;
}

export type DataEngine = "postgresql" | "redis" | "rabbitmq" | "kafka";

/** The engine's mark, or nothing for one it does not know. */
export function EngineLogo({ engine, size }: { engine: string; size?: number }) {
  switch (engine.toLowerCase()) {
    case "postgresql": case "postgres": return <PostgresMark size={size} />;
    case "mysql": return <MySQLMark size={size} />;
    case "mssql": case "sql server": return <SqlServerMark size={size} />;
    case "redis": return <RedisMark size={size} />;
    case "rabbitmq": return <RabbitMark size={size} />;
    case "kafka": return <KafkaMark size={size} />;
    default: return null;
  }
}

const LINE = { fill: "none", stroke: "currentColor", strokeWidth: 1.8, strokeLinecap: "round", strokeLinejoin: "round" } as const;

/** What kind of uptime check it is, at a glance: web page, port, certificate, ping or name lookup. */
export function CheckTypeIcon({ module, size = 15 }: { module: string; size?: number }) {
  const svg = (body: React.ReactNode, tone: string) => <svg className={`obs-logo obs-check-type is-${tone}`} width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" {...LINE}>{body}</svg>;
  if (module.startsWith("http")) return svg(<><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3Z" /></>, "http");
  if (module.startsWith("tls")) return svg(<><rect x="5" y="10.5" width="14" height="10" rx="2" /><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3M12 14.5v2.5" /></>, "tls");
  if (module.startsWith("tcp")) return svg(<path d="M9 3v5M15 3v5M6.5 8h11v3.5a5.5 5.5 0 0 1-11 0V8ZM12 17v4" />, "tcp");
  if (module === "icmp") return svg(<><circle cx="12" cy="12" r="2" /><path d="M7.8 7.8a6 6 0 0 0 0 8.4M16.2 7.8a6 6 0 0 1 0 8.4M5 5a10 10 0 0 0 0 14M19 5a10 10 0 0 1 0 14" /></>, "icmp");
  if (module === "dns") return svg(<path d="M12 3v18M12 5h7l2 2.5L19 10h-7M12 13H5l-2 2.5L5 18h7" />, "dns");
  return svg(<><circle cx="12" cy="12" r="8" /><path d="M12 8v4l2.5 2.5" /></>, "other");
}
