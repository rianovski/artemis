export interface ErrorFrame {
  artifact_id: string;
  architecture?: string;
  generated_line: number;
  generated_column: number;
}
export interface SymbolArtifact {
  /** Immutable CI/debug ID also used by the private source-map upload. */
  artifactId: string;
  /** Exact generated asset URL; no basename, origin, or release fallback. */
  url: string;
  architecture?: string;
}
const identifier = (value: unknown, max: number): value is string => typeof value === 'string' && value.length <= max && /^[A-Za-z0-9._-]+$/.test(value);

/** Compile static build configuration; the returned closure retains no Error or stack. */
export function createErrorFrameCapture(artifacts: readonly SymbolArtifact[] | undefined): (error: Error) => ErrorFrame[] | undefined {
  if (artifacts !== undefined && (!Array.isArray(artifacts) || artifacts.length > 32)) throw new TypeError('symbolArtifacts requires at most 32 exact asset bindings');
  const known = new Map<string, { artifact: string; architecture?: string }>();
  for (const item of artifacts ?? []) {
    if (!item || !identifier(item.artifactId, 128) || typeof item.url !== 'string' || item.url.length > 2048 || /[\u0000-\u0020\u007f]/.test(item.url)
      || (item.architecture !== undefined && !identifier(item.architecture, 64))) throw new TypeError('invalid symbol artifact identity or URL');
    const url = new URL(item.url);
    if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || /[?#]/.test(url.href)
      || (url.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)) || known.has(url.href)) {
      throw new TypeError('symbol artifact URLs must be unique HTTPS assets without credentials, query or fragment; HTTP requires loopback');
    }
    known.set(url.href, { artifact: item.artifactId, ...(item.architecture === undefined ? {} : { architecture: item.architecture }) });
  }
  return error => {
    if (!known.size) return;
    let stack: unknown;
    try { stack = error.stack; } catch { return; }
    if (typeof stack !== 'string' || stack.length > 32_768) return;
    const result: ErrorFrame[] = [];
    for (const line of stack.split('\n', 128)) {
      if (line.length > 2048 || /\beval\b/.test(line)) continue;
      // V8 named/bare locations and SpiderMonkey/JavaScriptCore name@location.
      // Error messages, sourceURL-less eval, native and relative locations do not match.
      const match = /^\s*at (?:.+ )?\((https?:\/\/[^()\s]+):([1-9]\d{0,5}):([1-9]\d{0,7})\)\s*$/.exec(line)
        ?? /^\s*at (?:async )?(https?:\/\/[^()\s]+):([1-9]\d{0,5}):([1-9]\d{0,7})\s*$/.exec(line)
        ?? /^[^@:\r\n]*@(https?:\/\/[^()\s]+):([1-9]\d{0,5}):([1-9]\d{0,7})\s*$/.exec(line);
      if (!match) continue;
      const binding = known.get(match[1]!);
      const generated_line = Number(match[2]) - 1;
      const generated_column = Number(match[3]) - 1;
      if (!binding || generated_line > 99_999 || generated_column > 16_777_215) continue;
      result.push({ artifact_id: binding.artifact, ...(binding.architecture === undefined ? {} : { architecture: binding.architecture }), generated_line, generated_column });
      if (result.length === 64) break;
    }
    return result.length ? result : undefined;
  };
}
