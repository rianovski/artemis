import { useEffect, useMemo, useState, type MouseEvent as ReactMouseEvent } from "react";
import { BaseEdge, Background, BackgroundVariant, Controls, EdgeLabelRenderer, Handle, MarkerType, Position, ReactFlow, type Edge, type EdgeProps, type Node, type NodeChange, type NodeProps } from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import { createPortal } from "react-dom";
import { Skeleton } from "../components/Skeleton.tsx";
import type { ObservabilityApi, ObsServiceMap, ObsWorkspace } from "../api/observability.ts";
import { layoutPacked, layoutStack, smoothPath, type GraphPoint } from "../domain/observabilityGraph.ts";
import { MANY_NODES, PRIVATE_GROUP, UNTRACED, buildMapView, isPlainGroup, namespacesOf, pairLinks, type MapBox, type MapLink, type MapPair } from "../domain/observabilityMap.ts";
import { HEALTH_COLORS, HEALTH_LABELS, PEER_KIND_ORDER, PEER_KINDS, peerKind } from "../domain/observabilityPeers.ts";
import { errorState, ms, pct, rps, usePageData, LoadError } from "./observabilityShared.tsx";
import { LanguageMark } from "./techBrand.tsx";
import { useWidth } from "./ObservabilityRootCause.tsx";
import { useServiceLanguages } from "./useServiceLanguages.ts";
import { InfoTip, SidePanel } from "./observabilityKit.tsx";
import { PeerGlyph } from "./observabilityPeerGlyph.tsx";
import { useUrlFilter } from "./observabilityUrl.ts";

interface TabProps { api: ObservabilityApi; workspace: ObsWorkspace; range: string; tick: number }
interface MapState { ns?: string; find?: string; errors?: boolean; view?: "namespaces" | "services"; untraced?: boolean; endpoints?: boolean; platform?: boolean }
type BoxData = { box: MapBox; dim: boolean; down: boolean; selected: boolean; language?: string; onOpen: (box: MapBox) => void };
type RouteData = { pair: MapPair; route: GraphPoint[]; text?: string };

const BOX_H = 60;
const BOX_MIN_W = 184, BOX_MAX_W = 236;
/** Wide enough for the name at 14px, so a box is never a row of ellipses. Traffic shows in line weight. */
const nameWidth = (box: MapBox) => Math.max(BOX_MIN_W, Math.min(BOX_MAX_W, Math.round(box.name.length * 7.8 + 30)));
/** Past this many lines, rates show only on the lines of the box or line under the pointer. */
const LABEL_UP_TO = 12;
const MAP_MIN_H = 280, MAP_PAD = 20;
/** 12px labels stay at least ~10px on screen; a bigger map pans instead of shrinking further. */
const READABLE_ZOOM = 0.74;
/** Below this width the map runs down the page in rows of small boxes, at life size. */
const PHONE = 600, PHONE_PAD = 10, PHONE_BOX_H = 54, PHONE_BOX_MIN_W = 104;

function BoxNode({ data }: NodeProps<Node<BoxData>>) {
  const { box, dim, down, selected, language, onOpen } = data;
  const state = errorState(box.error_pct);
  const endpoints = box.id === PRIVATE_GROUP;
  const opens = box.group ? !isPlainGroup(box.id) || endpoints : true;
  const kind = peerKind(box.kind);
  const system = box.system && box.system !== "http" ? box.system : "";
  const idle = !((box.rps ?? 0) > 0);
  const content = <>
    <span className="obs-map-kind"><PeerGlyph kind={box.kind} size={12} />{endpoints ? `Private · ${box.members} unnamed` : box.group ? (isPlainGroup(box.id) ? `${box.members} grouped` : `Namespace · ${box.members} services`) : `${kind.label}${system ? ` · ${system}` : ""}`}</span>
    <strong title={box.name}>{language && !box.group && <LanguageMark language={language} size={13} />}{box.name}</strong>
    <small>{idle ? "No traffic" : <>{rps(box.rps)}/s · {pct(box.error_pct)}{box.p95_ms !== null && <span className="obs-map-p95"> · p95 {ms(box.p95_ms)}</span>}</>}</small>
  </>;
  return <div className={`obs-map-node is-${box.kind} health-${box.health ?? "unknown"}${state ? ` has-${state}` : ""}${idle ? " is-idle" : ""}${box.context ? " is-context" : ""}${dim ? " is-dim" : ""}${selected ? " is-selected" : ""}`}
    title={`${HEALTH_LABELS[box.health ?? "unknown"]}`}>
    <Handle type="target" position={down ? Position.Top : Position.Left} isConnectable={false} />
    {opens ? <button type="button" className="obs-map-open" onClick={() => onOpen(box)}>{content}</button> : <div className="obs-map-open">{content}</div>}
    <Handle type="source" position={down ? Position.Bottom : Position.Right} isConnectable={false} />
  </div>;
}

