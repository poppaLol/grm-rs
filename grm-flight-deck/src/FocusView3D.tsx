// Focus view: one record and what hangs off it, drawn as a branching tree of boxes on the
// ground. Uses the same 3D stack as Graph3DCanvas (three.js through 3d-force-graph) with every
// box pinned in place, so nothing here is force-directed. Loaded lazily, like the 3D graph.

import { useEffect, useMemo, useRef, useState } from "react";
import ForceGraph3D, { type ForceGraph3DInstance } from "3d-force-graph";
import * as THREE from "three";
import { ChevronRight, Maximize, PanelRightOpen, RefreshCw, X } from "lucide-react";

import {
  buildFocusTree,
  FOCUS_MAX_DEPTH,
  FOCUS_NO_STATUS_COLOR,
  FOCUS_STATUSES,
  layoutFocusTree,
  type FocusBox,
  type FocusLayout
} from "./focusTree";
import { SCHEMA_FOCUS_LABELS } from "./schemaFocus";
import { colorForToken } from "./modelColors";
import type { BandSettingsOverlay } from "./orderedBands";
import { fitCamera, type Point3 } from "./view3d";
import type { FlightDeckVisualProjection, FocusRequest, FocusState, GraphSelection, SelectedGraphItem } from "./types";

interface FocusView3DProps {
  focus: FocusState;
  visualProjection: FlightDeckVisualProjection | null;
  /** Ordered-band settings: a field chosen there orders the branches of that model here. */
  visualBands?: BandSettingsOverlay;
  selection: GraphSelection | null;
  onSelect: (item: SelectedGraphItem | null) => void;
  onHover: (label: string | null) => void;
  /** Asks for another focus: a drill-down, a step back along the trail, or new bounds. */
  onFocus: (request: FocusRequest) => void;
  onClear: () => void;
  /** Fetches the same focus again. */
  onRefresh?: () => void;
  refreshing?: boolean;
  onOpenDetails?: () => void;
  /**
   * What the boxes stand for. "schema": models and the legal links between them, read from the
   * loaded schema, not records; the view says so wherever it would say "record".
   */
  subject?: FocusSubject;
}

export type FocusSubject = "records" | "schema";

/** The words that differ between a focus on a record and a focus on the schema. */
const WORDING = {
  records: {
    view: "Focus view",
    leave: "All records",
    leaveTitle: "Leave the focus view",
    one: "record",
    many: "records",
    clearTitle: "Leave the focus view and return to the graph",
    depthTitle: "How many links out from the focused record to show",
    directionTitle: "Follow only links leaving each record, or links arriving at it as well"
  },
  schema: {
    view: "Schema focus",
    leave: "Schema",
    leaveTitle: "Leave the schema focus and return to the whole schema",
    one: "model",
    many: "models",
    clearTitle: "Leave the schema focus and return to the whole schema",
    depthTitle: "How many links out from the focused model to show",
    directionTitle: "Follow only the links a model may have to others, or the links others may have to it as well"
  }
} as const;

type FocusNode = { id: string; box: FocusBox; x: number; y: number; z: number; fx: number; fy: number; fz: number };
type Graph = ForceGraph3DInstance<FocusNode, { source: string; target: string }>;
type ViewAngle = "3d" | "top";

const BACKGROUND = "#0a0d0e";
/** The focused record's face: a grey clear of the background, so the box reads as solid. */
const ROOT_FACE = "#2b3338";
const CONNECTOR_COLOR = "#8fa3ad";
/** Arrowheads are brighter than the lines they lie on, so the direction reads from a distance. */
const ARROW_COLOR = "#dfe8ec";
// World units: an arrowhead's length along its connector, and its width across it.
const ARROW_LENGTH = 5;
const ARROW_WIDTH = 5.2;
const SELECTED_COLOR = "#ffb000";
// The tree is seen from above and in front, like the 3D box plan but steeper and nearly
// square on: the labels lie on top of the boxes and read left to right.
const VIEW_DIRECTIONS: Record<ViewAngle, Point3> = {
  "3d": { x: 0.07, y: 1, z: 0.9 },
  // Not quite straight down, so orbiting from here keeps a steady horizon.
  top: { x: 0, y: 1, z: 0.1 }
};
// Canvas pixels per world unit for the text on a box.
const LABEL_SCALE = 10;
// Two clicks on a record within this long re-focus on it.
const DOUBLE_CLICK_MS = 450;
// How long the canvas size must hold still before the tree is framed again, and how long that takes.
const RESIZE_REFIT_DELAY_MS = 120;
const RESIZE_REFIT_MS = 200;

