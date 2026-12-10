// 3D view of the same render model the 2D canvas draws. Loaded lazily so the
// three.js bundle is only fetched when someone switches to 3D.

import { useEffect, useMemo, useRef, useState } from "react";
import ForceGraph3D, { type ForceGraph3DInstance } from "3d-force-graph";
import * as THREE from "three";
import { Maximize, PanelRightOpen } from "lucide-react";

import { buildVisualContainerMap } from "./containerMap";
import { DimensionToggle, type RenderDimension } from "./DimensionToggle";
import { toGraph3DData, type Graph3DLink, type Graph3DNode, type Node3DGeometry } from "./graph3dModel";
import { planModelBoxes, type ModelBoxPlan } from "./modelBoxes";
import { buildRenderModel } from "./renderModel";
import type { VisualProjectionContainerOverlay } from "./projectionOverlay";
import type { FlightDeckSnapshot, FlightDeckVisualProjection, GraphView, SelectedGraphItem } from "./types";

interface Graph3DCanvasProps {
  snapshot: FlightDeckSnapshot | null;
  graphView: GraphView;
  onSelect: (item: SelectedGraphItem | null) => void;
  onHover: (label: string | null) => void;
  visualProjection: FlightDeckVisualProjection | null;
  visualLayoutMode?: string;
  visualContainers?: Record<string, VisualProjectionContainerOverlay>;
  onOpenDetails?: () => void;
  onDimensionChange: (dimension: RenderDimension) => void;
}

type ForceNode = Graph3DNode & { x?: number; y?: number; z?: number; vx?: number; vy?: number; vz?: number };
type ForceLink = Graph3DLink;
type Graph = ForceGraph3DInstance<ForceNode, ForceLink>;

const BACKGROUND = "#0a0d0e";
const SELECTED_EMISSIVE = new THREE.Color("#ffb000");
// Same amber the 2D canvas uses for a selected edge.
const SELECTED_EDGE_COLOR = "#ffd166";
const SELECTED_EDGE_WIDTH = 1.1;
const FIT_PADDING = 60;
// Link hit radius as a fraction of camera distance: roughly 5 screen pixels at any zoom.
const LINK_PICK_RATIO = 0.0045;
// Schema nodes start from the data floor plan, shrunk to schema link lengths.
const SCHEMA_SEED_SCALE = 0.35;

export type Layout3D = "model-boxes" | "free";
export const LAYOUT_3D_STORAGE_KEY = "grm-flight-deck.layout-3d.v1";

function readLayout3D(): Layout3D {
  try {
    return window.localStorage.getItem(LAYOUT_3D_STORAGE_KEY) === "free" ? "free" : "model-boxes";
  } catch {
    return "model-boxes";
  }
}

function writeLayout3D(layout: Layout3D) {
  try {
    window.localStorage.setItem(LAYOUT_3D_STORAGE_KEY, layout);
  } catch {
    // Storage can be unavailable (private mode); the choice then lasts for this page only.
  }
}

