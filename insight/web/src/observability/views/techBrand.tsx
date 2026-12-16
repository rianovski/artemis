// Marks for the technologies a container image or a process runs, so the
// lists read at a glance the way an integration catalogue does. Simple shapes
// in each project's colour, not copies of the trademarks.
import type { ReactElement } from "react";

type Draw = () => ReactElement;

const hexagon = "M12 1.6 21 6.8v10.4L12 22.4 3 17.2V6.8Z";

const MARKS: Record<string, Draw> = {
  nginx: () => <><path d={hexagon} fill="#009639" /><path d="M8.6 16.4V7.8l6.8 8.4V7.6" fill="none" stroke="#fff" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" /></>,
  node: () => <><path d={hexagon} fill="#5FA04E" /><path d="M12 6.8v10.4M8.2 9.4 12 6.8l3.8 2.6" fill="none" stroke="#fff" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></>,
  solr: () => <><circle cx="12" cy="12" r="10.5" fill="#D9411E" />{Array.from({ length: 8 }, (_, i) => {
    const a = (i / 8) * Math.PI * 2;
    return <path key={i} d={`M${(12 + Math.cos(a) * 3.2).toFixed(2)} ${(12 + Math.sin(a) * 3.2).toFixed(2)}L${(12 + Math.cos(a) * 7.6).toFixed(2)} ${(12 + Math.sin(a) * 7.6).toFixed(2)}`} stroke="#fff" strokeWidth="1.8" strokeLinecap="round" />;
  })}</>,
  zookeeper: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#5B8C2A" /><path d="M7 8h10L7 16h10" fill="none" stroke="#fff" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" /><circle cx="17.5" cy="6.5" r="1.6" fill="#F2C94C" /></>,
  elasticsearch: () => <><rect x="3" y="3" width="18" height="5.4" rx="2.7" fill="#FEC514" /><rect x="3" y="9.3" width="18" height="5.4" rx="2.7" fill="#00BFB3" /><rect x="3" y="15.6" width="18" height="5.4" rx="2.7" fill="#F04E98" /></>,
  mysql: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#00758F" /><path d="M5.5 15.5c2.5-6 7-8.5 13-7.5-2 1-3 2.2-3.4 4.2.8.2 1.6.7 2.2 1.4-1.7-.2-3.2.4-4.4 1.6" fill="none" stroke="#F29111" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></>,
  mongodb: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#E9F5EC" /><path d="M12 3.5c3.6 3.6 4.6 7.8 0 14-4.6-6.2-3.6-10.4 0-14Z" fill="#47A248" /><path d="M12 6v14.5" stroke="#B8C4C2" strokeWidth="1.2" strokeLinecap="round" /></>,
  envoy: () => <><path d={hexagon} fill="#AC6199" /><path d="M12 7v10M7.7 9.5 16.3 14.5M16.3 9.5 7.7 14.5" stroke="#fff" strokeWidth="1.6" strokeLinecap="round" /><circle cx="12" cy="12" r="2.2" fill="#fff" /></>,
  proxy: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#24A1C1" /><path d="M6 9h10l-2.5-2.5M18 15H8l2.5 2.5" fill="none" stroke="#fff" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></>,
  telemetry: () => <><circle cx="12" cy="12" r="10.5" fill="#425CC7" /><circle cx="12" cy="12" r="5.4" fill="none" stroke="#F5A800" strokeWidth="2.6" /><circle cx="12" cy="12" r="1.8" fill="#fff" /></>,
  temporal: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#141414" /><ellipse cx="12" cy="12" rx="7.2" ry="3" fill="none" stroke="#fff" strokeWidth="1.5" transform="rotate(-30 12 12)" /><circle cx="12" cy="12" r="2.2" fill="#fff" /></>,
  java: () => <><path d="M5.5 11h11v3.5a4.5 4.5 0 0 1-4.5 4.5h-2a4.5 4.5 0 0 1-4.5-4.5Z" fill="#E76F00" /><path d="M16.5 12.2h1.2a2 2 0 0 1 0 4h-1.6" fill="none" stroke="#E76F00" strokeWidth="1.6" /><path d="M9 8.5c-1-1.2 1-2-.1-3.5M12.4 8.5c-1-1.2 1-2-.1-3.5" fill="none" stroke="#5382A1" strokeWidth="1.5" strokeLinecap="round" /><path d="M4.5 21h13" stroke="#5382A1" strokeWidth="1.5" strokeLinecap="round" /></>,
  python: () => <><path d="M11.8 2.5c-4.6 0-4.3 2-4.3 2v2.2h4.4v.8H5.6S2.5 7.1 2.5 12s2.7 4.6 2.7 4.6h1.6v-2.3s-.1-2.7 2.7-2.7h4.4s2.6 0 2.6-2.5V5S16.9 2.5 11.8 2.5Z" fill="#3776AB" /><path d="M12.2 21.5c4.6 0 4.3-2 4.3-2v-2.2h-4.4v-.8h6.3s3.1.4 3.1-4.5-2.7-4.6-2.7-4.6h-1.6v2.3s.1 2.7-2.7 2.7H10.1s-2.6 0-2.6 2.5V19s-.4 2.5 4.7 2.5Z" fill="#FFD43B" /><circle cx="9.5" cy="4.6" r=".9" fill="#fff" /><circle cx="14.5" cy="19.4" r=".9" fill="#fff" /></>,
  go: () => <><rect x="2" y="5" width="20" height="14" rx="7" fill="#00ADD8" /><path d="M6 10h3M5 13h3" stroke="#fff" strokeWidth="1.4" strokeLinecap="round" /><circle cx="12.6" cy="12" r="2.4" fill="none" stroke="#fff" strokeWidth="1.6" /><circle cx="17.4" cy="12" r="2.4" fill="none" stroke="#fff" strokeWidth="1.6" /></>,
  php: () => <><ellipse cx="12" cy="12" rx="10.5" ry="6.5" fill="#777BB4" /><path d="M6.2 14.6 7.3 9.4h1.9c1.3 0 1.6.8 1.3 1.7-.3 1-1 1.4-2 1.4H7.4M11.4 8.2l-1.3 6.4M10.8 11h2.2c.8 0 1 .4.9 1l-.5 2.6M15 14.6l1.1-5.2H18c1.3 0 1.6.8 1.3 1.7-.3 1-1 1.4-2 1.4h-1.1" fill="none" stroke="#fff" strokeWidth="1.1" strokeLinecap="round" strokeLinejoin="round" /></>,
  dotnet: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#512BD4" /><circle cx="6.6" cy="15.6" r="1.1" fill="#fff" /><path d="M9 16V8.5l4.4 7.5V8.5M18 8.5h-2.6V16H18M15.4 12.2h2.2" fill="none" stroke="#fff" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" /></>,
  shell: () => <><rect x="2" y="3" width="20" height="18" rx="4" fill="#334155" /><path d="m6.5 9 3 3-3 3M12 15.5h5" fill="none" stroke="#fff" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></>,
  redis: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#D82C20" /><path d="m12 6.2 6 2.4-6 2.4-6-2.4Z" fill="#fff" /><path d="m6 12 6 2.4 6-2.4M6 15.4l6 2.4 6-2.4" fill="none" stroke="#fff" strokeWidth="1.5" strokeLinejoin="round" /></>,
  postgresql: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#336791" /><ellipse cx="12" cy="7.4" rx="5" ry="2" fill="none" stroke="#fff" strokeWidth="1.5" /><path d="M7 7.4v9.2c0 1.1 2.2 2 5 2s5-.9 5-2V7.4M7 12c0 1.1 2.2 2 5 2s5-.9 5-2" fill="none" stroke="#fff" strokeWidth="1.5" /></>,
  haproxy: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#106DA9" /><path d="M5.5 12H11m0 0 6.5-5M11 12h6.5M11 12l6.5 5" fill="none" stroke="#fff" strokeWidth="1.7" strokeLinecap="round" /><circle cx="11" cy="12" r="1.7" fill="#fff" /></>,
  memcached: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#2E7D5B" /><path d="M7 16.5V8l5 5.5L17 8v8.5" fill="none" stroke="#fff" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" /></>,
  erlang: () => <><rect x="2" y="2" width="20" height="20" rx="5" fill="#A90533" /><path d="M16.8 15.6c-1.2 1.2-2.7 1.9-4.5 1.9-3 0-5.1-2.4-5.1-5.5s2.1-5.5 5-5.5c2.6 0 4.6 2 4.6 4.6v.9H7.4" fill="none" stroke="#fff" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" /></>,
  browser: () => <><rect x="2" y="3.5" width="20" height="17" rx="3.5" fill="#F7DF1E" /><path d="M2 8h20" stroke="#323330" strokeWidth="1.4" /><circle cx="5" cy="5.8" r=".8" fill="#323330" /><circle cx="7.5" cy="5.8" r=".8" fill="#323330" /><path d="M11 11v5.2c0 1-.6 1.6-1.6 1.6M17.5 11.4c-.4-.5-1-.8-1.7-.8-.9 0-1.6.5-1.6 1.3 0 1.9 3.5 1.2 3.5 3.3 0 .9-.8 1.5-1.8 1.5-.8 0-1.5-.3-1.9-.9" fill="none" stroke="#323330" strokeWidth="1.4" strokeLinecap="round" /></>,
  service: () => <><path d={hexagon} fill="#64748B" /><path d="M12 7.2 16.2 9.6v4.8L12 16.8l-4.2-2.4V9.6ZM12 12v4.8M12 12l4.2-2.4M12 12 7.8 9.6" fill="none" stroke="#fff" strokeWidth="1.4" strokeLinejoin="round" /></>,
  container: () => <><path d="M2.5 12.5h17.2c.6-1.6 1.6-2.4 2.3-2.6-.6-.8-1.6-1-2.4-.7-.3-1-1-1.7-1.6-2-.6.8-.8 2-.4 3.1H2.5c-.2 4.4 2.6 8.2 8.6 8.2 4.7 0 7.6-2.2 8.6-6" fill="#1D63ED" /><g fill="#fff"><rect x="5" y="9.4" width="2.2" height="2.2" rx=".3" /><rect x="7.8" y="9.4" width="2.2" height="2.2" rx=".3" /><rect x="10.6" y="9.4" width="2.2" height="2.2" rx=".3" /><rect x="7.8" y="6.6" width="2.2" height="2.2" rx=".3" /><rect x="10.6" y="6.6" width="2.2" height="2.2" rx=".3" /><rect x="13.4" y="9.4" width="2.2" height="2.2" rx=".3" /></g></>,
};

