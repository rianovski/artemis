/** Artemis Insight's mark: an A on a blue-to-violet tile, with a star. */
export function LogoMark({ size = 32 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 64 64" aria-hidden="true">
    <defs>
      <linearGradient id="ai-logo" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0" stopColor="#1f6fe0" />
        <stop offset="1" stopColor="#7c3aed" />
      </linearGradient>
    </defs>
    <rect width="64" height="64" rx="16" fill="url(#ai-logo)" />
    <path d="M32 12 L48 50 H40.5 L37 41.5 H27 L23.5 50 H16 Z M29.4 35.5 H34.6 L32 28.6 Z" fill="#fff" />
    <circle cx="46" cy="18" r="4" fill="#fff" opacity=".9" />
  </svg>;
}

export function Wordmark() {
  return <span className="ai-wordmark"><LogoMark size={30} /><span><b>Artemis</b> Insight</span></span>;
}