export default function Graph3DCanvas({
  snapshot,
  graphView,
  onSelect,
  onHover,
  visualProjection,
  visualLayoutMode,
  visualContainers,
  onOpenDetails,
  onDimensionChange
}: Graph3DCanvasProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const graphRef = useRef<Graph | null>(null);
  const materialsRef = useRef(new Map<string, THREE.MeshLambertMaterial>());
  // Halo, outline, and shared link materials: disposed with the scene or on reload.
  const extraMaterialsRef = useRef(new Map<string, THREE.Material>());
  const selectedRef = useRef<string | null>(null);
  const selectedLinkRef = useRef<string | null>(null);
  const callbacksRef = useRef({ onSelect, onHover });
  callbacksRef.current = { onSelect, onHover };
  const [rendering, setRendering] = useState(false);
  const [layout3d, setLayout3d] = useState<Layout3D>(readLayout3D);
  const boxGroupRef = useRef<THREE.Group | null>(null);
  const boxGeometriesRef = useRef<{ fill: THREE.BufferGeometry; edges: THREE.BufferGeometry } | null>(null);
  const defaultForcesRef = useRef<DefaultForces | null>(null);

  const data = useMemo(() => {
    if (!snapshot) return null;
    const containerMap = graphView === "data" && visualLayoutMode === "container-map"
      ? buildVisualContainerMap(snapshot, visualContainers ?? {})
      : null;
    return toGraph3DData(buildRenderModel(snapshot, graphView, visualProjection, containerMap));
  }, [snapshot, graphView, visualProjection, visualLayoutMode, visualContainers]);

  // Data view: one box per model. Schema view: the same plan, from the snapshot, seeds the cards.
  const boxPlan = useMemo((): ModelBoxPlan | null => {
    if (!data || graphView !== "data" || layout3d !== "model-boxes") return null;
    return planModelBoxes(
      data.nodes.map((node) => ({ id: node.id, model: node.render.model, color: node.render.color })),
      data.links.filter((link) => !link.membership).map((link) => ({ source: link.source, target: link.target }))
    );
  }, [data, graphView, layout3d]);
  const schemaSeeds = useMemo(() => {
    if (!snapshot || graphView !== "schema") return null;
    const plan = planModelBoxes(
      snapshot.nodes.map((node) => ({ id: node.id, model: node.model, color: "" })),
      snapshot.edges.map((edge) => ({ source: edge.from, target: edge.to }))
    );
    return new Map(plan.boxes.map((box, i) => [`schema-node:${box.key}`, {
      x: box.center.x * SCHEMA_SEED_SCALE,
      y: box.center.y * SCHEMA_SEED_SCALE,
      // A little depth so the live simulation can still use all three dimensions.
      z: ((i * 37) % 7 - 3) * 8
    }]));
  }, [snapshot, graphView]);

  // Create the WebGL scene once per mount.
  useEffect(() => {
    const element = containerRef.current;
    if (!element) return;
    const geometries = unitGeometries();
    const materials = materialsRef.current;
    const extraMaterials = extraMaterialsRef.current;
    const graph = new ForceGraph3D(element, {
      controlType: "orbit",
      // Pixel readback is only needed by browser tests; it costs a buffer copy every frame.
      rendererConfig: { antialias: true, preserveDrawingBuffer: navigator.webdriver }
    }) as unknown as Graph;
    graphRef.current = graph;
    defaultForcesRef.current = {
      center: graph.d3Force("center"),
      linkStrength: (graph.d3Force("link") as unknown as { strength?: () => unknown } | undefined)?.strength?.()
    };
    const boxGeometries = { fill: new THREE.BoxGeometry(1, 1, 1), edges: new THREE.EdgesGeometry(new THREE.BoxGeometry(1, 1, 1)) };
    boxGeometriesRef.current = boxGeometries;

    graph
      .backgroundColor(BACKGROUND)
      .showNavInfo(false)
      .width(element.clientWidth)
      .height(element.clientHeight)
      .nodeId("id")
      .nodeLabel((node) => tooltip(`${node.render.model}`, node.render.label))
      .nodeThreeObject((node) => nodeObject(node, geometries, materials, extraMaterials, selectedRef.current))
      .linkLabel((link) => link.render ? tooltip(link.render.model, link.render.label) : "")
      .linkCurvature((link) => link.curvature)
      .linkOpacity(0.5)
      .linkDirectionalArrowRelPos(1)
      .linkDirectionalParticles((link) => link.particles)
      .linkDirectionalParticleWidth(1.2)
      .linkDirectionalParticleColor((link) => link.color)
      .linkDirectionalParticleSpeed(0.006)
      .warmupTicks(40)
      .cooldownTime(4000)
      .onNodeHover((node) => {
        element.style.cursor = node ? "pointer" : "";
        callbacksRef.current.onHover(node ? `${node.render.model}: ${node.render.label}` : null);
      })
      .onLinkHover((link) => {
        element.style.cursor = link?.render ? "pointer" : "";
        callbacksRef.current.onHover(link?.render ? `${link.render.model}: ${link.render.label}` : null);
      })
      .onNodeClick((node) => {
        setSelectedLink(null);
        setSelected(node.id);
        callbacksRef.current.onSelect({
          kind: "node",
          id: node.render.anchorId ?? node.render.id,
          label: node.render.label,
          model: node.render.model,
          props: node.render.props
        });
        flyTo(graph, node);
      })
      .onLinkClick((link) => {
        if (!link.render) return;
        setSelected(null);
        setSelectedLink(link.id);
        callbacksRef.current.onSelect({
          kind: "edge",
          id: link.render.sourceEntityId ?? link.render.id,
          label: link.render.label,
          model: link.render.model,
          props: link.render.props
        });
      })
      .onBackgroundClick(() => {
        setSelected(null);
        setSelectedLink(null);
        callbacksRef.current.onSelect(null);
      });

    const setSelected = (id: string | null) => {
      selectedRef.current = id;
      for (const [nodeId, material] of materials) {
        material.emissive.copy(nodeId === id ? SELECTED_EMISSIVE : BLACK);
        material.emissiveIntensity = nodeId === id ? 0.55 : 0;
      }
    };

    // Link styling reads the selected link, so re-applying the accessors restyles it like 2D:
    // amber, opaque, drawn as a tube with an arrowhead even when it is normally a thin line.
    const isSelectedLink = (link: ForceLink) => link.id === selectedLinkRef.current;
    const styleLinks = () => {
      graph
        .linkColor((link) => isSelectedLink(link) ? SELECTED_EDGE_COLOR : link.color)
        .linkWidth((link) => isSelectedLink(link) ? Math.max(SELECTED_EDGE_WIDTH, link.width) : link.width)
        .linkMaterial((link) => {
          if (isSelectedLink(link)) {
            return sharedMaterial(extraMaterials, "link:selected", () => new THREE.MeshLambertMaterial({ color: SELECTED_EDGE_COLOR, emissive: SELECTED_EDGE_COLOR, emissiveIntensity: 0.35, transparent: true, opacity: 0.96 }));
          }
          return link.width === 0 ? null : sharedMaterial(extraMaterials, `link:${link.color}:${link.opacity}`, () => new THREE.MeshLambertMaterial({ color: link.color, transparent: true, opacity: link.opacity }));
        })
        .linkDirectionalArrowLength((link) => isSelectedLink(link) ? Math.max(link.arrowLength, 4) : link.arrowLength)
        .linkDirectionalArrowColor((link) => isSelectedLink(link) ? SELECTED_EDGE_COLOR : link.color);
    };
    const setSelectedLink = (id: string | null) => {
      if (selectedLinkRef.current === id) return;
      selectedLinkRef.current = id;
      element.dataset.selectedLink = id ?? "";
      styleLinks();
    };
    styleLinks();

    // Retina screens render 4x the pixels at full ratio; 1.5x keeps edges crisp for much less fill.
    graph.renderer().setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.5));

    // Hover detection raycasts every object on each pointer move. Pause it while the camera is
    // actually moving (a drag), and resume on release, so clicks still select.
    const controls = graph.controls() as { addEventListener?: (type: string, listener: () => void) => void };
    let orbiting = false;
    let dragging = false;
    // Thin lines are hard to hit; widen the pick radius in proportion to zoom. Picking runs on
    // pointer moves, so refresh the radius there (camera tweens do not fire control events).
    const updateLinkPicking = () => {
      const camera = graph.camera();
      const target = (graph.controls() as { target?: THREE.Vector3 }).target;
      const distance = target ? camera.position.distanceTo(target) : camera.position.length();
      graph.linkHoverPrecision(Math.max(0.5, distance * LINK_PICK_RATIO));
    };
    element.addEventListener("pointermove", updateLinkPicking, { passive: true });
    controls.addEventListener?.("change", () => {
      if (!orbiting && dragging) {
        orbiting = true;
        graph.enablePointerInteraction(false);
      }
    });
    controls.addEventListener?.("start", () => { dragging = true; });
    controls.addEventListener?.("end", () => {
      dragging = false;
      if (orbiting) {
        orbiting = false;
        graph.enablePointerInteraction(true);
      }
    });

    const resizeObserver = new ResizeObserver(() => {
      graph.width(element.clientWidth).height(element.clientHeight);
    });
    resizeObserver.observe(element);
    (element as HTMLElement & { __flightDeck3d?: Graph }).__flightDeck3d = graph;

    return () => {
      resizeObserver.disconnect();
      element.removeEventListener("pointermove", updateLinkPicking);
      delete (element as HTMLElement & { __flightDeck3d?: Graph }).__flightDeck3d;
      graph._destructor();
      disposeMaterials([...materials.values(), ...extraMaterials.values()]);
      materials.clear();
      extraMaterials.clear();
      for (const geometry of Object.values(geometries)) geometry.dispose();
      boxGeometries.fill.dispose();
      boxGeometries.edges.dispose();
      boxGroupRef.current = null;
      element.replaceChildren();
      graphRef.current = null;
    };
  }, []);

  // Load (or reload) the graph data; fit once the layout settles.
  useEffect(() => {
    const graph = graphRef.current;
    const element = containerRef.current;
    if (!graph || !element) return;
    disposeMaterials([...materialsRef.current.values(), ...extraMaterialsRef.current.values()]);
    materialsRef.current.clear();
    extraMaterialsRef.current.clear();
    selectedRef.current = null;
    // New link objects are built from the accessors, so resetting the ref is enough.
    selectedLinkRef.current = null;
    element.dataset.selectedLink = "";
    if (boxGroupRef.current) {
      graph.scene().remove(boxGroupRef.current);
      boxGroupRef.current = null;
    }
    applyBoxForces(graph, boxPlan, defaultForcesRef.current);
    element.dataset.boxCount = String(boxPlan?.boxes.length ?? 0);
    (element as HTMLElement & { __flightDeck3dBoxes?: ModelBoxPlan | null }).__flightDeck3dBoxes = boxPlan;
    if (!data) {
      graph.graphData({ nodes: [], links: [] });
      element.dataset.nodeCount = "0";
      element.dataset.linkCount = "0";
      return;
    }
    if (boxPlan && boxGeometriesRef.current) {
      boxGroupRef.current = boxObjects(boxPlan, boxGeometriesRef.current, extraMaterialsRef.current);
      graph.scene().add(boxGroupRef.current);
    }
    setRendering(true);
    let fitted = false;
    graph.onEngineStop(() => {
      if (fitted) return;
      fitted = true;
      graph.zoomToFit(600, FIT_PADDING);
      setRendering(false);
    });
    (graph.d3Force("link") as unknown as { distance?: (distance: number) => unknown } | undefined)?.distance?.(data.linkDistance);
    const seeds = boxPlan?.seeds ?? schemaSeeds;
    graph.graphData({
      nodes: data.nodes.map((node) => ({ ...node, ...seeds?.get(node.id) })),
      links: data.links.map((link) => ({ ...link }))
    });
    element.dataset.nodeCount = String(data.nodes.length);
    element.dataset.linkCount = String(data.links.filter((link) => !link.membership).length);
  }, [data, boxPlan, schemaSeeds]);

  return (
    <section className="graph-shell graph-shell-3d" aria-label="Graph visualisation">
      <div className="graph-toolbar">
        <DimensionToggle value="3d" onChange={onDimensionChange} />
        {graphView === "data" && (
          <div className="dimension-toggle" role="group" aria-label="3D layout">
            {([["model-boxes", "Boxes", "One box per model, laid out like the schema"], ["free", "Free", "Free-floating force layout"]] as const).map(([value, label, title]) => (
              <button key={value} type="button" title={title} className={layout3d === value ? "active" : ""} aria-pressed={layout3d === value} onClick={() => {
                setLayout3d(value);
                writeLayout3D(value);
              }}>{label}</button>
            ))}
          </div>
        )}
        <button type="button" className="icon-button" title="Fit graph to view" aria-label="Fit" onClick={() => graphRef.current?.zoomToFit(600, FIT_PADDING)} disabled={!snapshot}>
          <Maximize size={18} aria-hidden="true" />
        </button>
        {onOpenDetails && <button type="button" className="icon-button" title="Open selection details" aria-label="Open selection details" aria-expanded={false} onClick={onOpenDetails}><PanelRightOpen size={18} aria-hidden="true" /></button>}
      </div>
      <div ref={containerRef} className="graph-canvas graph-canvas-3d" data-testid="graph-3d" />
      <div className="graph-3d-hint" aria-hidden="true">Drag to orbit · scroll to zoom · right-drag to pan</div>
      {!snapshot && <div className="empty-state">Load a bounded workspace snapshot.</div>}
      {snapshot && data && data.nodes.length === 0 && <div className="empty-state">No graph items match the current filter.</div>}
      {rendering && (
        <div className="rendering-overlay" role="status" aria-live="polite">
          <span className="spinner" />
          <span>Rendering graph</span>
        </div>
      )}
    </section>
  );
}

