/** Only recognized HTTP destinations become links; telemetry stays plain text otherwise. */
export function observationLink(value: string, destination: "tfs" | "replay"): string | null {
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" || url.username || url.password) return null;
    if (destination === "tfs") {
      return url.hostname === "tfs.example.com" && (!url.port || url.port === "443") && url.pathname.startsWith("/tfs/") ? url.href : null;
    }
    return url.origin === "https://platform.example.com:8446" && /^\/\d+\/session\/\d+\/?$/.test(url.pathname) && !url.search && !url.hash ? url.href : null;
  } catch { return null; }
}
