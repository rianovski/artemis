// Small marks for the browsers and operating systems a web session reports:
// simplified shapes in each family's colours, enough to scan a list by eye.
import { browserFamily, systemFamily } from "../domain/webVitals.ts";
import { AndroidLogo, AppleLogo, GlobeMark } from "./mobileBrand.tsx";

type Mark = { size?: number };

function Chrome({ size = 14 }: Mark) {
  return <svg className="obs-logo is-chrome" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="12" r="10" fill="#DB4437" />
    <path d="M12 12 3.34 17A10 10 0 0 0 12 22l4.33-7.5Z" fill="#0F9D58" />
    <path d="M12 12h8.66A10 10 0 0 1 12 22l4.33-7.5Z" fill="#F4B400" />
    <circle cx="12" cy="12" r="4.4" fill="#fff" /><circle cx="12" cy="12" r="3.4" fill="#4285F4" />
  </svg>;
}

function Safari({ size = 14 }: Mark) {
  return <svg className="obs-logo is-safari" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="12" r="10" fill="#1A8CFF" /><circle cx="12" cy="12" r="8" fill="#fff" fillOpacity=".18" />
    <path d="m16.5 7.5-6 3-3 6 6-3Z" fill="#fff" /><path d="m16.5 7.5-3 6-3-3Z" fill="#FF3B30" />
  </svg>;
}

function Firefox({ size = 14 }: Mark) {
  return <svg className="obs-logo is-firefox" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="12" r="10" fill="#FF7139" />
    <path d="M12 5.5a6.5 6.5 0 1 0 6.3 8.1c-1.4 1.6-3.6 2.2-5.4 1.3-1.6-.8-2.3-2.6-1.7-4.2.5 1 1.6 1.4 2.6 1 .2-2.5-1.3-4.6-1.8-6.2Z" fill="#7542E5" />
  </svg>;
}

function Edge({ size = 14 }: Mark) {
  return <svg className="obs-logo is-edge" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="12" r="10" fill="#0C59A4" />
    <path d="M4 13.5C4.6 8.6 8.3 5.5 12.6 5.5c3.7 0 6.6 2.4 6.6 5.6 0 2.2-1.8 3.4-3.9 3.4-1.4 0-2.5-.5-2.5-1.5 0-.6.6-.9.6-1.9 0-1.6-1.6-2.7-3.6-2.7C6.9 8.4 4.4 10.4 4 13.5Z" fill="#2FC3A8" />
  </svg>;
}

export function Letter({ size = 14, letter, color }: Mark & { letter: string; color: string }) {
  return <svg className="obs-logo" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <circle cx="12" cy="12" r="10" fill={color} /><text x="12" y="16.2" textAnchor="middle" fontSize="12" fontWeight="700" fill="#fff" fontFamily="system-ui, sans-serif">{letter}</text>
  </svg>;
}

function Windows({ size = 14 }: Mark) {
  return <svg className="obs-logo is-windows" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill="#0078D4">
    <rect x="3" y="3" width="8.5" height="8.5" rx=".6" /><rect x="12.5" y="3" width="8.5" height="8.5" rx=".6" />
    <rect x="3" y="12.5" width="8.5" height="8.5" rx=".6" /><rect x="12.5" y="12.5" width="8.5" height="8.5" rx=".6" />
  </svg>;
}

function Linux({ size = 14 }: Mark) {
  return <svg className="obs-logo is-linux" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <ellipse cx="12" cy="13.5" rx="6.5" ry="8" fill="#222" /><ellipse cx="12" cy="15" rx="4.2" ry="5.6" fill="#fff" />
    <path d="M8.5 21.5h3l-1.5-2Zm4 0h3l-1.5-2Z" fill="#F5B700" /><path d="M11 9.5h2l-1 1.4Z" fill="#F5B700" />
  </svg>;
}

export function BrowserLogo({ name, size }: { name: string; size?: number }) {
  switch (browserFamily(name)) {
    case "chrome": return <Chrome size={size} />;
    case "safari": return <Safari size={size} />;
    case "firefox": return <Firefox size={size} />;
    case "edge": return <Edge size={size} />;
    case "opera": return <Letter size={size} letter="O" color="#FF1B2D" />;
    case "samsung": return <Letter size={size} letter="S" color="#7882FF" />;
    default: return <GlobeMark size={size} />;
  }
}

export function SystemLogo({ name, size }: { name: string; size?: number }) {
  switch (systemFamily(name)) {
    case "windows": return <Windows size={size} />;
    case "macos": case "ios": return <AppleLogo size={size} />;
    case "android": return <AndroidLogo size={size} />;
    case "linux": return <Linux size={size} />;
    case "chromeos": return <Chrome size={size} />;
    default: return <GlobeMark size={size} />;
  }
}
