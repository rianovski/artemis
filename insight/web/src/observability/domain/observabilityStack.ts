// Observability phase 13.2: a stack trace as frames, so an error names the
// line of code it failed at. Parsing is by line shape only; nothing is
// fetched, and a stack nobody recognises falls back to its raw text.

export type StackLanguage = "java" | "python" | "go" | "javascript" | "dotnet" | "ruby" | "php" | "unknown";

export interface StackFrame {
  fn: string;
  file: string;
  line: number | null;
  column: number | null;
  /** The application's own code, not a library, runtime or framework. */
  inApp: boolean;
  /** 0 for the thrown exception, 1.. for each "Caused by" further down. */
  cause: number;
  raw: string;
}

export interface ParsedStack {
  language: StackLanguage;
  /** Exception headers in order: the thrown one first, then each cause. */
  exceptions: string[];
  frames: StackFrame[];
  /** Index into frames of the line most likely at fault, or -1. */
  culprit: number;
}

const LIBRARY = [
  /(^|\/)node_modules\//, /(^|\/)(site|dist)-packages\//, /^<frozen /, /^node:/, /^internal\//, /\/usr\/(local\/)?lib\//,
  /\/go\/pkg\/mod\//, /\/usr\/local\/go\/src\//, /^runtime\//, /^\$GOROOT/, /(^|\/)vendor\//, /(^|\/)gems\//, /\/rubygems\//,
];
const LIBRARY_FN = [
  /^(java|javax|jdk|sun|com\.sun|kotlin|kotlinx|scala|groovy)\./, /^(org\.springframework|org\.apache|org\.hibernate|org\.eclipse|org\.glassfish|io\.netty|io\.grpc|io\.opentelemetry|reactor|com\.fasterxml|com\.zaxxer|okhttp3|io\.micrometer)\./,
  /^(System|Microsoft|Npgsql|Grpc)\./, /^(runtime|net\/http|database\/sql|google\.golang\.org|github\.com\/gin-gonic|go\.opentelemetry\.io)[./]/,
  /^(Module\._compile|processTicksAndRejections|process\.processTicksAndRejections|new Promise|Promise\.)/,
];

function isLibrary(file: string, fn: string): boolean {
  return LIBRARY.some((re) => re.test(file)) || LIBRARY_FN.some((re) => re.test(fn));
}