const BLACK = new THREE.Color("#000000");

function unitGeometries(): Record<Node3DGeometry, THREE.BufferGeometry> {
  return {
    sphere: new THREE.SphereGeometry(1, 20, 14),
    box: new THREE.BoxGeometry(1.7, 1.1, 1.1),
    "hex-prism": new THREE.CylinderGeometry(1, 1, 1, 6).rotateX(Math.PI / 2),
    octahedron: new THREE.OctahedronGeometry(1.2)
  };
}

function nodeObject(
  node: Graph3DNode,
  geometries: Record<Node3DGeometry, THREE.BufferGeometry>,
  materials: Map<string, THREE.MeshLambertMaterial>,
  extraMaterials: Map<string, THREE.Material>,
  selectedId: string | null
): THREE.Object3D {
  const material = new THREE.MeshLambertMaterial({
    color: node.render.color,
    transparent: node.translucent,
    opacity: node.translucent ? 0.16 : 1,
    depthWrite: !node.translucent
  });
  if (node.id === selectedId) {
    material.emissive.copy(SELECTED_EMISSIVE);
    material.emissiveIntensity = 0.55;
  }
  materials.set(node.id, material);
  const mesh = new THREE.Mesh(geometries[node.geometry], material);
  mesh.scale.setScalar(node.radius);
  if (!node.halo && !node.translucent && !node.label) {
    return mesh;
  }
  const group = new THREE.Group();
  group.add(mesh);
  if (node.translucent) {
    const outline = new THREE.Mesh(
      geometries.sphere,
      sharedMaterial(extraMaterials, `outline:${node.render.color}`, () => new THREE.MeshBasicMaterial({ color: node.render.color, wireframe: true, transparent: true, opacity: 0.22 }))
    );
    outline.scale.setScalar(node.radius);
    group.add(outline);
  }
  if (node.halo) {
    const halo = new THREE.Mesh(
      geometries.sphere,
      sharedMaterial(extraMaterials, `halo:${node.halo.color}:${node.halo.opacity}`, () => new THREE.MeshBasicMaterial({ color: node.halo!.color, transparent: true, opacity: node.halo!.opacity, side: THREE.BackSide, depthWrite: false }))
    );
    halo.scale.setScalar(node.radius * 1.45);
    group.add(halo);
  }
  if (node.label) {
    const label = labelSprite(node.label, extraMaterials, node.id);
    label.position.set(0, node.radius + 5, 0);
    group.add(label);
  }
  return group;
}

