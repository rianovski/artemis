let regionNames: Intl.DisplayNames | null | undefined;
/** "ID" → "Indonesia"; the code itself when the browser cannot name it. */
export function countryNameOf(code?: string): string {
  if (!code || code === "Unknown" || !/^[A-Z]{2}$/.test(code)) return code || "";
  if (regionNames === undefined) {
    try { regionNames = new Intl.DisplayNames(["en"], { type: "region" }); } catch { regionNames = null; }
  }
  try { return regionNames?.of(code) ?? code; } catch { return code; }
}