/** True when the technology has a drawn mark here. */
export const hasTechMark = (tech: string): boolean => tech in MARKS;

export function TechMark({ tech, size = 16 }: { tech: string; size?: number }) {
  const draw = MARKS[tech];
  if (!draw) return null;
  return <svg className="obs-logo obs-tech-mark" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">{draw()}</svg>;
}

// Keys are what the API's service rows carry in `language`: the SDK's
// telemetry.sdk.language, or the server a pod's busiest process runs.
const LANGUAGE: Record<string, [string, string]> = {
  java: ["java", "Java"], nodejs: ["node", "Node.js"], python: ["python", "Python"], go: ["go", "Go"],
  dotnet: ["dotnet", ".NET"], php: ["php", "PHP"], webjs: ["browser", "Browser JavaScript"], erlang: ["erlang", "Erlang"],
  nginx: ["nginx", "nginx"], redis: ["redis", "Redis"], postgresql: ["postgresql", "PostgreSQL"], mongodb: ["mongodb", "MongoDB"],
  mysql: ["mysql", "MySQL"], haproxy: ["haproxy", "HAProxy"], envoy: ["envoy", "Envoy"], memcached: ["memcached", "Memcached"],
};

/** The mark and name for an OpenTelemetry SDK language, when one is drawn here. */
export function languageMark(language: string | undefined): { tech: string; label: string } | null {
  const hit = language ? LANGUAGE[language.toLowerCase()] : undefined;
  return hit ? { tech: hit[0], label: hit[1] } : null;
}

/**
 * A service's language as a small mark with its name on hover. Without one it
 * is an empty slot of the same size, or with `fallback` a plain service mark,
 * so every row of a service list carries one.
 */
export function LanguageMark({ language, size = 16, fallback = false }: { language?: string; size?: number; fallback?: boolean }) {
  const mark = languageMark(language) ?? (fallback ? { tech: "service", label: "Runtime not reported" } : null);
  // An empty slot keeps the names in a column aligned.
  if (!mark) return <span className="obs-lang-mark is-empty" style={{ width: size, height: size }} aria-hidden="true" />;
  return <span className="obs-lang-mark" title={mark.label} role="img" aria-label={mark.label}><TechMark tech={mark.tech} size={size} /></span>;
}