/** Says on the canvas element that the last change of size has been dealt with. */
function markSizeSettled(element: HTMLElement) {
  element.dataset.size = "settled";
  element.dataset.sizeGeneration = String(Number(element.dataset.sizeGeneration ?? 0) + 1);
}

export default function FocusView3D({
  focus,
  visualProjection,
  visualBands,
  selection,
  onSelect,
  onHover,
  onFocus,
  onClear,
  onRefresh,
  refreshing = false,
  onOpenDetails,
  subject = "records"
}: FocusView3DProps) {
  const schema = subject === "schema";
  const words = WORDING[subject];
  const subjectRef = useRef(subject);
  subjectRef.current = subject;
  const containerRef = useRef<HTMLDivElement | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  const legendRef = useRef<HTMLUListElement | null>(null);
  const notesRef = useRef<HTMLDivElement | null>(null);
  const graphRef = useRef<Graph | null>(null);
  const sceneRef = useRef<{ group: THREE.Group; dispose: () => void } | null>(null);
  const outlineRef = useRef<THREE.LineSegments | null>(null);
  const layoutRef = useRef<FocusLayout | null>(null);
  const selectedKeyRef = useRef<string | null>(null);
  const lastClickRef = useRef<{ key: string; time: number } | null>(null);
  const callbacksRef = useRef({ onSelect, onHover, onFocus });
  callbacksRef.current = { onSelect, onHover, onFocus };
  const focusRef = useRef(focus);
  focusRef.current = focus;
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const [angle, setAngle] = useState<ViewAngle>("top");
  const angleRef = useRef(angle);
  angleRef.current = angle;
  // The camera is framed afresh for a new focus or new bounds, and left alone on a refresh.
  const framedRef = useRef("");
  // Set when the reader orbits, zooms or pans; cleared by every fit.
  const movedByHandRef = useRef(false);
  const fitRef = useRef<(ms: number) => void>(() => {});

  const result = focus.result;
  // A model may link to itself, and that is part of its schema; a record's tree leaves such links out.
  const tree = useMemo(() => result ? buildFocusTree(result, schema ? undefined : visualBands, { selfLinks: schema }) : null, [result, visualBands, schema]);
  const layout = useMemo(() => {
    if (!tree) return null;
    const tokens = new Map(visualProjection?.nodeModels.map((model) => [model.model, model.colorToken]));
    return layoutFocusTree(tree, (model) => colorForToken(tokens.get(model), model), schema ? SCHEMA_FOCUS_LABELS : undefined);
  }, [tree, visualProjection, schema]);
  layoutRef.current = layout;

  // Create the WebGL scene once per mount.
  useEffect(() => {
    const element = containerRef.current;
    if (!element) return;
    const graph = new ForceGraph3D(element, {
      controlType: "orbit",
      // Pixel readback is only needed by browser tests; it costs a buffer copy every frame.
      rendererConfig: { antialias: true, preserveDrawingBuffer: navigator.webdriver }
    }) as unknown as Graph;
    graphRef.current = graph;
    graph
      .backgroundColor(BACKGROUND)
      .showNavInfo(false)
      .width(element.clientWidth)
      .height(element.clientHeight)
      .nodeId("id")
      // Every box is pinned: the layout is the tree, not a simulation, and nothing can be dragged.
      .enableNodeDrag(false)
      .warmupTicks(0)
      .cooldownTicks(2)
      .nodeLabel((node) => tooltip(node.box, subjectRef.current))
      .onNodeHover((node) => {
        element.style.cursor = node?.box.recordId ? "pointer" : "";
        callbacksRef.current.onHover(node ? hoverLabel(node.box, subjectRef.current) : null);
      })
      .onNodeClick((node) => {
        const box = node.box;
        if (!box.recordId) return;
        const now = performance.now();
        const last = lastClickRef.current;
        lastClickRef.current = { key: box.key, time: now };
        const current = focusRef.current;
        if (last && last.key === box.key && now - last.time < DOUBLE_CLICK_MS && box.kind !== "root") {
          lastClickRef.current = null;
          callbacksRef.current.onFocus({ ...current.request, model: box.model, id: box.recordId });
          return;
        }
        const record = current.result?.result.nodes.find((entry) => entry.id === box.recordId);
        if (!record) return;
        markSelected(box.key);
        callbacksRef.current.onSelect({ kind: "node", id: record.id, label: record.label, model: record.model, props: record.props });
      })
      .onBackgroundClick(() => {
        markSelected(null);
        callbacksRef.current.onSelect(null);
      });
    graph.renderer().setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.5));

    const outline = new THREE.LineSegments(
      new THREE.EdgesGeometry(new THREE.BoxGeometry(1, 1, 1)),
      new THREE.LineBasicMaterial({ color: SELECTED_COLOR })
    );
    outline.renderOrder = 30;
    outline.visible = false;
    graph.scene().add(outline);
    outlineRef.current = outline;

    // A camera moved by hand is the reader's own view: only a view still as it was framed is
    // framed again when the canvas changes size. The controls report a change while they are in
    // use (between "start" and "end") only when the pointer or wheel has moved the camera.
    const controls = graph.controls() as { addEventListener?: (type: string, listener: () => void) => void };
    let handling = false;
    controls.addEventListener?.("start", () => { handling = true; });
    controls.addEventListener?.("end", () => { handling = false; });
    controls.addEventListener?.("change", () => {
      if (handling) movedByHandRef.current = true;
    });

    let canvasWidth = element.clientWidth;
    let canvasHeight = element.clientHeight;
    let refitTimer: number | undefined;
    const resizeObserver = new ResizeObserver(() => {
      if (element.clientWidth === canvasWidth && element.clientHeight === canvasHeight) return;
      canvasWidth = element.clientWidth;
      canvasHeight = element.clientHeight;
      graph.width(canvasWidth).height(canvasHeight);
      // Framed again once the size has settled, clear of the toolbar as it is at the new width.
      // data-size says when that has been dealt with, whether or not the camera was moved.
      element.dataset.size = "settling";
      window.clearTimeout(refitTimer);
      refitTimer = window.setTimeout(() => {
        if (!movedByHandRef.current) fitRef.current(RESIZE_REFIT_MS);
        markSizeSettled(element);
      }, RESIZE_REFIT_DELAY_MS);
    });
    resizeObserver.observe(element);
    (element as HTMLElement & { __flightDeckFocus?: Graph }).__flightDeckFocus = graph;

    return () => {
      window.clearTimeout(refitTimer);
      resizeObserver.disconnect();
      delete (element as HTMLElement & { __flightDeckFocus?: Graph }).__flightDeckFocus;
      sceneRef.current?.dispose();
      sceneRef.current = null;
      outline.geometry.dispose();
      (outline.material as THREE.Material).dispose();
      outlineRef.current = null;
      graph._destructor();
      element.replaceChildren();
      graphRef.current = null;
    };
  }, []);

  // Marks one box as selected: an amber outline round it. Boxes hide the edges behind them.
  const markSelected = (key: string | null) => {
    const element = containerRef.current;
    const outline = outlineRef.current;
    const box = key ? layoutRef.current?.boxes.find((entry) => entry.key === key) : undefined;
    selectedKeyRef.current = box?.key ?? null;
    if (element) element.dataset.selectedNode = box?.recordId ?? "";
    if (!outline) return;
    outline.visible = Boolean(box);
    if (box) {
      outline.position.set(box.x, box.y, box.z);
      outline.scale.set(box.w + 2.4, box.h + 1.6, box.d + 2.4);
    }
  };

  const fit = (ms: number) => {
    const graph = graphRef.current;
    const element = containerRef.current;
    const bounds = layoutRef.current?.bounds;
    if (!graph || !element || !bounds) return;
    const width = element.clientWidth || 1;
    const height = element.clientHeight || 1;
    const toolbar = toolbarRef.current;
    // The summary line sits under the breadcrumb and can wrap below the toolbar's own bottom.
    const notes = notesRef.current;
    const toolbarBottom = Math.max(toolbar ? toolbar.offsetTop + toolbar.offsetHeight : 0, notes && notes.offsetHeight > 0 ? notes.offsetTop + notes.offsetHeight : 0);
    const camera = graph.camera() as THREE.PerspectiveCamera;
    const points: Point3[] = [];
    for (const x of [bounds.minX, bounds.maxX]) for (const z of [bounds.minZ, bounds.maxZ]) for (const y of [0, bounds.maxY]) points.push({ x, y, z });
    const placed = fitCamera(points, VIEW_DIRECTIONS[angleRef.current], camera.fov, width / height, {
      top: Math.min(0.35, (toolbarBottom + 12) / height),
      right: Math.min(0.2, 20 / width),
      // The legend wraps onto more lines in a narrow pane.
      bottom: Math.min(0.25, Math.max(44, (legendRef.current?.offsetHeight ?? 0) + 22) / height),
      left: Math.min(0.2, 20 / width)
    });
    if (placed) {
      movedByHandRef.current = false;
      graph.cameraPosition(placed.position, placed.target, ms);
      element.dataset.fitGeneration = String(Number(element.dataset.fitGeneration ?? 0) + 1);
    }
  };
  fitRef.current = fit;

  // Load (or reload) the tree.
  useEffect(() => {
    const graph = graphRef.current;
    const element = containerRef.current;
    if (!graph || !element) return;
    sceneRef.current?.dispose();
    sceneRef.current = null;
    if (!layout || !result) {
      graph.graphData({ nodes: [], links: [] });
      element.dataset.boxCount = "0";
      element.dataset.recordCount = "0";
      element.dataset.arrowCount = "0";
      markSelected(null);
      return;
    }
    const scene = focusScene(layout, graph.renderer().capabilities.getMaxAnisotropy());
    sceneRef.current = scene;
    graph.scene().add(scene.group);
    graph
      .nodeThreeObject((node) => scene.objectFor(node.box))
      .graphData({
        nodes: layout.boxes.map((box) => ({ id: box.key, box, x: box.x, y: box.y, z: box.z, fx: box.x, fy: box.y, fz: box.z })),
        links: []
      });
    element.dataset.boxCount = String(layout.boxes.length);
    element.dataset.recordCount = String(tree?.recordCount ?? 0);
    element.dataset.arrowCount = String(layout.arrows.length);
    element.dataset.focusRoot = schema ? `schema:${result.root.model}` : `${result.root.model}:${result.root.id}`;
    (element as HTMLElement & { __flightDeckFocusLayout?: FocusLayout }).__flightDeckFocusLayout = layout;
    markSelected(boxKeyForSelection(layout, selectionRef.current, selectedKeyRef.current));

    const frame = `${result.root.model}:${result.root.id}:${result.depth}:${result.incoming}`;
    if (framedRef.current !== frame) {
      framedRef.current = frame;
      fit(0);
    }
  }, [layout, result, tree]);

  // Follow selection changes made outside the scene, such as the root being selected on load.
  const selectionKey = selection ? `${selection.kind}:${selection.id}` : "";
  useEffect(() => {
    const layoutNow = layoutRef.current;
    if (!layoutNow) return;
    markSelected(boxKeyForSelection(layoutNow, selectionRef.current, selectedKeyRef.current));
  }, [selectionKey]);

  useEffect(() => { fit(600); }, [angle]);

  const request = focus.request;
  const rootNode = result?.result.nodes.find((node) => node.id === result.root.id);
  const rootLabel = schema
    // Said in full where the view names what it is on: this is the schema, not a record.
    ? `Schema focus: ${request.model}`
    : result && rootNode && result.root.id === request.id && result.root.model === request.model
      ? rootNode.label
      : `${request.model} ${request.id}`;
  const loading = focus.status === "loading";
  const busy = loading || refreshing;

  return (
    <section className="graph-shell graph-shell-3d focus-shell" aria-label={words.view} data-focus-subject={subject}>
      <nav className="focus-crumbs" aria-label="Focus path">
        <button type="button" className="focus-crumb" onClick={onClear} title={words.leaveTitle}>{words.leave}</button>
        {focus.trail.map((crumb) => (
          <span className="focus-crumb-step" key={`${crumb.request.model}:${crumb.request.id}`}>
            <ChevronRight size={14} aria-hidden="true" />
            <button type="button" className="focus-crumb" onClick={() => onFocus({ ...request, model: crumb.request.model, id: crumb.request.id })} title={`Back to ${crumb.label}`}>{crumb.label}</button>
          </span>
        ))}
        <span className="focus-crumb-step">
          <ChevronRight size={14} aria-hidden="true" />
          <span className="focus-crumb current" aria-current="location" title={schema ? `The model ${request.model} and the models it links to and from, from the schema` : `${request.model} ${request.id}`}>{rootLabel}</span>
        </span>
      </nav>
      <div className="graph-toolbar" ref={toolbarRef}>
        <div className="dimension-toggle" role="group" aria-label={`Links out from the focused ${words.one}`} title={words.depthTitle}>
          {Array.from({ length: FOCUS_MAX_DEPTH }, (_, i) => i + 1).map((depth) => (
            <button key={depth} type="button" className={request.depth === depth ? "active" : ""} aria-pressed={request.depth === depth} disabled={busy}
              onClick={() => onFocus({ ...request, depth })}>{depth}</button>
          ))}
        </div>
        <div className="dimension-toggle" role="group" aria-label="Link directions" title={words.directionTitle}>
          {([[false, "Out"], [true, "Out + in"]] as const).map(([incoming, label]) => (
            <button key={label} type="button" className={request.incoming === incoming ? "active" : ""} aria-pressed={request.incoming === incoming} disabled={busy}
              onClick={() => onFocus({ ...request, incoming })}>{label}</button>
          ))}
        </div>
        <div className="dimension-toggle" role="group" aria-label="Viewing angle">
          {([["3d", "3D"], ["top", "Top"]] as const).map(([value, label]) => (
            <button key={value} type="button" className={angle === value ? "active" : ""} aria-pressed={angle === value} onClick={() => setAngle(value)}>{label}</button>
          ))}
        </div>
        {onRefresh && <button type="button" className="icon-button" title="Fetch this focus again from the service" aria-label="Refresh focus" onClick={onRefresh} disabled={busy} aria-busy={busy}>
          <RefreshCw size={18} aria-hidden="true" className={busy ? "icon-spin" : undefined} />
        </button>}
        <button type="button" className="icon-button" title="Fit the tree to the view" aria-label="Fit" onClick={() => fit(600)} disabled={!layout}>
          <Maximize size={18} aria-hidden="true" />
        </button>
        <button type="button" className="focus-clear" onClick={onClear} title={words.clearTitle}>
          <X size={16} aria-hidden="true" />Clear focus
        </button>
        {onOpenDetails && <button type="button" className="icon-button" title="Open selection details" aria-label="Open selection details" aria-expanded={false} onClick={onOpenDetails}><PanelRightOpen size={18} aria-hidden="true" /></button>}
      </div>
      <div ref={containerRef} className="graph-canvas graph-canvas-3d" data-testid="focus-3d" />
      {result && (
        <div className="focus-notes" ref={notesRef}>
          <p className="focus-summary" role="status">
            {schema ? `Schema focus: ${result.root.model} · ` : ""}
            {tree?.recordCount ?? 0} {tree?.recordCount === 1 ? words.one : words.many}{schema ? " (not records)" : ""} within {result.depth} {result.depth === 1 ? "link" : "links"}
            {result.incoming ? ", links out and in" : ", links out"}
            {tree && tree.repeatCount > 0 ? ` · ${tree.repeatCount} shown again under another ${words.one}` : ""}
          </p>
          {result.truncated && (
            <p className="warning focus-truncated" role="alert">
              Incomplete: {result.partialReason ?? `the focus stopped at its cap of ${result.recordCap} records`}.
            </p>
          )}
          {tree?.clipped && <p className="warning" role="alert">Too many links to draw: some branches are left out. Show fewer links out, or focus on a {words.one} further down.</p>}
          {focus.status === "failed" && <p className="warning focus-stale" role="alert">Could not fetch this focus again: {focus.error}. Showing the last result.</p>}
        </div>
      )}
      <ul className="focus-legend" ref={legendRef} aria-label={schema ? "Model boxes and line arrows" : "Status colours and line arrows"}>
        {!schema && FOCUS_STATUSES.map((status) => (
          <li key={status.key}><span className="focus-swatch" style={{ background: status.color }} />{status.label}</li>
        ))}
        <li><span className="focus-swatch" style={{ background: FOCUS_NO_STATUS_COLOR }} />{schema ? "a model (models have no status)" : "no status"}</li>
        <li><span className="focus-swatch focus-swatch-model" />stripe: model</li>
        <li>
          <svg className="focus-arrow-key" viewBox="0 0 22 10" aria-hidden="true">
            <path d="M0 5H22" stroke={CONNECTOR_COLOR} strokeWidth="1.2" />
            <path d="M15 5L7 0.5V9.5Z" fill={ARROW_COLOR} />
          </svg>
          line arrow: the way a link points
        </li>
      </ul>
      <div className="graph-3d-hint" aria-hidden="true">Drag to orbit · scroll to zoom · right-drag to pan · double-click a {words.one} to focus on it</div>
      {loading && !result && (
        <div className="rendering-overlay" role="status" aria-live="polite">
          <span className="spinner" />
          <span>Fetching focus</span>
        </div>
      )}
      {focus.status === "failed" && !result && (
        <div className="empty-state focus-error" role="alert">
          <p>Could not focus on {request.model} {request.id}: {focus.error}</p>
          <button type="button" onClick={onClear}>Clear focus</button>
        </div>
      )}
    </section>
  );
}