// Text drawn to a canvas texture: no HTML parsing, and it stays readable at any angle.
function labelSprite(text: string, extraMaterials: Map<string, THREE.Material>, key: string, height = 4.2): THREE.Sprite {
  const fontSize = 40;
  const canvas = document.createElement("canvas");
  const context = canvas.getContext("2d")!;
  const font = `600 ${fontSize}px system-ui, sans-serif`;
  context.font = font;
  const shown = text.length > 48 ? `${text.slice(0, 45)}...` : text;
  canvas.width = Math.ceil(context.measureText(shown).width) + 24;
  canvas.height = fontSize + 20;
  context.font = font;
  context.fillStyle = "rgba(10, 13, 14, 0.78)";
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.fillStyle = "#dce8ea";
  context.textBaseline = "middle";
  context.fillText(shown, 12, canvas.height / 2);
  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  const material = new THREE.SpriteMaterial({ map: texture, depthWrite: false, transparent: true });
  extraMaterials.set(`label:${key}`, material);
  const sprite = new THREE.Sprite(material);
  sprite.scale.set((canvas.width / canvas.height) * height, height, 1);
  return sprite;
}

function disposeMaterials(materials: THREE.Material[]) {
  for (const material of materials) {
    (material as THREE.Material & { map?: THREE.Texture | null }).map?.dispose();
    material.dispose();
  }
}