/** Drawn along the layout's own route, so a line never loops around the map to reach its handle. */
function RouteEdge({ id, data, style, markerEnd, markerStart }: EdgeProps<Edge<RouteData>>) {
  const route = data?.route ?? [];
  if (route.length < 2) return null;
  const mid = route[Math.floor(route.length / 2)];
  const before = route[Math.floor(route.length / 2) - 1] ?? mid;
  const at = route.length % 2 ? mid : { x: (mid.x + before.x) / 2, y: (mid.y + before.y) / 2 };
  return <>
    <BaseEdge id={id} path={smoothPath(route)} style={style} markerEnd={markerEnd} markerStart={markerStart} interactionWidth={16} />
    {data?.text && <EdgeLabelRenderer><span className="obs-map-edge-label" style={{ transform: `translate(-50%, -50%) translate(${at.x}px, ${at.y}px)` }}>{data.text}</span></EdgeLabelRenderer>}
  </>;
}

const nodeTypes = { box: BoxNode };
const edgeTypes = { route: RouteEdge };

type Hovered = { x: number; y: number } & ({ box: MapBox; callers: number; callees: number } | { pair: MapPair });

const linkText = (link: MapLink) => `${rps(link.rps)}/s${link.error_pct ? ` · ${pct(link.error_pct)}` : ""}${link.via ? " · via public address" : ""}`;
const VIA_NOTE = "Left through a public address (its own hostname, behind a CDN or the corporate edge) and came back in here.";

function HoverCard({ hovered }: { hovered: Hovered }) {
  const lines: Array<[string, string]> = "box" in hovered
    ? [["Namespace", hovered.box.group ? "-" : hovered.box.namespace || "-"], ["Requests", `${rps(hovered.box.rps)}/s`], ["Errors", pct(hovered.box.error_pct)], ["p95", ms(hovered.box.p95_ms)], ["Called by", String(hovered.callers)], ["Calls", String(hovered.callees)], ...(hovered.box.untraced !== null ? [["Untraced callers", `${rps(hovered.box.untraced)}/s`] as [string, string]] : []), ...(hovered.box.group ? [["Holds", String(hovered.box.members)] as [string, string]] : [])]
    : [hovered.pair.link, ...(hovered.pair.back ? [hovered.pair.back] : [])].flatMap((link): Array<[string, string]> => [
      ...(hovered.pair.back ? [[`${link.source} → ${link.target}`, ""] as [string, string]] : []),
      ["Requests", `${rps(link.rps)}/s`], ["Errors", pct(link.error_pct)], ["p95", ms(link.p95_ms)], ...(link.calls > 1 ? [["Service pairs", String(link.calls)] as [string, string]] : []), ...(link.via ? [["Via public address", `${rps(link.via_rps)}/s`] as [string, string]] : [])]);
  const left = Math.min(hovered.x + 14, window.innerWidth - 300);
  const title = "box" in hovered ? hovered.box.name : hovered.pair.back ? `${hovered.pair.link.source} ⇄ ${hovered.pair.link.target}` : `${hovered.pair.link.source} → ${hovered.pair.link.target}`;
  return createPortal(<div className="obs-hover-card obs-map-card observability" style={{ left, top: Math.min(hovered.y + 16, window.innerHeight - (lines.length * 20 + 50)) }} aria-hidden="true">
    <b>{title}</b>
    {lines.map(([label, value], index) => value ? <div key={index}><span>{label}</span><strong>{value}</strong></div> : <i key={index}>{label}</i>)}
  </div>, document.body);
}