/** What the status line says for the box under the pointer; a branch says which way its links point. */
function hoverLabel(box: FocusBox, subject: FocusSubject): string {
  if (box.kind !== "branch") return subject === "schema" ? `Schema model ${box.tag}` : `${box.tag}: ${box.title}`;
  return `${box.tag} (${box.direction === "in" ? "links in" : "links out"}): ${box.title}`;
}

/** The box to outline for an app selection: the one clicked when it is the same record, else its first drawing. */
function boxKeyForSelection(layout: FocusLayout, selection: GraphSelection | null, clickedKey: string | null): string | null {
  if (selection?.kind !== "node") return null;
  const clicked = clickedKey ? layout.boxes.find((box) => box.key === clickedKey) : undefined;
  if (clicked?.recordId === selection.id) return clicked.key;
  const drawn = layout.boxes.filter((box) => box.recordId === selection.id);
  return (drawn.find((box) => !box.repeat) ?? drawn[0])?.key ?? null;
}

/** Builds the meshes for a layout: one box per record or branch, and the connectors on the ground. */
function focusScene(layout: FocusLayout, anisotropy: number): { group: THREE.Group; objectFor: (box: FocusBox) => THREE.Object3D; dispose: () => void } {
  const disposables: { dispose: () => void }[] = [];
  const keep = <T extends { dispose: () => void }>(item: T): T => {
    disposables.push(item);
    return item;
  };
  const unit = keep(new THREE.BoxGeometry(1, 1, 1));
  const sides = new Map<string, THREE.MeshLambertMaterial>();
  const sideMaterial = (color: string, repeat: boolean) => {
    const key = `${color}:${repeat}`;
    let material = sides.get(key);
    if (!material) {
      material = keep(new THREE.MeshLambertMaterial({ color: new THREE.Color(color).multiplyScalar(0.62), transparent: repeat, opacity: repeat ? 0.5 : 1 }));
      sides.set(key, material);
    }
    return material;
  };

  const positions = new Float32Array(layout.lines.length * 6);
  layout.lines.forEach(([x1, z1, x2, z2], i) => positions.set([x1, 0.3, z1, x2, 0.3, z2], i * 6));
  const lineGeometry = keep(new THREE.BufferGeometry());
  lineGeometry.setAttribute("position", new THREE.BufferAttribute(positions, 3));
  const group = new THREE.Group();
  group.name = "focus-connectors";
  group.add(new THREE.LineSegments(lineGeometry, keep(new THREE.LineBasicMaterial({ color: CONNECTOR_COLOR, transparent: true, opacity: 0.85 }))));

  // Arrowheads: flat triangles on the ground just above the lines, all in one mesh.
  const heads = new Float32Array(layout.arrows.length * 9);
  layout.arrows.forEach(({ x, z, toward }, i) => {
    const tip = x + toward * ARROW_LENGTH / 2;
    const base = x - toward * ARROW_LENGTH / 2;
    heads.set([tip, 0.36, z, base, 0.36, z - ARROW_WIDTH / 2, base, 0.36, z + ARROW_WIDTH / 2], i * 9);
  });
  const headGeometry = keep(new THREE.BufferGeometry());
  headGeometry.setAttribute("position", new THREE.BufferAttribute(heads, 3));
  const headMesh = new THREE.Mesh(headGeometry, keep(new THREE.MeshBasicMaterial({ color: ARROW_COLOR, side: THREE.DoubleSide })));
  headMesh.name = "focus-arrows";
  group.add(headMesh);

  return {
    group,
    objectFor(box) {
      const texture = keep(new THREE.CanvasTexture(labelCanvas(box)));
      texture.colorSpace = THREE.SRGBColorSpace;
      texture.anisotropy = anisotropy;
      const top = keep(new THREE.MeshBasicMaterial({ map: texture, transparent: box.repeat, opacity: box.repeat ? 0.6 : 1 }));
      const side = sideMaterial(box.kind === "root" ? ROOT_FACE : box.color, box.repeat);
      // Box faces: +x, -x, +y (the top, which carries the label), -y, +z, -z.
      const mesh = new THREE.Mesh(unit, [side, side, top, side, side, side]);
      mesh.scale.set(box.w, box.h, box.d);
      return mesh;
    },
    dispose() {
      group.removeFromParent();
      for (const item of disposables) item.dispose();
    }
  };
}

