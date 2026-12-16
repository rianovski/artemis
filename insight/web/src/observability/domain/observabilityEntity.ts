// Observability phase 13.0: every name on a page is something you can open.
// An entity is what a name points at; opening one either navigates (a
// service, an endpoint, a trace) or stacks a side panel (the rest). The open
// panels live in the address as `panel=<kind>:<id>,…` so Back closes them and
// a copied link opens the same stack.

export type ObsEntity =
  | { kind: "service"; name: string }
  | { kind: "service-preview"; name: string }
  | { kind: "endpoint"; service: string; name: string }
  | { kind: "trace"; id: string }
  | { kind: "pod"; namespace: string; name: string }
  | { kind: "workload"; namespace: string; name: string }
  | { kind: "namespace"; name: string }
  | { kind: "node"; name: string }
  | { kind: "image"; name: string }
  | { kind: "cve"; id: string };

export type PanelEntity = Extract<ObsEntity, { kind: "pod" | "workload" | "namespace" | "node" | "image" | "cve" | "service-preview" }>;

export const PANEL_KINDS: ReadonlySet<string> = new Set(["pod", "workload", "namespace", "node", "image", "cve", "service-preview"]);

/** At most this many panels stack; opening another drops the oldest. */
export const MAX_PANELS = 6;

export const isPanel = (e: ObsEntity): e is PanelEntity => PANEL_KINDS.has(e.kind);

/** What the entity is called on screen. */
export function entityLabel(e: ObsEntity): string {
  switch (e.kind) {
    case "service": case "service-preview": case "namespace": case "node": case "image": return e.name;
    case "endpoint": return `${e.service} ${e.name}`;
    case "trace": return e.id;
    case "pod": case "workload": return e.name;
    case "cve": return e.id;
  }
}

export const KIND_LABELS: Record<ObsEntity["kind"], string> = {
  service: "Service", "service-preview": "Service preview", endpoint: "Endpoint", trace: "Trace", pod: "Pod", workload: "Workload",
  namespace: "Namespace", node: "Node", image: "Image", cve: "Vulnerability",
};

// Names in Kubernetes never hold "," or "|", so they separate entries and parts.
const enc = (s: string) => encodeURIComponent(s);
const dec = (s: string) => { try { return decodeURIComponent(s); } catch { return ""; } };

/** One panel as written in the address. */
export function entityKey(e: PanelEntity): string {
  switch (e.kind) {
    case "pod": case "workload": return `${e.kind}:${enc(e.namespace)}|${enc(e.name)}`;
    case "namespace": case "node": case "image": case "service-preview": return `${e.kind}:${enc(e.name)}`;
    case "cve": return `cve:${enc(e.id)}`;
  }
}

/** One address entry back into a panel, or null when it is not one. */
export function parseEntity(text: string): PanelEntity | null {
  const at = text.indexOf(":");
  if (at <= 0) return null;
  const kind = text.slice(0, at), rest = text.slice(at + 1);
  if (!rest) return null;
  if (kind === "pod" || kind === "workload") {
    const [ns, name, extra] = rest.split("|");
    if (extra !== undefined || !ns || !name) return null;
    const namespace = dec(ns), n = dec(name);
    return namespace && n ? { kind, namespace, name: n } : null;
  }
  const value = dec(rest);
  if (!value || value.includes("|")) return null;
  if (kind === "namespace" || kind === "node" || kind === "image" || kind === "service-preview") return { kind, name: value };
  if (kind === "cve") return /^[A-Za-z0-9][A-Za-z0-9._:-]{2,63}$/.test(value) ? { kind, id: value } : null;
  return null;
}

export const panelsToParam = (panels: PanelEntity[]): string | null => (panels.length ? panels.map(entityKey).join(",") : null);

export function panelsFromParam(param: string | null): PanelEntity[] {
  if (!param) return [];
  return param.split(",").map(parseEntity).filter((e): e is PanelEntity => e !== null).slice(-MAX_PANELS);
}

/** The stack after opening e: the same panel on top again changes nothing, one already lower moves to the top. */
export function pushPanel(stack: PanelEntity[], e: PanelEntity): PanelEntity[] {
  const key = entityKey(e);
  const rest = stack.filter((p) => entityKey(p) !== key);
  return [...rest, e].slice(-MAX_PANELS);
}

// Kubernetes makes generated name parts from this alphabet (no vowels), so a
// word like "exporter" is never taken for one.
const GENERATED = "[bcdfghjklmnpqrstvwxz2456789]";
const RS_HASH = new RegExp(`^${GENERATED}{5,10}$`);
const POD_SUFFIX = new RegExp(`^${GENERATED}{5}$`);

/** A CronJob's run: the Job's name, then the scheduled minute since the epoch. */
const CRONJOB_RUN = /-\d{8,}$/;
const CRONJOB_RUN_POD = /-\d{8,}-[a-z0-9]{5}$/;

/**
 * A pod's workload, as a person looks after it: the owner when reported, the
 * CronJob for a run's Job (`sync-29949000` → `sync`), and from the pod's
 * name when the owner is not reported (`api-7c9d8f6b5-x2k4q` → `api`).
 */
export function workloadOfPod(pod: string, owner?: string, ownerKind?: string): string {
  if (owner) return ownerKind === "Job" && CRONJOB_RUN.test(owner) ? owner.replace(CRONJOB_RUN, "") : owner;
  if (CRONJOB_RUN_POD.test(pod)) return pod.replace(CRONJOB_RUN_POD, "");
  const parts = pod.split("-");
  const last = parts[parts.length - 1];
  if (parts.length >= 3 && RS_HASH.test(parts[parts.length - 2]) && POD_SUFFIX.test(last)) return parts.slice(0, -2).join("-");
  if (parts.length >= 2 && (/^\d+$/.test(last) || POD_SUFFIX.test(last))) return parts.slice(0, -1).join("-");
  return pod;
}