/** Only the kinds on the map: a key for boxes that are not there is more to read for nothing. */
function MapLegend({ kinds }: { kinds: Set<string> }) {
  const shown = PEER_KIND_ORDER.filter((k) => kinds.has(k));
  return <div className="obs-map-legend" aria-label="Legend">
    <span className="obs-map-legend-group" title="Services are judged by error rate (1% degraded, 5% failing) and p95 (500 ms, 2 s).">{(["ok", "warn", "critical", "unknown"] as const).map((h) => <span key={h}><i className="obs-map-swatch" style={{ background: HEALTH_COLORS[h] }} />{HEALTH_LABELS[h]}</span>)}</span>
    {shown.length > 1 && <span className="obs-map-legend-group">{shown.map((k) => <span key={k}><PeerGlyph kind={k} size={12} />{PEER_KINDS[k].label}</span>)}</span>}
  </div>;
}

/** What one box is: its numbers, who calls it and what it calls. */
function NodePanel({ box, links, names, onSelect, onOpenService, onClose }: { box: MapBox; links: MapLink[]; names: Map<string, string>; onSelect: (id: string) => void; onOpenService: (name: string) => void; onClose: () => void }) {
  const callers = links.filter((l) => l.target === box.id), calls = links.filter((l) => l.source === box.id);
  const list = (rows: MapLink[], end: "source" | "target") => rows.length ? <ul className="obs-map-peers">{[...rows].sort((a, b) => (b.rps ?? 0) - (a.rps ?? 0)).map((l) => {
    const id = l[end];
    return <li key={id}><button type="button" className="obs-link" onClick={() => onSelect(id)}>{names.get(id) ?? id}</button><small className="muted">{rps(l.rps)}/s{l.error_pct ? ` · ${pct(l.error_pct)}` : ""}</small></li>;
  })}</ul> : <p className="muted">None.</p>;
  return <SidePanel label={`${box.name} on the map`} wide={false} onClose={onClose}
    header={<><h3><PeerGlyph kind={box.kind} /> {box.name}</h3><small className="muted">{box.group ? `${box.members} grouped` : `${peerKind(box.kind).label}${box.system ? ` · ${box.system}` : ""}`}{box.namespace ? ` · ${box.namespace}` : ""}</small></>}>
    <div className="obs-map-panel">
      <p className="obs-map-health" style={{ color: HEALTH_COLORS[box.health ?? "unknown"] }}>{HEALTH_LABELS[box.health ?? "unknown"]}</p>
      <dl className="obs-map-stats">
        <div><dt>Requests</dt><dd>{rps(box.rps)}/s</dd></div>
        <div><dt>Errors</dt><dd className={errorState(box.error_pct) ? `is-${errorState(box.error_pct)}` : ""}>{pct(box.error_pct)}</dd></div>
        <div><dt>p95</dt><dd>{ms(box.p95_ms)}</dd></div>
        <div><dt>Called by</dt><dd>{callers.length}</dd></div>
        <div><dt>Calls</dt><dd>{calls.length}</dd></div>
      </dl>
      {box.kind === "service" && !box.group && <p><button type="button" className="btn btn-secondary" onClick={() => onOpenService(box.id)}>Open service page</button></p>}
      <h4>Called by</h4>
      {box.untraced !== null && <p className="obs-map-untraced">Untraced callers <small className="muted">{rps(box.untraced)}/s, callers whose spans could not be paired</small></p>}
      {box.untraced === null || callers.length ? list(callers, "source") : null}
      <h4>Calls</h4>{list(calls, "target")}
    </div>
  </SidePanel>;
}