function sharedMaterial(cache: Map<string, THREE.Material>, key: string, create: () => THREE.Material): THREE.Material {
  let material = cache.get(key);
  if (!material) {
    material = create();
    cache.set(key, material);
  }
  return material;
}

// Keeps each record inside its model's box: a gentle pull to the centre, then any step that
// would cross a wall is shortened to stop at it. Registered after the built-in forces, so
// it has the last word on velocity each tick.
function modelBoxForce(plan: ModelBoxPlan) {
  const boxes = new Map(plan.boxes.map((box) => [box.key, box]));
  let nodes: ForceNode[] = [];
  const force = (alpha: number) => {
    for (const node of nodes) {
      const box = boxes.get(plan.boxOf.get(node.id) ?? "");
      if (!box) continue;
      for (const axis of ["x", "y", "z"] as const) {
        const velocity = `v${axis}` as const;
        const position = node[axis] ?? box.center[axis];
        let step = (node[velocity] ?? 0) + (box.center[axis] - position) * 0.03 * alpha;
        const half = Math.max(0, box.size[axis] / 2 - node.radius - 2);
        const next = position + step;
        if (next < box.center[axis] - half) step = box.center[axis] - half - position;
        else if (next > box.center[axis] + half) step = box.center[axis] + half - position;
        node[velocity] = step;
      }
    }
  };
  force.initialize = (initial: ForceNode[]) => { nodes = initial; };
  return force;
}

