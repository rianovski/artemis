// Logos and small marks the Mobile RUM pages draw beside a session: the OS
// and framework logos, a user's pixel avatar, a country's flag, and the icons
// of the replay's events and controls. Inline SVG, so they follow the theme
// and need no request.
import { countryNameOf } from "./mobileCountry.ts";
import { flagOf, identicon, osName, platformOf, type EventIcon } from "../domain/mobileRecordings.ts";

type Mark = { size?: number; className?: string };

export function AppleLogo({ size = 14, className }: Mark) {
  return <svg className={`obs-logo is-apple ${className ?? ""}`} width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
    <path d="M16.4 12.7c0-2.5 2-3.6 2.1-3.7-1.2-1.7-3-1.9-3.6-1.9-1.5-.2-3 .9-3.7.9-.8 0-2-.9-3.2-.8-1.7 0-3.2 1-4 2.4-1.7 3-.4 7.4 1.2 9.8.8 1.2 1.8 2.5 3 2.4 1.2 0 1.7-.8 3.1-.8 1.5 0 1.9.8 3.2.8 1.3 0 2.2-1.2 3-2.4.9-1.4 1.3-2.7 1.3-2.8-.1 0-2.4-.9-2.4-3.9ZM14 5.3c.7-.8 1.1-1.9 1-3-1 0-2.1.7-2.8 1.5-.6.7-1.2 1.8-1 2.9 1.1.1 2.1-.6 2.8-1.4Z" />
  </svg>;
}

export function AndroidLogo({ size = 14, className }: Mark) {
  return <svg className={`obs-logo is-android ${className ?? ""}`} width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="currentColor">
    <path d="M6.2 9.6h11.6v7.6c0 .6-.5 1.1-1.1 1.1h-1v2.5a1.2 1.2 0 0 1-2.4 0v-2.5h-2.6v2.5a1.2 1.2 0 0 1-2.4 0v-2.5h-1c-.6 0-1.1-.5-1.1-1.1V9.6Zm-2.4 0a1.2 1.2 0 0 1 1.2 1.2v4.9a1.2 1.2 0 0 1-2.4 0v-4.9a1.2 1.2 0 0 1 1.2-1.2Zm16.4 0a1.2 1.2 0 0 1 1.2 1.2v4.9a1.2 1.2 0 0 1-2.4 0v-4.9a1.2 1.2 0 0 1 1.2-1.2ZM15.1 4.1l1.1-1.7a.3.3 0 0 0-.5-.3l-1.1 1.7A6.6 6.6 0 0 0 12 3.3c-1 0-1.9.2-2.6.5L8.3 2.1a.3.3 0 0 0-.5.3l1.1 1.7A5.3 5.3 0 0 0 6.2 8.7h11.6a5.3 5.3 0 0 0-2.7-4.6ZM9.4 7a.6.6 0 1 1 0-1.2.6.6 0 0 1 0 1.2Zm5.2 0a.6.6 0 1 1 0-1.2.6.6 0 0 1 0 1.2Z" />
  </svg>;
}

export function ReactLogo({ size = 14, className }: Mark) {
  return <svg className={`obs-logo is-react ${className ?? ""}`} width={size} height={size} viewBox="-12 -12 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.1">
    <circle r="2.1" fill="currentColor" stroke="none" />
    <ellipse rx="10.5" ry="4.2" />
    <ellipse rx="10.5" ry="4.2" transform="rotate(60)" />
    <ellipse rx="10.5" ry="4.2" transform="rotate(120)" />
  </svg>;
}

const LINE = { fill: "none", stroke: "currentColor", strokeWidth: 1.8, strokeLinecap: "round", strokeLinejoin: "round" } as const;