export function ServiceMapTab({ api, workspace, range, tick, onOpen }: TabProps & { onOpen: (name: string) => void }) {
  const { data, error } = usePageData<ObsServiceMap>(() => api.serviceMap(workspace.cluster, workspace.project, range), [api, workspace.cluster, workspace.project, range, tick]);
  const languages = useServiceLanguages(api, workspace);
  const [state, set] = useUrlFilter<MapState>("map", {});
  const [hover, setHover] = useState<string | null>(null);
  const [hovered, setHovered] = useState<Hovered | null>(null);
  const [chosen, setChosen] = useState<string | null>(null);
  // React Flow hides a node until it knows its size, and only reports sizes
  // through onNodesChange: nodes rebuilt on hover or refresh carry them back.
  const [sizes, setSizes] = useState<Record<string, { width: number; height: number }>>({});
  const picked = useMemo(() => (state.ns ?? "").split(",").filter(Boolean), [state.ns]);
  const many = (data?.nodes.length ?? 0) > MANY_NODES;
  const filtering = picked.length > 0 || Boolean(state.find);
  const grouped = state.view ? state.view === "namespaces" : many && !filtering;
  const view = useMemo(() => data ? buildMapView(data, { namespaces: picked, search: state.find ?? "", errorsOnly: Boolean(state.errors), grouped, untraced: Boolean(state.untraced), endpoints: Boolean(state.endpoints), platform: Boolean(state.platform) }) : null, [data, picked, state.find, state.errors, grouped, state.untraced, state.endpoints, state.platform]);
  const [card, width] = useWidth();
  const namespaces = useMemo(() => (data ? namespacesOf(data) : []), [data]);
  const near = useMemo(() => {
    if (!hover || !view) return null;
    const ids = new Set([hover]);
    for (const link of view.links) { if (link.source === hover) ids.add(link.target); if (link.target === hover) ids.add(link.source); }
    return ids;
  }, [hover, view]);
  const pairs = useMemo(() => (view ? pairLinks(view.links) : []), [view]);
  const widths = useMemo(() => new Map((view?.boxes ?? []).map((b) => [b.id, nameWidth(b)])), [view]);
  const graph = useMemo(() => {
    if (!view || !width) return null;
    const phone = width < PHONE;
    // Busier lines weigh more, so dagre keeps them short and straight.
    const busiest = Math.max(1e-9, ...pairs.map(({ link, back }) => (link.rps ?? 0) + (back?.rps ?? 0)));
    const weigh = pairs.map(({ link, back }) => ({ from: link.source, to: link.target, weight: 1 + Math.round(4 * Math.sqrt(((link.rps ?? 0) + (back?.rps ?? 0)) / busiest)) }));
    if (phone) {
      const inner = width - 2 * PHONE_PAD;
      const s = layoutStack(view.boxes.map((b) => b.id), weigh, { width: inner, columns: Math.max(2, Math.floor((inner + 8) / (PHONE_BOX_MIN_W + 8))), boxHeight: PHONE_BOX_H, gap: 8, rowGap: 12, rankGap: 40 });
      return { ...s, down: true, phone, height: Math.round(s.height + 2 * PHONE_PAD), overflow: false, viewport: { x: PHONE_PAD, y: PHONE_PAD, zoom: 1 } };
    }
    const room = Math.max(200, width - 2 * MAP_PAD);
    const g = layoutPacked(view.boxes.map((b) => ({ id: b.id, width: widths.get(b.id) ?? BOX_MIN_W, height: BOX_H })),
      weigh,
      { maxWidth: room / READABLE_ZOOM, across: { nodeGap: 12, rankGap: 64 }, down: { nodeGap: 16, rankGap: 48 }, gap: 32 });
    // As large as the width allows up to life size, never smaller than readable. The card
    // grows with the drawing, so the page scrolls it; only a part wider than the card pans.
    const zoom = Math.max(READABLE_ZOOM, Math.min(1, room / g.width));
    const height = Math.round(Math.max(MAP_MIN_H, g.height * zoom + 2 * MAP_PAD));
    const x = g.width * zoom <= room ? (width - g.width * zoom) / 2 : MAP_PAD;
    return { ...g, boxWidth: 0, down: false, phone, height, overflow: g.width * zoom > room + 1, viewport: { x, y: (height - g.height * zoom) / 2, zoom } };
  }, [view, pairs, widths, width]);
  const drawn = useMemo(() => {
    if (!view || !graph) return { nodes: [] as Node<BoxData>[], edges: [] as Edge<RouteData>[] };
    const drill = (box: MapBox) => {
      if (box.id === PRIVATE_GROUP) set({ ...state, endpoints: true });
      else if (box.group) set({ ...state, ns: box.id, view: "services" });
      else setChosen(box.id);
    };
    const busiest = Math.max(1, ...view.links.map((l) => l.rps ?? 0));
    const labelled = !graph.phone && pairs.length <= LABEL_UP_TO;
    return {
      nodes: view.boxes.map((box): Node<BoxData> => ({ id: box.id, type: "box", width: graph.boxWidth || (widths.get(box.id) ?? BOX_MIN_W), height: graph.phone ? PHONE_BOX_H : BOX_H, position: graph.at.get(box.id) ?? { x: 0, y: 0 }, data: { box, dim: Boolean(near && !near.has(box.id)), down: graph.down, selected: chosen === box.id, language: box.kind === "service" ? languages.get(box.name) : undefined, onOpen: drill } })),
      edges: pairs.map((pair): Edge<RouteData> => {
        const { link, back } = pair;
        const lit = hover === link.source || hover === link.target;
        const risk = errorState(Math.max(link.error_pct ?? 0, back?.error_pct ?? 0));
        const stroke = lit ? "var(--accent-color)" : risk === "bad" ? "var(--red-500)" : risk === "warn" ? "var(--amber-500)" : "var(--neutral-400)";
        const rate = (link.rps ?? 0) + (back?.rps ?? 0);
        // A line nothing flowed on, or one from callers outside the traces, is background.
        const faint = !lit && !risk && (rate <= 0 || link.source === UNTRACED);
        const marker = { type: MarkerType.ArrowClosed, color: stroke, width: 14, height: 14 };
        return {
          id: `${link.source}->${link.target}`, source: link.source, target: link.target, type: "route",
          animated: lit && rate > 0,
          zIndex: lit ? 1 : 0,
          style: { stroke, strokeWidth: 1.2 + 2.6 * Math.sqrt(rate / busiest), opacity: near ? (lit ? 1 : 0.06) : risk ? 0.9 : faint ? 0.3 : 0.6, strokeDasharray: faint ? "3 4" : (link.kind === "queue" || link.via) && !lit ? "6 4" : undefined },
          markerEnd: marker,
          markerStart: back ? marker : undefined,
          data: { pair, route: graph.routes.get(`${link.source}\0${link.target}`) ?? [], text: labelled || lit ? (back ? `${linkText(link)} ⇄ ${linkText(back)}` : linkText(link)) : undefined },
        };
      }),
    };
  }, [view, graph, pairs, near, hover, state, set, widths, chosen, languages]);
  const nodes = useMemo(() => drawn.nodes.map((node) => (sizes[node.id] ? { ...node, measured: sizes[node.id] } : node)), [drawn.nodes, sizes]);
  const measure = (changes: NodeChange<Node<BoxData>>[]) => setSizes((current) => {
    let next = current;
    for (const change of changes) {
      if (change.type !== "dimensions" || !change.dimensions) continue;
      const { width, height } = change.dimensions;
      if (current[change.id]?.width === width && current[change.id]?.height === height) continue;
      if (next === current) next = { ...current };
      next[change.id] = { width, height };
    }
    return next;
  });
  // The drawing changes under a pointer that may no longer be over anything.
  useEffect(() => { setHover(null); setHovered(null); }, [state.ns, state.find, state.view, state.errors]);
  if (error) return <LoadError message={error} />;
  if (!data || !view) return <Skeleton lines={6} />;
  if (!data.edges.length) return <p className="muted obs-empty">No calls between services in this range. The map appears once services send traces.</p>;
  const toggleNamespace = (name: string) => {
    const next = picked.includes(name) ? picked.filter((n) => n !== name) : [...picked, name];
    set({ ...state, ns: next.join(",") || undefined, view: next.length ? "services" : state.view });
  };
  const links = view.links;
  const names = new Map(view.boxes.map((b) => [b.id, b.name]));
  const kinds = new Set(view.boxes.map((b) => b.kind as string));
  const hasUntraced = data.nodes.some((n) => n.id === UNTRACED);
  const hasPrivate = data.nodes.some((n) => n.kind === "private");
  const hasPlatform = data.nodes.some((n) => n.kind === "kubernetes" || n.kind === "local" || n.kind === "telemetry");
  const folded = [
    view.folded.untraced ? `Untraced callers reach ${view.folded.untraced} ${view.folded.untraced === 1 ? "box" : "boxes"}; their rate is on each box's details.` : "",
    view.folded.endpoints > 1 ? `${view.folded.endpoints} unnamed private endpoints share one box.` : "",
    view.folded.platform ? `Calls to the Kubernetes API, within a pod and to tracer agents are hidden (${view.folded.platform} ${view.folded.platform === 1 ? "caller" : "callers"}).` : "",
    links.some((l) => l.via) ? "A dashed line marked “via public address” is a call that went out to the service's public hostname and came back in through the gateway." : "",
  ].filter(Boolean).join(" ");
  const nodeHover = (event: ReactMouseEvent, node: Node<BoxData>) => {
    // A tap opens the panel, which says the same and more.
    if (graph?.phone) return;
    setHover(node.id);
    setHovered({ x: event.clientX, y: event.clientY, box: node.data.box, callers: links.filter((l) => l.target === node.id).length, callees: links.filter((l) => l.source === node.id).length });
  };
  return <div className="obs-page">
    <div className="obs-map-tools obs-filter-bar">
      <input type="search" aria-label="Find a service or namespace" placeholder="Find a service or namespace" value={state.find ?? ""} onChange={(event) => set({ ...state, find: event.target.value || undefined })} />
      <div className="obs-map-switch" role="group" aria-label="Boxes per">
        <button type="button" aria-pressed={grouped} onClick={() => set({ ...state, view: "namespaces" })}>Namespaces</button>
        <button type="button" aria-pressed={!grouped} onClick={() => set({ ...state, view: "services" })}>Services</button>
      </div>
      <label className="obs-check"><input type="checkbox" checked={Boolean(state.errors)} onChange={(event) => set({ ...state, errors: event.target.checked || undefined })} /> With errors</label>
      {hasUntraced && <label className="obs-check"><input type="checkbox" checked={Boolean(state.untraced)} onChange={(event) => set({ ...state, untraced: event.target.checked || undefined })} /> Untraced callers</label>}
      {hasPlatform && <label className="obs-check"><input type="checkbox" checked={Boolean(state.platform)} onChange={(event) => set({ ...state, platform: event.target.checked || undefined })} /> Platform calls</label>}
      {hasPrivate && !grouped && <label className="obs-check"><input type="checkbox" checked={Boolean(state.endpoints)} onChange={(event) => set({ ...state, endpoints: event.target.checked || undefined })} /> Each private endpoint</label>}
      <small className="muted">{view.boxes.length} of {view.total} boxes · {view.links.length} calls</small>
      {(filtering || state.errors) && <button type="button" className="btn btn-secondary" onClick={() => set({ ...state, ns: undefined, find: undefined, errors: undefined })}>Clear</button>}
    </div>
    {namespaces.length > 1 && <div className="obs-map-namespaces" role="group" aria-label="Namespaces">
      {namespaces.map((n) => <button key={n.name} type="button" className="obs-chip" aria-pressed={picked.includes(n.name)} onClick={() => toggleNamespace(n.name)}>{n.name} <small>{n.services}</small></button>)}
    </div>}
    <div className="obs-map-key">
      <MapLegend kinds={kinds} />
      <p className="muted obs-map-hint">{grouped ? "One box per namespace; click one to see its services." : "Caller → callee; thicker lines carry more traffic."} Last 5 minutes.
        <InfoTip label="How to read this map" text={`${grouped ? "One box per namespace; click one to see its services." : "Arrows run from caller to callee; thicker lines carry more traffic, dashed ones none."} Hover a box to trace its calls, click it for details.${folded ? ` ${folded}` : ""}`} /></p>
    </div>
    {view.boxes.length === 0 ? <p className="muted obs-empty">Nothing on the map matches these filters.</p> : <div ref={card} className={`card obs-map${graph?.phone ? " is-phone" : ""}`} aria-label="Service map" style={{ height: graph?.height ?? MAP_MIN_H }} onMouseLeave={() => { setHover(null); setHovered(null); }}>
      {graph && <ReactFlow key={`${grouped}|${state.ns ?? ""}|${state.errors ?? ""}|${state.untraced ?? ""}|${state.endpoints ?? ""}|${state.platform ?? ""}|${view.boxes.length}|${Math.round(width / 40)}`} nodes={nodes} edges={drawn.edges} onNodesChange={measure} nodeTypes={nodeTypes} edgeTypes={edgeTypes}
        defaultViewport={graph.viewport} fitViewOptions={{ padding: 0.06, maxZoom: 1 }}
        nodesConnectable={false} nodesDraggable={false} minZoom={0.2} maxZoom={1.6} proOptions={{ hideAttribution: false }} zoomOnScroll={false} preventScrolling={false} panOnDrag={!graph.phone} zoomOnPinch={!graph.phone} zoomOnDoubleClick={!graph.phone}
        onNodeMouseEnter={nodeHover} onNodeMouseMove={nodeHover} onNodeMouseLeave={() => { setHover(null); setHovered(null); }}
        onEdgeMouseEnter={(event, edge) => setHovered({ x: event.clientX, y: event.clientY, pair: (edge.data as RouteData).pair })}
        onEdgeMouseMove={(event, edge) => setHovered({ x: event.clientX, y: event.clientY, pair: (edge.data as RouteData).pair })}
        onEdgeMouseLeave={() => setHovered(null)}>
        <Background variant={BackgroundVariant.Dots} color="color-mix(in srgb, var(--blue-100) 40%, transparent)" gap={28} size={1} />
        {!graph.phone && <Controls showInteractive={false} position="top-left" />}
      </ReactFlow>}
      {graph?.overflow ? <span className="obs-map-more" aria-hidden="true">Drag to see more →</span> : null}
    </div>}
    {hovered && <HoverCard hovered={hovered} />}
    {chosen && (() => {
      const box = view.boxes.find((b) => b.id === chosen);
      return box ? <NodePanel box={box} links={links} names={names} onSelect={setChosen} onOpenService={onOpen} onClose={() => setChosen(null)} /> : null;
    })()}
    <div className="obs-section">
      <div className="ui-analytics-section-heading"><div><h3>Calls</h3><p className="muted">What the map shows, as a table. A name opens its details, as a box on the map does.</p></div></div>
      <div className="table-wrap ui-analytics-table-shell">
        <table className="ui-analytics-table obs-table">
          <thead><tr><th>From</th><th>To</th><th>Type</th><th className="num">Requests/s</th><th className="num">Error</th><th className="num">p95</th></tr></thead>
          <tbody>{links.map((edge) => <tr key={`${edge.source}->${edge.target}`}>
            <td><button type="button" className="obs-link" onClick={() => setChosen(edge.source)}>{names.get(edge.source) ?? edge.source}</button></td>
            <td><button type="button" className="obs-link" onClick={() => setChosen(edge.target)}>{names.get(edge.target) ?? edge.target}</button></td>
            <td><span className="obs-chip">{peerKind(edge.kind).label}</span>{edge.via && <span className="obs-chip" title={VIA_NOTE}>via public address</span>}</td>
            <td className="num">{rps(edge.rps)}</td>
            <td className={`num${errorState(edge.error_pct) ? ` is-${errorState(edge.error_pct)}` : ""}`}>{pct(edge.error_pct)}</td>
            <td className="num">{ms(edge.p95_ms)}</td>
          </tr>)}</tbody>
        </table>
      </div>
    </div>
  </div>;
}