const JAVA = /^\s*at\s+([\w$.<>/]+)\(([^:)]*)(?::(\d+))?\)/;
const DOTNET = /^\s*at\s+(.+?)\s+in\s+(.+?):line\s+(\d+)/;
const DOTNET_BARE = /^\s*at\s+([\w.`<>[\],]+\(.*\))\s*$/;
const NODE = /^\s*at\s+(?:(.+?)\s+\()?((?:\/|[A-Za-z]:\\|file:|node:|webpack:|https?:)[^()]*?):(\d+)(?::(\d+))?\)?\s*$/;
const PYTHON = /^\s*File "([^"]+)", line (\d+)(?:, in (.+))?/;
const GO_FILE = /^\s+(\S+\.go):(\d+)(?:\s+\+0x[0-9a-f]+)?\s*$/;
const RUBY = /^\s*(?:from\s+)?([^\s:]+\.rb):(\d+):in [`'](.+)'/;
const PHP = /^#\d+\s+(.+?)\((\d+)\):\s*(.+)$/;
const CAUSE = /^\s*(Caused by:|The above exception was the direct cause|During handling of the above exception|---> |Inner exception)/;
const HEADER = /^([\w$.]+(?:Exception|Error|Throwable|Panic|Fault)[\w$.]*)(?::\s*(.*))?$/;

/** Splits a stack trace into frames and picks the line most likely at fault. */
export function parseStack(text: string): ParsedStack {
  const frames: StackFrame[] = [];
  const exceptions: string[] = [];
  const votes: Record<StackLanguage, number> = { java: 0, python: 0, go: 0, javascript: 0, dotnet: 0, ruby: 0, php: 0, unknown: 0 };
  let cause = 0;
  let goFn = "";
  const lines = (text ?? "").replace(/\r\n?/g, "\n").split("\n");
  const add = (lang: StackLanguage, fn: string, file: string, line: string | undefined, column: string | undefined, raw: string) => {
    votes[lang]++;
    frames.push({ fn: fn.trim(), file: file.trim(), line: line ? Number(line) : null, column: column ? Number(column) : null, inApp: !isLibrary(file.trim(), fn.trim()), cause, raw: raw.trim() });
  };
  for (const raw of lines) {
    if (!raw.trim()) continue;
    if (CAUSE.test(raw)) {
      cause++;
      const header = raw.replace(/^\s*(Caused by:|---> |Inner exception:?)\s*/, "").trim();
      if (header && !/^(The above|During handling)/.test(header)) exceptions.push(header);
      continue;
    }
    let m: RegExpMatchArray | null;
    if ((m = raw.match(DOTNET))) { add("dotnet", m[1], m[2], m[3], undefined, raw); continue; }
    if ((m = raw.match(JAVA)) && m[2] && !/[/\\]/.test(m[2])) { add("java", m[1], m[2] || "", m[3], undefined, raw); continue; }
    if ((m = raw.match(NODE))) { add("javascript", m[1] ?? "<anonymous>", m[2], m[3], m[4], raw); continue; }
    if ((m = raw.match(PYTHON))) { add("python", m[3] ?? "<module>", m[1], m[2], undefined, raw); continue; }
    if ((m = raw.match(GO_FILE))) { add("go", goFn || "?", m[1], m[2], undefined, `${goFn}\n${raw}`); goFn = ""; continue; }
    if ((m = raw.match(RUBY))) { add("ruby", m[3], m[1], m[2], undefined, raw); continue; }
    if ((m = raw.match(PHP))) { add("php", m[3], m[1], m[2], undefined, raw); continue; }
    if ((m = raw.match(DOTNET_BARE))) { add("dotnet", m[1], "", undefined, undefined, raw); continue; }
    if (/^[\w./*()-]+\(.*\)$/.test(raw.trim()) && !/^\s/.test(raw)) { goFn = raw.trim().replace(/\(.*\)$/, ""); continue; }
    if (/^(goroutine \d+|panic:)/.test(raw.trim())) { votes.go++; if (raw.startsWith("panic:")) exceptions.push(raw.trim()); continue; }
    const h = raw.trim().match(HEADER);
    if (h && !/^\s/.test(raw) && exceptions.length <= cause) exceptions.push(raw.trim());
    else if (/^Traceback \(most recent call last\)/.test(raw.trim())) votes.python++;
    else if (!frames.length && !exceptions.length && raw.trim().length < 300) exceptions.push(raw.trim());
  }
  const language = (Object.entries(votes) as Array<[StackLanguage, number]>).filter(([k]) => k !== "unknown").sort((a, b) => b[1] - a[1])[0];
  const lang: StackLanguage = language && language[1] > 0 ? language[0] : "unknown";
  return { language: lang, exceptions, frames, culprit: culpritOf(frames, lang) };
}

/**
 * The frame most likely at fault: the deepest cause's innermost application
 * frame. Python and Ruby print the innermost call last within a section (Ruby
 * first, like Java); Python's last section is the one that was raised.
 */
function culpritOf(frames: StackFrame[], language: StackLanguage): number {
  if (!frames.length) return -1;
  const innermostLast = language === "python";
  // Python's chained tracebacks print the original first and the final last;
  // the deepest cause is the first section. Java's is the last "Caused by".
  const sections = [...new Set(frames.map((f) => f.cause))];
  const section = innermostLast ? sections[0] : sections[sections.length - 1];
  const inSection = frames.map((f, i) => [f, i] as const).filter(([f]) => f.cause === section);
  const ordered = innermostLast ? [...inSection].reverse() : inSection;
  const app = ordered.find(([f]) => f.inApp);
  if (app) return app[1];
  const anyApp = frames.findIndex((f) => f.inApp);
  return anyApp >= 0 ? anyApp : ordered[0][1];
}

/** "OrderService.java:42" from a frame: the file's last path segment and line. */
export function frameLocation(f: StackFrame): string {
  const file = f.file.split(/[\\/]/).pop() || f.file;
  return file ? `${file}${f.line !== null ? `:${f.line}` : ""}` : f.fn;
}

/** Frames grouped for display: runs of library frames fold into one row. */
export function foldFrames(frames: StackFrame[], culprit: number): Array<{ kind: "frame"; index: number } | { kind: "folded"; from: number; to: number }> {
  const out: Array<{ kind: "frame"; index: number } | { kind: "folded"; from: number; to: number }> = [];
  let run = -1;
  frames.forEach((f, i) => {
    const show = f.inApp || i === culprit || i === 0;
    if (show) {
      if (run >= 0) { out.push({ kind: "folded", from: run, to: i - 1 }); run = -1; }
      out.push({ kind: "frame", index: i });
    } else if (run < 0) run = i;
  });
  if (run >= 0) out.push({ kind: "folded", from: run, to: frames.length - 1 });
  return out;
}