function readableOn(fill: string): string {
  const color = new THREE.Color(fill);
  const luminance = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
  return luminance > 0.36 ? "#0a0d0e" : "#eef3f5";
}

/** Text on top of a box, drawn to a canvas: graph values are never parsed as HTML. */
function labelCanvas(box: FocusBox): HTMLCanvasElement {
  const canvas = document.createElement("canvas");
  canvas.width = box.w * LABEL_SCALE;
  canvas.height = box.d * LABEL_SCALE;
  const context = canvas.getContext("2d")!;
  const root = box.kind === "root";
  const fill = root ? ROOT_FACE : box.color;
  context.fillStyle = fill;
  context.fillRect(0, 0, canvas.width, canvas.height);
  let left = 16;
  if (root) {
    // The focused record keeps a dark grey face inside a frame of its status colour.
    context.strokeStyle = box.status ? box.color : "#9fb0b5";
    context.lineWidth = 14;
    context.strokeRect(7, 7, canvas.width - 14, canvas.height - 14);
    left = 28;
  } else if (box.kind === "record") {
    // Status fills the face; a stripe keeps the model's own colour in view.
    context.fillStyle = "#0a0d0e";
    context.fillRect(0, 0, 18, canvas.height);
    context.fillStyle = box.modelColor;
    context.fillRect(0, 0, 14, canvas.height);
    left = 30;
  }
  const ink = readableOn(fill);
  const size = root ? 40 : box.kind === "branch" ? 28 : 29;
  const lineHeight = size * 1.22;
  const width = canvas.width - left - 14;
  context.textBaseline = "middle";
  context.fillStyle = ink;
  const lines: { text: string; bold: boolean }[] = [{ text: `${box.repeat ? "↪ " : ""}${box.tag}`, bold: true }];
  const body = box.kind === "branch" && box.orderedBy ? `${box.title} · by ${box.orderedBy}` : box.title;
  const room = Math.max(1, Math.floor((canvas.height - 16) / lineHeight) - 1);
  context.font = `500 ${size}px system-ui, sans-serif`;
  for (const text of wrap(context, body, width, room)) lines.push({ text, bold: false });
  const top = (canvas.height - (lines.length - 1) * lineHeight) / 2;
  lines.forEach((line, i) => {
    context.font = `${line.bold ? 700 : 500} ${size}px system-ui, sans-serif`;
    context.fillText(line.bold ? clip(context, line.text, width) : line.text, left, top + i * lineHeight);
  });
  return canvas;
}

