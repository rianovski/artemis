// Small marks for where a host runs, so the host list reads at a glance the
// way the browser and engine logos do. Simple shapes in each platform's
// colour, not copies of the trademarks.
import type { HostCloud } from "../domain/hostPlatform.ts";
import { EngineLogo } from "./dataBrand.tsx";
import { Letter } from "./webBrand.tsx";
import { TechMark, hasTechMark } from "./techBrand.tsx";

type Mark = { size?: number };

function AwsMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <rect x="1" y="3" width="22" height="18" rx="4" fill="#232F3E" />
    <path d="M5.5 14.2c3.9 2.3 9.1 2.3 13 0" fill="none" stroke="#FF9900" strokeWidth="1.8" strokeLinecap="round" />
    <path d="M16.6 13.2l2.1 1-0.9 2.1" fill="none" stroke="#FF9900" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
    <path d="M6.5 11.2l1.4-4 1.4 4M7 10h1.8M10.6 7.2l.9 4 1-3 1 3 .9-4M17.8 7.6c-.4-.4-1.9-.6-1.9.4 0 1.1 2 .7 2 1.9 0 1-1.6.9-2.2.4" fill="none" stroke="#fff" strokeWidth="1" strokeLinecap="round" strokeLinejoin="round" />
  </svg>;
}

function AzureMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <path d="M9.2 3h5.2L7.6 21H2.5Z" fill="#0F6CBD" />
    <path d="M13.6 8.6 21.5 21H8.8l7-2.3-4.4-5.2Z" fill="#2899F5" />
  </svg>;
}

function GcpMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="none" strokeWidth="2.6" strokeLinecap="round">
    <path d="M7 17.5a4.5 4.5 0 0 1-.6-8.9" stroke="#34A853" />
    <path d="M6.4 8.6A6 6 0 0 1 17.3 7" stroke="#EA4335" />
    <path d="M17.3 7a5.3 5.3 0 0 1 .2 10.5" stroke="#4285F4" />
    <path d="M17.5 17.5H7" stroke="#FBBC04" />
  </svg>;
}

function ServerMark({ size = 16 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.7">
    <rect x="3.5" y="4" width="17" height="7" rx="1.6" /><rect x="3.5" y="13" width="17" height="7" rx="1.6" />
    <path d="M7 7.5h.01M7 16.5h.01" strokeWidth="2.4" strokeLinecap="round" />
  </svg>;
}

/** The cloud's mark, or a server for a host of one's own. */
export function CloudLogo({ cloud, size }: { cloud: HostCloud; size?: number }) {
  switch (cloud) {
    case "aws": return <AwsMark size={size} />;
    case "azure": return <AzureMark size={size} />;
    case "gcp": return <GcpMark size={size} />;
    default: return <ServerMark size={size} />;
  }
}

/** A seven-spoked wheel, for hosts that run Kubernetes pods. */
export function KubeMark({ size = 14 }: Mark) {
  const spokes = Array.from({ length: 7 }, (_, i) => {
    const a = (i / 7) * Math.PI * 2 - Math.PI / 2;
    return <path key={i} d={`M12 12L${(12 + Math.cos(a) * 6.2).toFixed(2)} ${(12 + Math.sin(a) * 6.2).toFixed(2)}`} />;
  });
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <path d="M12 1.8 20.6 6v8.9L12 22.2 3.4 14.9V6Z" fill="#326CE5" />
    <g fill="none" stroke="#fff" strokeWidth="1.5" strokeLinecap="round"><circle cx="12" cy="12" r="4.6" />{spokes}</g>
  </svg>;
}

const TECH_MARK: Record<string, [string, string]> = {
  solr: ["S", "#D9411E"], zookeeper: ["Z", "#5B8C2A"], elasticsearch: ["E", "#00A9A0"], mysql: ["M", "#00758F"], mongodb: ["M", "#47A248"],
  temporal: ["T", "#141414"], nginx: ["N", "#009639"], envoy: ["E", "#AC6199"], proxy: ["P", "#24A1C1"], telemetry: ["O", "#E6522C"],
  java: ["J", "#E76F00"], node: ["N", "#5FA04E"], python: ["P", "#3776AB"], go: ["G", "#00ADD8"], php: ["P", "#777BB4"], dotnet: ["N", "#512BD4"], shell: ["$", "#64748B"], container: ["C", "#1D63ED"],
};

/** A container image's technology mark: a drawn mark, else a lettered badge. */
export function TechLogo({ tech, size = 16 }: { tech: string; size?: number }) {
  if (["postgresql", "redis", "rabbitmq", "kafka"].includes(tech)) return <EngineLogo engine={tech} size={size} />;
  if (tech === "kubernetes") return <KubeMark size={size} />;
  if (hasTechMark(tech)) return <TechMark tech={tech} size={size} />;
  const mark = TECH_MARK[tech];
  return mark ? <Letter letter={mark[0]} color={mark[1]} size={size} /> : null;
}