export function GlobeMark({ size = 14 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" {...LINE}><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3Z" /></svg>;
}

export function PhoneMark({ size = 14 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" {...LINE}><rect x="6.5" y="2.5" width="11" height="19" rx="2.2" /><path d="M10.5 18.5h3" /></svg>;
}

export function PersonMark({ size = 14 }: Mark) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" {...LINE}><circle cx="12" cy="7.5" r="3.5" /><path d="M5 21v-1.5a7 7 0 0 1 14 0V21" /></svg>;
}

/** The OS logo and name of a session, e.g. Apple "iOS". */
export function OsLogo({ os, size }: { os: string | undefined; size?: number }) {
  const platform = platformOf(os);
  return platform === "ios" ? <AppleLogo size={size} /> : platform === "android" ? <AndroidLogo size={size} /> : <PhoneMark size={size} />;
}

/** The framework a session's views name; native apps show their OS logo instead. */
export function FrameworkLogo({ framework, os, size }: { framework?: string; os?: string; size?: number }) {
  return framework === "react-native" ? <ReactLogo size={size} /> : <OsLogo os={os} size={size} />;
}

export function frameworkLabel(framework: string | undefined, os: string | undefined): string {
  if (framework === "react-native") return "react-native";
  const platform = platformOf(os);
  return platform === "ios" ? "swift" : platform === "android" ? "android" : "native";
}

/** A 5×5 pixel avatar drawn from the user's name, like Datadog's. */
export function Avatar({ seed, size = 18 }: { seed: string; size?: number }) {
  const { hue, cells } = identicon(seed);
  return <svg className="obs-avatar" width={size} height={size} viewBox="0 0 7 7" aria-hidden="true" shapeRendering="crispEdges">
    <circle cx="3.5" cy="3.5" r="3.5" fill={`hsl(${hue} 45% 22%)`} />
    {cells.map((on, i) => on ? <rect key={i} x={1 + (i % 5)} y={1 + Math.floor(i / 5)} width="1" height="1" fill={`hsl(${hue} 70% 62%)`} /> : null)}
  </svg>;
}

export function Flag({ code }: { code?: string }) {
  const flag = flagOf(code);
  return flag ? <span className="obs-flag" role="img" aria-label={countryNameOf(code)}>{flag}</span> : <GlobeMark />;
}

export function OsChipText({ os }: { os: string }) {
  return <>{osName(os) || os}</>;
}

/** The icon of one replay event, coloured by what it was. */
export function EventMark({ icon }: { icon: EventIcon | "screen" }) {
  const svg = (body: React.ReactNode) => <svg className={`obs-event-mark is-${icon}`} width="16" height="16" viewBox="0 0 24 24" aria-hidden="true" {...LINE}>{body}</svg>;
  switch (icon) {
    case "tap":
    case "frustration":
      return svg(<><path d="M9 10.5V5a1.5 1.5 0 0 1 3 0v5l4.6.9a2 2 0 0 1 1.6 2.2l-.6 4.4A3 3 0 0 1 14.6 20h-3.4a3 3 0 0 1-2.5-1.3L6 14.6a1.4 1.4 0 0 1 2.2-1.7L9 14" /><path d="M5 5.5a5 5 0 0 1 2-2.7M17 5.5a5 5 0 0 0-2-2.7" /></>);
    case "error":
      return <svg className="obs-event-mark is-error" width="16" height="16" viewBox="0 0 24 24" aria-hidden="true"><path d="M10.3 3.6 1.9 18.5A2 2 0 0 0 3.6 21.5h16.8a2 2 0 0 0 1.7-3L13.7 3.6a2 2 0 0 0-3.4 0Z" fill="currentColor" /><path d="M12 9v5M12 17.2v.1" stroke="#fff" strokeWidth="2.2" strokeLinecap="round" /></svg>;
    case "load":
      return svg(<path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M5.6 18.4l2.1-2.1M16.3 7.7l2.1-2.1" />);
    case "request":
      return svg(<path d="M7 7h11l-3-3M17 17H6l3 3" />);
    case "start":
      return svg(<><path d="M12 3v8" /><path d="M7.5 6.5a7 7 0 1 0 9 0" /></>);
    case "end":
      return svg(<><path d="M5 21V4" /><path d="M5 4h12l-2 4 2 4H5" fill="currentColor" /></>);
    case "screen":
      return svg(<><rect x="6.5" y="2.5" width="11" height="19" rx="2.2" /><path d="M10.5 18.5h3" /></>);
    case "offline":
      return svg(<><path d="M2 8.5a15 15 0 0 1 4.5-2.8M10 5.1A15 15 0 0 1 22 8.5M5 12a10 10 0 0 1 3.2-2M13.6 9.4A10 10 0 0 1 19 12M8.5 15.5a5 5 0 0 1 5.6-.8M12 19.5h.01M3 3l18 18" /></>);
    case "online":
      return svg(<path d="M2 8.5a15 15 0 0 1 20 0M5 12a10 10 0 0 1 14 0M8.5 15.5a5 5 0 0 1 7 0M12 19.5h.01" />);
    case "memory":
      return svg(<><rect x="5" y="6" width="14" height="12" rx="1.5" /><path d="M9 6V3M15 6V3M9 21v-3M15 21v-3M2 10h3M2 14h3M19 10h3M19 14h3" /></>);
    default:
      return svg(<><circle cx="12" cy="12" r="8" /><path d="M12 11v5M12 8v.1" /></>);
  }
}

type ControlIcon = "play" | "pause" | "back10" | "forward10" | "fullscreen" | "back" | "share" | "search" | "eye" | "rewatch" | "sparkle" | "external";

export function ControlMark({ name, size = 18 }: { name: ControlIcon; size?: number }) {
  const svg = (body: React.ReactNode, fill = false) => <svg className="obs-control-mark" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" {...(fill ? { fill: "currentColor" } : LINE)}>{body}</svg>;
  switch (name) {
    case "play": return svg(<path d="M7 4.5v15a1 1 0 0 0 1.5.9l12-7.5a1 1 0 0 0 0-1.8l-12-7.5A1 1 0 0 0 7 4.5Z" />, true);
    case "pause": return svg(<><rect x="6" y="4.5" width="4" height="15" rx="1" /><rect x="14" y="4.5" width="4" height="15" rx="1" /></>, true);
    case "back10": return svg(<><path d="M12 5a8 8 0 1 1-8 8" /><path d="M14.5 2.5 12 5l2.5 2.5" /><text x="12.5" y="16.3" fontSize="8" textAnchor="middle" fill="currentColor" stroke="none" fontWeight="600" fontFamily="system-ui, sans-serif">10</text></>);
    case "forward10": return svg(<><path d="M12 5a8 8 0 1 0 8 8" /><path d="M9.5 2.5 12 5l-2.5 2.5" /><text x="11.5" y="16.3" fontSize="8" textAnchor="middle" fill="currentColor" stroke="none" fontWeight="600" fontFamily="system-ui, sans-serif">10</text></>);
    case "fullscreen": return svg(<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" />);
    case "back": return svg(<path d="M20 12H5M11 5l-7 7 7 7" />);
    case "share": return svg(<><path d="M10 13a5 5 0 0 0 7.1.1l2-2a5 5 0 0 0-7.1-7.1l-1.1 1.1" /><path d="M14 11a5 5 0 0 0-7.1-.1l-2 2A5 5 0 0 0 12 20l1.1-1.1" /></>);
    case "search": return svg(<><circle cx="11" cy="11" r="6.5" /><path d="m16 16 4.5 4.5" /></>);
    case "eye": return svg(<><path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12Z" /><circle cx="12" cy="12" r="2.8" /></>);
    case "rewatch": return svg(<><path d="M4 12a8 8 0 1 0 2.4-5.7L4 8.5" /><path d="M4 3.5v5h5" /></>);
    case "sparkle": return svg(<path d="M12 3c.7 4.3 2.7 6.3 7 7-4.3.7-6.3 2.7-7 7-.7-4.3-2.7-6.3-7-7 4.3-.7 6.3-2.7 7-7ZM19 15c.3 1.7 1 2.4 2.5 2.7-1.6.3-2.2 1-2.5 2.6-.3-1.6-1-2.3-2.5-2.6 1.5-.3 2.2-1 2.5-2.7Z" />, true);
    case "external": return svg(<path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />);
  }
}