function clip(context: CanvasRenderingContext2D, text: string, width: number): string {
  if (context.measureText(text).width <= width) return text;
  let shown = text;
  while (shown.length > 1 && context.measureText(`${shown}…`).width > width) shown = shown.slice(0, -1);
  return `${shown.trimEnd()}…`;
}

function wrap(context: CanvasRenderingContext2D, text: string, width: number, maxLines: number): string[] {
  const lines: string[] = [];
  let line = "";
  const words = text.split(/\s+/).filter(Boolean);
  for (let i = 0; i < words.length; i += 1) {
    const trial = line ? `${line} ${words[i]}` : words[i];
    if (!line || context.measureText(trial).width <= width) {
      line = trial;
      continue;
    }
    if (lines.length === maxLines - 1) {
      // Out of room: the rest goes on this line, cut short.
      return [...lines, clip(context, `${line} ${words.slice(i).join(" ")}`, width)];
    }
    lines.push(line);
    line = words[i];
  }
  return line ? [...lines, clip(context, line, width)] : lines;
}

// Tooltip content is built from text nodes: graph values are never parsed as HTML.
function tooltip(box: FocusBox, subject: FocusSubject): HTMLElement {
  const element = document.createElement("div");
  element.className = "graph-3d-tooltip";
  const heading = document.createElement("strong");
  heading.textContent = box.tag;
  const body = document.createElement("span");
  const one = subject === "schema" ? "model" : "record";
  body.textContent = box.kind === "branch"
    ? `${box.title}, ${box.direction === "in" ? `pointing at this ${one}` : `this ${one} points at them`}${box.orderedBy ? `, ordered by ${box.orderedBy}` : ""}`
    : box.title;
  element.append(heading, body);
  if (box.statusText) {
    const status = document.createElement("span");
    status.textContent = `status: ${box.statusText}`;
    element.append(status);
  }
  if (box.repeat) {
    const repeat = document.createElement("span");
    repeat.textContent = "Also drawn elsewhere in this tree.";
    element.append(repeat);
  }
  return element;
}