type ForceSetter = (name: string, force?: unknown) => unknown;
type LinkStrength = (link: { source: { id: string }; target: { id: string } }, index: number, links: unknown[]) => number;
interface DefaultForces {
  center: unknown;
  linkStrength: unknown;
}

function applyBoxForces(graph: Graph, plan: ModelBoxPlan | null, defaults: DefaultForces | null) {
  const d3Force = graph.d3Force.bind(graph) as unknown as ForceSetter;
  const charge = d3Force("charge") as { distanceMax?: (distance: number) => unknown } | undefined;
  const link = d3Force("link") as { strength?: (strength: unknown) => unknown } | undefined;
  const defaultStrength = typeof defaults?.linkStrength === "function" ? defaults.linkStrength as LinkStrength : null;
  if (plan) {
    // Boxes hold their place; recentring the cloud would drag records against the walls,
    // and long-range repulsion from other boxes would pin them to the far side.
    d3Force("center", null);
    charge?.distanceMax?.(70);
    // Links between models would otherwise press records flat against the facing wall.
    if (defaultStrength) {
      link?.strength?.((edge: Parameters<LinkStrength>[0], index: number, links: unknown[]) => {
        const base = defaultStrength(edge, index, links);
        return plan.boxOf.get(edge.source.id) === plan.boxOf.get(edge.target.id) ? base : base * 0.06;
      });
    }
    d3Force("modelBox", modelBoxForce(plan));
  } else {
    d3Force("modelBox", null);
    charge?.distanceMax?.(Infinity);
    if (defaultStrength) link?.strength?.(defaultStrength);
    if (defaults?.center) d3Force("center", defaults.center);
  }
}

// Translucent box, outline, and label per model: the same boxing the schema cards use.
function boxObjects(
  plan: ModelBoxPlan,
  geometries: { fill: THREE.BufferGeometry; edges: THREE.BufferGeometry },
  extraMaterials: Map<string, THREE.Material>
): THREE.Group {
  const group = new THREE.Group();
  group.name = "model-boxes";
  for (const box of plan.boxes) {
    const fill = new THREE.Mesh(
      geometries.fill,
      sharedMaterial(extraMaterials, `box-fill:${box.color}`, () => new THREE.MeshBasicMaterial({ color: box.color, transparent: true, opacity: 0.045, depthWrite: false }))
    );
    const outline = new THREE.LineSegments(
      geometries.edges,
      sharedMaterial(extraMaterials, `box-edge:${box.color}`, () => new THREE.LineBasicMaterial({ color: box.color, transparent: true, opacity: 0.55 }))
    );
    for (const object of [fill, outline]) {
      object.position.set(box.center.x, box.center.y, box.center.z);
      object.scale.set(box.size.x, box.size.y, box.size.z);
      group.add(object);
    }
    const labelHeight = Math.min(26, Math.max(10, box.size.x / 7));
    const label = labelSprite(`${box.label} · ${box.count}`, extraMaterials, `box:${box.key}`, labelHeight);
    label.position.set(box.center.x, box.center.y + box.size.y / 2 + labelHeight * 0.75, box.center.z + box.size.z / 2);
    group.add(label);
  }
  return group;
}

function flyTo(graph: Graph, node: ForceNode) {
  const { x = 0, y = 0, z = 0 } = node;
  const distance = 70 + node.radius * 4;
  const length = Math.hypot(x, y, z) || 1;
  const ratio = 1 + distance / length;
  graph.cameraPosition({ x: x * ratio, y: y * ratio, z: z * ratio }, { x, y, z }, 900);
}

// Tooltip content is built from text nodes: graph values are never parsed as HTML.
function tooltip(heading: string, body: string): HTMLElement {
  const element = document.createElement("div");
  element.className = "graph-3d-tooltip";
  const title = document.createElement("strong");
  title.textContent = heading;
  const text = document.createElement("span");
  text.textContent = body;
  element.append(title, text);
  return element;
}
