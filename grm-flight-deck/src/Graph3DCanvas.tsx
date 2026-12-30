// 3D view of the same render model the 2D canvas draws. Loaded lazily so the
// three.js bundle is only fetched when someone switches to 3D.

import { useEffect, useMemo, useRef, useState } from "react";
import ForceGraph3D, { type ForceGraph3DInstance } from "3d-force-graph";
import * as THREE from "three";
import { Maximize, PanelRightOpen, RefreshCw } from "lucide-react";

import { buildVisualContainerMap } from "./containerMap";
import { DimensionToggle, type RenderDimension } from "./DimensionToggle";
import { toGraph3DData, type Graph3DLink, type Graph3DNode, type Node3DGeometry } from "./graph3dModel";
import { buildBandBoxPlan, buildBoxPlan, hasWorkstreams, type BoxFloors, type BoxGrouping } from "./areaLens";
import { readBoxLens, writeBoxLens, type BoxLens } from "./boxLens";
import { buildBandView, type BandSettingsOverlay, type BandView } from "./orderedBands";
import { planModelBoxes, type ModelBoxPlan } from "./modelBoxes";
import { buildRenderModel } from "./renderModel";
import { coreOfCloud, declutterLabels, distanceToFrame, fitCamera, type LabelCandidate, type Point3 } from "./view3d";
import type { VisualProjectionContainerOverlay } from "./projectionOverlay";
import type { FlightDeckSnapshot, FlightDeckVisualProjection, GraphSelection, GraphView, SelectedGraphItem } from "./types";

interface Graph3DCanvasProps {
  snapshot: FlightDeckSnapshot | null;
  graphView: GraphView;
  onSelect: (item: SelectedGraphItem | null) => void;
  onHover: (label: string | null) => void;
  visualProjection: FlightDeckVisualProjection | null;
  visualLayoutMode?: string;
  visualContainers?: Record<string, VisualProjectionContainerOverlay>;
  /** Ordered-band settings, used when the layout mode is "bands". */
  visualBands?: BandSettingsOverlay;
  /** When set, the toolbar offers a button that reloads the snapshot from the service. */
  onRefresh?: () => void;
  refreshing?: boolean;
  onOpenDetails?: () => void;
  onDimensionChange: (dimension: RenderDimension) => void;
  /** The app's current selection, so it survives a rebuild and a switch from 2D. */
  selection?: GraphSelection | null;
  /** When set, double-clicking a record (or, in the Schema view, a model) opens the focus view on it. */
  onFocusRecord?: (model: string, id: string) => void;
  /**
   * Kept as it is, out of sight and not drawn, while the focus view stands in front of it: the
   * layout, the camera and the selected record are all there when the focus is cleared.
   */
  parked?: boolean;
}

type ForceNode = Graph3DNode & { x?: number; y?: number; z?: number; vx?: number; vy?: number; vz?: number; fx?: number; fy?: number; fz?: number };
/** arch: drawn as an arch over the boxes (ordered bands), with its own arrowhead. */
type ForceLink = Graph3DLink & { arch?: boolean };
type Graph = ForceGraph3DInstance<ForceNode, ForceLink>;
/** Where a camera move ends: where the camera stands and what it looks at. */
type CameraPlace = { position: Point3; target: Point3 };
/** A click on a record: where and when, and where it sent the camera. */
type RecordClick = { node: ForceNode; time: number; x: number; y: number; flight: CameraPlace };

const BACKGROUND = "#0a0d0e";
const SELECTED_EMISSIVE = new THREE.Color("#ffb000");
// A light tint only: the ring marks the selection, and the record keeps its own colour.
const SELECTED_EMISSIVE_INTENSITY = 0.3;
// The selection ring is at least this many CSS pixels across, and pulses gently.
const SELECTION_RING_MIN_PX = 34;
const SELECTION_RING_PULSE_MS = 1400;
// The ring's diameter as a fraction of its sprite: the rest is room for its glow.
const SELECTION_RING_FRACTION = 0.76;
// Same amber the 2D canvas uses for a selected edge.
const SELECTED_EDGE_COLOR = "#ffd166";
const SELECTED_EDGE_WIDTH = 1.1;
// Box labels and the floor legend keep a fixed size on screen, in CSS pixels.
const BOX_LABEL_PX = 22;
const FLOOR_LEGEND_PX = 20;
// Room kept at the left of a fit for the floor legend.
const FLOOR_LEGEND_ROOM_PX = 120;
// The box plan is seen from above and in front, a little to the right.
const PLAN_VIEW_DIRECTION: Point3 = { x: 0.18, y: 0.62, z: 1 };
// Clicking a record brings the camera no closer than where that record is this many CSS pixels
// in radius on screen, so records in front stay small enough to leave the context in view.
const FLY_TO_NODE_PX = 16;
// Free layout: weak pull towards the middle so records without links stay near the rest.
const FREE_GRAVITY = 0.02;
// Link hit radius as a fraction of camera distance: roughly 5 screen pixels at any zoom.
const LINK_PICK_RATIO = 0.0045;
// Two clicks within this long, and this many CSS pixels of each other, are a double-click on the
// record the first one landed on, and open the focus view on it.
const DOUBLE_CLICK_MS = 450;
const DOUBLE_CLICK_PX = 6;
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
  visualBands,
  onRefresh,
  refreshing = false,
  onOpenDetails,
  onDimensionChange,
  selection = null,
  onFocusRecord,
  parked = false
}: Graph3DCanvasProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const graphRef = useRef<Graph | null>(null);
  const materialsRef = useRef(new Map<string, THREE.MeshLambertMaterial>());
  // Halo, outline, and shared link materials: disposed with the scene or on reload.
  const extraMaterialsRef = useRef(new Map<string, THREE.Material>());
  const selectedRef = useRef<string | null>(null);
  // The selected record itself, so the selection ring can follow it as the layout moves.
  const selectedNodeRef = useRef<ForceNode | null>(null);
  const selectedLinkRef = useRef<string | null>(null);
  const callbacksRef = useRef({ onSelect, onHover, onFocusRecord });
  callbacksRef.current = { onSelect, onHover, onFocusRecord };
  // The click just made, when it landed on a record, and the one before it: the two halves of
  // a double-click.
  const lastClickRef = useRef<RecordClick | null>(null);
  const earlierClickRef = useRef<RecordClick | null>(null);
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  // Set by the scene effect: marks a record or link as selected without reporting it back.
  const selectionApiRef = useRef<{ selectNode: (node: ForceNode | null) => void; selectLink: (id: string | null) => void } | null>(null);
  const [rendering, setRendering] = useState(false);
  const [layout3d, setLayout3d] = useState<Layout3D>(readLayout3D);
  const [boxLens, setBoxLens] = useState<BoxLens>(readBoxLens);
  const updateBoxLens = (change: Partial<BoxLens>) => {
    const next = { ...boxLens, ...change };
    setBoxLens(next);
    writeBoxLens(next);
  };
  const boxGroupRef = useRef<THREE.Group | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  const boxGeometriesRef = useRef<{ fill: THREE.BufferGeometry; edges: THREE.BufferGeometry } | null>(null);
  const defaultForcesRef = useRef<DefaultForces | null>(null);
  // Arch links (ordered bands): their materials, by link id, so selection can recolour them.
  const archesRef = useRef<ArchSet | null>(null);

  // Ordered bands: the same cut-down snapshot the 2D lanes draw, one box per band.
  const bandView = useMemo(() => snapshot && graphView === "data" && visualLayoutMode === "bands"
    ? buildBandView(snapshot, visualBands, visualContainers ?? {})
    : null, [snapshot, graphView, visualLayoutMode, visualBands, visualContainers]);

  const data = useMemo(() => {
    if (!snapshot) return null;
    if (bandView) return toGraph3DData(buildRenderModel(bandView.snapshot, "data", visualProjection, bandView.containerMap));
    const containerMap = graphView === "data" && visualLayoutMode === "container-map"
      ? buildVisualContainerMap(snapshot, visualContainers ?? {})
      : null;
    return toGraph3DData(buildRenderModel(snapshot, graphView, visualProjection, containerMap));
  }, [snapshot, bandView, graphView, visualProjection, visualLayoutMode, visualContainers]);

  // Data view: one box per model or workstream, optionally in storeys. Schema view: the
  // model plan, from the snapshot, seeds the cards.
  const workstreamsAvailable = useMemo(() => data !== null && hasWorkstreams(data), [data]);
  const boxPlan = useMemo((): ModelBoxPlan | null => {
    if (!data || graphView !== "data" || layout3d !== "model-boxes") return null;
    if (bandView) return buildBandBoxPlan(data, bandView, boxLens.floors);
    return buildBoxPlan(data, workstreamsAvailable ? boxLens.grouping : "model", boxLens.floors);
  }, [data, bandView, graphView, layout3d, boxLens, workstreamsAvailable]);
  const schemaSeeds = useMemo(() => {
    if (!snapshot || graphView !== "schema") return null;
    const plan = planModelBoxes(
      snapshot.nodes.map((node) => ({ id: node.id, model: node.model, color: "" })),
      snapshot.edges.map((edge) => ({ source: edge.from, target: edge.to }))
    );
    // The plan lies on the ground; the schema view faces it from above.
    return new Map(plan.boxes.map((box, i) => [`schema-node:${box.key}`, {
      x: box.center.x * SCHEMA_SEED_SCALE,
      y: -box.center.z * SCHEMA_SEED_SCALE,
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
      // Records that can be dragged are moved again by the force layout for a few seconds after
      // any press on one, well after the first layout settled: say when they are moving.
      .onEngineTick(() => {
        if (element.dataset.simulation !== "running") element.dataset.simulation = "running";
      })
      .onEngineStop(() => { element.dataset.simulation = "resting"; })
      .onNodeHover((node) => {
        element.style.cursor = node ? "pointer" : "";
        callbacksRef.current.onHover(node ? `${node.render.model}: ${node.render.label}` : null);
      })
      .onLinkHover((link) => {
        element.style.cursor = link?.render ? "pointer" : "";
        callbacksRef.current.onHover(link?.render ? `${link.render.model}: ${link.render.label}` : null);
      })
      .onNodeClick((node, event) => {
        if (focusOnSecondClick(event)) return;
        setSelectedLink(null);
        setSelected(node);
        callbacksRef.current.onSelect({
          kind: "node",
          id: entityIdOfNode(node),
          label: node.render.label,
          model: node.render.model,
          props: node.render.props
        });
        const flight = flyTo(graph, node, element);
        noteClick({ node, time: performance.now(), x: event.clientX, y: event.clientY, flight });
      })
      .onLinkClick((link, event) => {
        if (focusOnSecondClick(event)) return;
        noteClick(null);
        if (!link.render) return;
        setSelected(null);
        setSelectedLink(link.id);
        callbacksRef.current.onSelect({
          kind: "edge",
          id: entityIdOfLink(link)!,
          label: link.render.label,
          model: link.render.model,
          props: link.render.props
        });
      })
      .onBackgroundClick((event) => {
        if (focusOnSecondClick(event)) return;
        noteClick(null);
        setSelected(null);
        setSelectedLink(null);
        callbacksRef.current.onSelect(null);
      });

    // The first click of a double-click selects the record and starts flying the camera to it,
    // so by the second click the record has usually moved from under the pointer. The second
    // click is therefore known by where and when it lands, not by what it lands on: it opens
    // the focus view on the record the first click selected, and selects nothing else.
    const noteClick = (click: RecordClick | null) => {
      earlierClickRef.current = lastClickRef.current;
      lastClickRef.current = click;
    };
    const near = (event: MouseEvent, click: RecordClick) => Math.hypot(event.clientX - click.x, event.clientY - click.y) <= DOUBLE_CLICK_PX;
    const focusOnClicked = (click: RecordClick) => {
      lastClickRef.current = null;
      earlierClickRef.current = null;
      // Pressing the pointer stops a camera flight where it is, which would leave the scene
      // turned part of the way. Finish the first click's flight at once, so the view the focus
      // returns to is at rest on the record.
      graph.cameraPosition(click.flight.position, click.flight.target, 0);
      callbacksRef.current.onFocusRecord?.(click.node.render.model, entityIdOfNode(click.node));
    };
    const focusOnSecondClick = (event: MouseEvent): boolean => {
      const first = lastClickRef.current;
      if (!first || !callbacksRef.current.onFocusRecord) return false;
      if (performance.now() - first.time >= DOUBLE_CLICK_MS || !near(event, first)) return false;
      focusOnClicked(first);
      return true;
    };
    // The browser has the last word on what a double-click is: a second click that came too
    // late to be taken for one above (a long system double-click time, or a page busy drawing)
    // was handled as a click of its own, on whatever was under it by then. Put the selection
    // back on the record the first click chose, and focus on that.
    const onDoubleClick = (event: MouseEvent) => {
      const first = earlierClickRef.current;
      if (!first || !callbacksRef.current.onFocusRecord || !near(event, first)) return;
      setSelectedLink(null);
      setSelected(first.node);
      callbacksRef.current.onSelect({ kind: "node", id: entityIdOfNode(first.node), label: first.node.render.label, model: first.node.render.model, props: first.node.render.props });
      focusOnClicked(first);
    };
    element.addEventListener("dblclick", onDoubleClick);

    const setSelected = (node: ForceNode | null) => {
      const id = node?.id ?? null;
      selectedRef.current = id;
      selectedNodeRef.current = node;
      element.dataset.selectedNode = id ?? "";
      for (const [nodeId, material] of materials) {
        material.emissive.copy(nodeId === id ? SELECTED_EMISSIVE : BLACK);
        material.emissiveIntensity = nodeId === id ? SELECTED_EMISSIVE_INTENSITY : 0;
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
        .linkDirectionalArrowLength((link) => link.arch ? 0 : isSelectedLink(link) ? Math.max(link.arrowLength, 4) : link.arrowLength)
        .linkDirectionalArrowColor((link) => isSelectedLink(link) ? SELECTED_EDGE_COLOR : link.color);
    };
    const setSelectedLink = (id: string | null) => {
      if (selectedLinkRef.current === id) return;
      selectedLinkRef.current = id;
      element.dataset.selectedLink = id ?? "";
      styleLinks();
      archesRef.current?.highlight(id);
    };
    styleLinks();
    selectionApiRef.current = { selectNode: setSelected, selectLink: setSelectedLink };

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
    element.dataset.simulation = "resting";
    (element as HTMLElement & { __flightDeck3d?: Graph }).__flightDeck3d = graph;

    // Selection ring: an amber ring around the selected record, drawn over everything so it
    // stays findable in a dense scene, never smaller than SELECTION_RING_MIN_PX on screen.
    const ring = selectionRing();
    graph.scene().add(ring);
    (element as HTMLElement & { __flightDeck3dSelectionRing?: THREE.Sprite }).__flightDeck3dSelectionRing = ring;
    const depthOf = new THREE.Vector3();
    let ringFrame = requestAnimationFrame(function followSelection(time: number) {
      ringFrame = requestAnimationFrame(followSelection);
      const node = selectedNodeRef.current;
      const height = element.clientHeight;
      if (!node || !Number.isFinite(node.x) || height === 0) {
        ring.visible = false;
        return;
      }
      const camera = graph.camera() as THREE.PerspectiveCamera;
      ring.position.set(node.x!, node.y!, node.z!);
      depthOf.copy(ring.position).applyMatrix4(camera.matrixWorldInverse);
      const depth = Math.max(-depthOf.z, 1e-3);
      const worldPerPx = (2 * depth * Math.tan(THREE.MathUtils.degToRad(camera.fov) / 2)) / height;
      const pulse = 1 + 0.08 * Math.sin((time / SELECTION_RING_PULSE_MS) * Math.PI * 2);
      // Just outside the record, or the minimum on-screen size, whichever is bigger.
      const ringDiameter = Math.max(node.radius * 2.2, SELECTION_RING_MIN_PX * worldPerPx);
      ring.scale.setScalar((ringDiameter / SELECTION_RING_FRACTION) * pulse);
      ring.visible = true;
    });

    return () => {
      selectionApiRef.current = null;
      cancelAnimationFrame(ringFrame);
      graph.scene().remove(ring);
      (ring.material.map as THREE.Texture | null)?.dispose();
      ring.material.dispose();
      delete (element as HTMLElement & { __flightDeck3dSelectionRing?: THREE.Sprite }).__flightDeck3dSelectionRing;
      resizeObserver.disconnect();
      element.removeEventListener("pointermove", updateLinkPicking);
      element.removeEventListener("dblclick", onDoubleClick);
      delete (element as HTMLElement & { __flightDeck3d?: Graph }).__flightDeck3d;
      graph._destructor();
      disposeMaterials([...materials.values(), ...extraMaterials.values()]);
      materials.clear();
      extraMaterials.clear();
      for (const geometry of Object.values(geometries)) geometry.dispose();
      boxGeometries.fill.dispose();
      boxGeometries.edges.dispose();
      boxGroupRef.current = null;
      archesRef.current?.dispose();
      archesRef.current = null;
      element.replaceChildren();
      graphRef.current = null;
    };
  }, []);

  // A parked scene stops drawing and simulating, so it costs nothing behind the focus view and
  // is exactly where it was left on return.
  const wasParkedRef = useRef(false);
  useEffect(() => {
    const graph = graphRef.current;
    if (!graph || parked === wasParkedRef.current) return;
    wasParkedRef.current = parked;
    if (parked) graph.pauseAnimation();
    else graph.resumeAnimation();
  }, [parked]);

  // Load (or reload) the graph data; fit once the layout settles.
  useEffect(() => {
    const graph = graphRef.current;
    const element = containerRef.current;
    if (!graph || !element) return;
    disposeMaterials([...materialsRef.current.values(), ...extraMaterialsRef.current.values()]);
    materialsRef.current.clear();
    extraMaterialsRef.current.clear();
    // Carry the app's selection into the rebuilt scene. Node materials and link styles are built
    // from these refs, so setting them before the new data arrives is enough.
    const seeds = boxPlan?.seeds ?? schemaSeeds;
    const pins = boxPlan?.pins;
    const nodes: ForceNode[] = data ? data.nodes.map((node) => {
      const pin = pins?.get(node.id);
      return pin ? { ...node, ...pin, fx: pin.x, fy: pin.y, fz: pin.z } : { ...node, ...seeds?.get(node.id) };
    }) : [];
    const drawArches = Boolean(boxPlan?.pins && bandView);
    const links: ForceLink[] = data ? data.links.map((link) => drawArches && !link.membership && link.render
      ? { ...link, arch: true, arrowLength: 0, particles: 0 }
      : { ...link }) : [];
    const { node: selectedNode, linkId: selectedLinkId } = findSelection(selectionRef.current, nodes, links);
    selectedRef.current = selectedNode?.id ?? null;
    selectedNodeRef.current = selectedNode;
    element.dataset.selectedNode = selectedNode?.id ?? "";
    selectedLinkRef.current = selectedLinkId;
    element.dataset.selectedLink = selectedLinkId ?? "";
    if (boxGroupRef.current) {
      graph.scene().remove(boxGroupRef.current);
      boxGroupRef.current = null;
    }
    applyLayoutForces(graph, boxPlan, defaultForcesRef.current, graphView === "data");
    // Ordered bands draw links as arches over the boxes; everything else keeps the default lines.
    archesRef.current?.dispose();
    archesRef.current = drawArches && boxPlan && bandView ? archSet(boxPlan, bandView, selectedLinkId) : null;
    const arches = archesRef.current;
    graph
      // Banded records hold their place in band order; dragging would pull them out of their box.
      .enableNodeDrag(!pins)
      .linkThreeObjectExtend(false)
      .linkThreeObject(((link: ForceLink) => arches?.objectFor(link) ?? null) as unknown as (link: ForceLink) => THREE.Object3D)
      .linkPositionUpdate((object, ends, link) => arches?.update(object, ends, link as ForceLink) ?? false);
    element.dataset.boxCount = String(boxPlan?.boxes.length ?? 0);
    (element as HTMLElement & { __flightDeck3dBoxes?: ModelBoxPlan | null }).__flightDeck3dBoxes = boxPlan;
    if (!data) {
      graph.graphData({ nodes: [], links: [] });
      element.dataset.nodeCount = "0";
      element.dataset.linkCount = "0";
      markLayoutSettled(element);
      return;
    }
    let stopLabels = () => {};
    if (boxPlan && boxGeometriesRef.current) {
      const boxes = boxObjects(boxPlan, boxGeometriesRef.current, extraMaterialsRef.current);
      boxGroupRef.current = boxes.group;
      graph.scene().add(boxes.group);
      stopLabels = declutterLoop(graph, element, boxes.labels);
    }
    setRendering(true);
    element.dataset.layout = "settling";
    let fitted = false;
    graph.onEngineStop(() => {
      element.dataset.simulation = "resting";
      if (fitted) return;
      fitted = true;
      fitView(graph, boxPlan, 600, element, toolbarRef.current);
      setRendering(false);
      markLayoutSettled(element);
    });
    (graph.d3Force("link") as unknown as { distance?: (distance: number) => unknown } | undefined)?.distance?.(data.linkDistance);
    graph.graphData({ nodes, links });
    element.dataset.nodeCount = String(data.nodes.length);
    element.dataset.linkCount = String(data.links.filter((link) => !link.membership).length);
    return stopLabels;
  }, [data, boxPlan, bandView, schemaSeeds, graphView]);

  // Follow selection changes made outside the scene, such as clearing it from the panel.
  const selectionKey = selection ? `${selection.kind}:${selection.id}` : "";
  useEffect(() => {
    const graph = graphRef.current;
    const api = selectionApiRef.current;
    if (!graph || !api) return;
    const { nodes, links } = graph.graphData();
    const wanted = selectionRef.current;
    // A click selects in the scene first; keep that record when it stands for the same entity
    // (an open container region and its anchor share one).
    const current = selectedNodeRef.current;
    if (wanted?.kind === "node" && current && entityIdOfNode(current) === wanted.id) return;
    const currentLink = links.find((link) => link.id === selectedLinkRef.current);
    if (wanted?.kind === "edge" && currentLink && entityIdOfLink(currentLink) === wanted.id) return;
    const { node, linkId } = findSelection(wanted, nodes, links);
    if ((node?.id ?? null) !== selectedRef.current) api.selectNode(node);
    if (linkId !== selectedLinkRef.current) api.selectLink(linkId);
  }, [selectionKey]);

  return (
    <section className="graph-shell graph-shell-3d" aria-label="Graph visualisation">
      <div className="graph-toolbar" ref={toolbarRef}>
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
        {graphView === "data" && layout3d === "model-boxes" && (
          <>
            {bandView ? (
              <span className="container-map-summary" role="status" title="Set under Design, Ordered Bands">
                {bandView.plan.bands.length} {bandView.plan.bands.length === 1 ? "band" : "bands"} by {bandView.settings.field}
              </span>
            ) : (
            <select className="graph-3d-select" aria-label="Group boxes by" title="What each box holds"
              value={workstreamsAvailable ? boxLens.grouping : "model"} onChange={(event) => updateBoxLens({ grouping: event.target.value as BoxGrouping })}>
              <option value="model">By model</option>
              <option value="workstream" disabled={!workstreamsAvailable}>By workstream</option>
            </select>
            )}
            <select className="graph-3d-select" aria-label="Floors" title="Stack each box into storeys"
              value={boxLens.floors} onChange={(event) => updateBoxLens({ floors: event.target.value as BoxFloors })}>
              <option value="none">No floors</option>
              <option value="status">Floors: status</option>
              <option value="severity">Floors: risk</option>
            </select>
          </>
        )}
        {onRefresh && <button type="button" className="icon-button" title="Reload the snapshot from the service" aria-label="Refresh snapshot" onClick={onRefresh} disabled={refreshing} aria-busy={refreshing}>
          <RefreshCw size={18} aria-hidden="true" className={refreshing ? "icon-spin" : undefined} />
        </button>}
        <button type="button" className="icon-button" title="Fit graph to view" aria-label="Fit" onClick={() => {
          if (graphRef.current && containerRef.current) fitView(graphRef.current, boxPlan, 600, containerRef.current, toolbarRef.current);
        }} disabled={!snapshot}>
          <Maximize size={18} aria-hidden="true" />
        </button>
        {onOpenDetails && <button type="button" className="icon-button" title="Open selection details" aria-label="Open selection details" aria-expanded={false} onClick={onOpenDetails}><PanelRightOpen size={18} aria-hidden="true" /></button>}
      </div>
      <div ref={containerRef} className="graph-canvas graph-canvas-3d" data-testid="graph-3d" />
      <div className="graph-3d-hint" aria-hidden="true">Drag to orbit · scroll to zoom · right-drag to pan{onFocusRecord ? ` · double-click a ${graphView === "schema" ? "model" : "record"} to focus on it` : ""}</div>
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

/** The workspace entity a drawn record stands for: a container region reports its anchor. */
function entityIdOfNode(node: Graph3DNode): string {
  return node.render.anchorId ?? node.render.id;
}

function entityIdOfLink(link: Graph3DLink): string | null {
  return link.render ? link.render.sourceEntityId ?? link.render.id : null;
}

/** Finds the drawn record or link for an app selection, if it is in this scene. */
function findSelection(selection: GraphSelection | null, nodes: ForceNode[], links: ForceLink[]): { node: ForceNode | null; linkId: string | null } {
  if (selection?.kind === "node") {
    const node = nodes.find((entry) => entry.id === selection.id) ?? nodes.find((entry) => entityIdOfNode(entry) === selection.id) ?? null;
    return { node, linkId: null };
  }
  if (selection?.kind === "edge") {
    return { node: null, linkId: links.find((entry) => entityIdOfLink(entry) === selection.id)?.id ?? null };
  }
  return { node: null, linkId: null };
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
    material.emissiveIntensity = SELECTED_EMISSIVE_INTENSITY;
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

// Text drawn to a canvas texture: no HTML parsing, and it stays readable at any angle. A label
// drawn on top ignores depth, so records in front of it never hide it.
function labelSprite(text: string, extraMaterials: Map<string, THREE.Material>, key: string, height = 4.2, onTop = false): THREE.Sprite {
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
  const material = new THREE.SpriteMaterial({ map: texture, depthWrite: false, depthTest: !onTop, transparent: true });
  extraMaterials.set(`label:${key}`, material);
  const sprite = new THREE.Sprite(material);
  // After links, which three-forcegraph draws at render order 10.
  if (onTop) sprite.renderOrder = 20;
  sprite.scale.set((canvas.width / canvas.height) * height, height, 1);
  sprite.userData.aspect = canvas.width / canvas.height;
  return sprite;
}

// An amber ring with a soft glow, on a transparent canvas texture.
function selectionRing(): THREE.Sprite {
  const size = 256;
  const canvas = document.createElement("canvas");
  canvas.width = size;
  canvas.height = size;
  const context = canvas.getContext("2d")!;
  const radius = (size * SELECTION_RING_FRACTION) / 2;
  context.fillStyle = "rgba(255, 176, 0, 0.1)";
  context.beginPath();
  context.arc(size / 2, size / 2, radius, 0, Math.PI * 2);
  context.fill();
  context.shadowColor = "rgba(255, 176, 0, 0.9)";
  context.shadowBlur = 22;
  context.strokeStyle = "#ffb000";
  context.lineWidth = size * 0.05;
  context.stroke();
  context.shadowBlur = 0;
  context.strokeStyle = "rgba(255, 240, 200, 0.85)";
  context.lineWidth = size * 0.012;
  context.stroke();
  const texture = new THREE.CanvasTexture(canvas);
  texture.colorSpace = THREE.SRGBColorSpace;
  const sprite = new THREE.Sprite(new THREE.SpriteMaterial({ map: texture, depthTest: false, depthWrite: false, transparent: true }));
  // Over the box labels (20) and links (10).
  sprite.renderOrder = 30;
  sprite.visible = false;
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
  let nodes: ForceNode[] = [];
  const force = (alpha: number) => {
    for (const node of nodes) {
      // The node's storey when the plan has floors, otherwise its whole box.
      const box = plan.cellOf.get(node.id);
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

interface ArchSet {
  objectFor(link: ForceLink): THREE.Object3D | null;
  update(object: THREE.Object3D, ends: { start: Point3; end: Point3 }, link: ForceLink): boolean;
  highlight(id: string | null): void;
  dispose(): void;
}

// Height of the lowest arch above the tallest box, and the rise per band an arch spans: longer
// arches run higher, so shorter ones nest beneath them instead of crossing.
const ARCH_CLEARANCE = 10;
const ARCH_STEP = 4;
const ARCH_MAX_LEVEL = 14;

/**
 * Links drawn as arches of straight segments: up from the source, across above the boxes, and
 * down onto the target with an arrowhead, the 3D counterpart of the 2D elbow connectors.
 */
function archSet(plan: ModelBoxPlan, view: BandView, selectedId: string | null): ArchSet {
  const base = Math.max(0, ...plan.boxes.map((box) => box.center.y + box.size.y / 2)) + ARCH_CLEARANCE;
  const bandIndex = new Map(view.plan.bands.map((band, i) => [band.key, i]));
  const cone = new THREE.ConeGeometry(1.5, 4.5, 8);
  cone.rotateX(Math.PI);
  const parts = new Map<string, { line: THREE.LineBasicMaterial; head: THREE.MeshBasicMaterial; color: string; geometry: THREE.BufferGeometry }>();
  const nodeId = (end: unknown) => typeof end === "object" && end !== null ? (end as ForceNode).id : String(end);
  const paint = (id: string, selected: boolean) => {
    const part = parts.get(id);
    if (!part) return;
    const color = selected ? SELECTED_EDGE_COLOR : part.color;
    part.line.color.set(color);
    part.head.color.set(color);
    part.line.opacity = selected ? 1 : 0.75;
  };
  let highlighted: string | null = selectedId;
  return {
    objectFor(link) {
      if (!link.arch) return null;
      const a = bandIndex.get(plan.boxOf.get(nodeId(link.source)) ?? "");
      const b = bandIndex.get(plan.boxOf.get(nodeId(link.target)) ?? "");
      const level = a === undefined || b === undefined ? 0 : Math.min(ARCH_MAX_LEVEL, Math.abs(a - b));
      const geometry = new THREE.BufferGeometry();
      geometry.setAttribute("position", new THREE.BufferAttribute(new Float32Array(12), 3));
      const line = new THREE.LineBasicMaterial({ color: link.color, transparent: true, opacity: 0.75 });
      const head = new THREE.MeshBasicMaterial({ color: link.color });
      parts.set(link.id, { line, head, color: link.color, geometry });
      const group = new THREE.Group();
      group.add(new THREE.Line(geometry, line));
      group.add(new THREE.Mesh(cone, head));
      group.userData.archHeight = base + level * ARCH_STEP;
      if (link.id === highlighted) paint(link.id, true);
      return group;
    },
    update(object, { start, end }, link) {
      const height = object.userData.archHeight as number | undefined;
      if (height === undefined) return false;
      const [line, head] = object.children as [THREE.Line, THREE.Mesh];
      const target = typeof link.target === "object" ? link.target as unknown as ForceNode : null;
      const landing = end.y + (target?.radius ?? 3) + 1;
      const points = line.geometry.getAttribute("position") as THREE.BufferAttribute;
      points.setXYZ(0, start.x, start.y, start.z);
      points.setXYZ(1, start.x, height, start.z);
      points.setXYZ(2, end.x, height, end.z);
      points.setXYZ(3, end.x, landing + 3, end.z);
      points.needsUpdate = true;
      line.geometry.computeBoundingSphere();
      head.position.set(end.x, landing + 2.25, end.z);
      return true;
    },
    highlight(id) {
      if (highlighted) paint(highlighted, false);
      highlighted = id;
      if (id) paint(id, true);
    },
    dispose() {
      for (const part of parts.values()) {
        part.line.dispose();
        part.head.dispose();
        part.geometry.dispose();
      }
      parts.clear();
      cone.dispose();
    }
  };
}

function applyLayoutForces(graph: Graph, plan: ModelBoxPlan | null, defaults: DefaultForces | null, gravity: boolean) {
  const d3Force = graph.d3Force.bind(graph) as unknown as ForceSetter;
  const charge = d3Force("charge") as { distanceMax?: (distance: number) => unknown } | undefined;
  const link = d3Force("link") as { strength?: (strength: unknown) => unknown } | undefined;
  const defaultStrength = typeof defaults?.linkStrength === "function" ? defaults.linkStrength as LinkStrength : null;
  if (plan) {
    // Boxes hold their place; recentring the cloud would drag records against the walls,
    // and long-range repulsion from other boxes would pin them to the far side.
    d3Force("center", null);
    d3Force("gravity", null);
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
    // Unbounded repulsion pushes records with no links ever further out; a weak pull keeps
    // them at the edge of the cloud.
    d3Force("gravity", gravity ? gravityForce(FREE_GRAVITY) : null);
  }
}

function gravityForce(strength: number) {
  let nodes: ForceNode[] = [];
  const force = (alpha: number) => {
    for (const node of nodes) {
      node.vx = (node.vx ?? 0) - (node.x ?? 0) * strength * alpha;
      node.vy = (node.vy ?? 0) - (node.y ?? 0) * strength * alpha;
      node.vz = (node.vz ?? 0) - (node.z ?? 0) * strength * alpha;
    }
  };
  force.initialize = (initial: ForceNode[]) => { nodes = initial; };
  return force;
}

// Frames what matters as tightly as the view allows, clear of the toolbar. The box plan is
// seen from above and in front, with room for its labels and floor legend. The free layout
// keeps the current viewing angle and frames the body of the cloud, so a few far-off records
// do not shrink everything else to a speck.
function fitView(graph: Graph, plan: ModelBoxPlan | null, ms: number, element: HTMLElement, toolbar: HTMLElement | null) {
  const width = element.clientWidth || 1;
  const height = element.clientHeight || 1;
  const camera = graph.camera() as THREE.PerspectiveCamera;
  const toolbarBottom = toolbar ? toolbar.offsetTop + toolbar.offsetHeight : 0;
  const margins = {
    top: Math.min(0.35, (toolbarBottom + 8 + (plan ? BOX_LABEL_PX + 4 : 0)) / height),
    right: Math.min(0.2, 16 / width),
    bottom: Math.min(0.2, 16 / height),
    left: Math.min(0.3, (plan?.floors ? FLOOR_LEGEND_ROOM_PX : 16) / width)
  };
  let points: Point3[];
  let direction: Point3;
  if (plan && plan.boxes.length > 0) {
    points = plan.boxes.flatMap((box) => cubeCorners(box.center, box.size));
    direction = PLAN_VIEW_DIRECTION;
  } else {
    const positions = graph.graphData().nodes
      .filter((node) => Number.isFinite(node.x) && Number.isFinite(node.y) && Number.isFinite(node.z))
      .map((node) => ({ x: node.x!, y: node.y!, z: node.z! }));
    if (positions.length === 0) return;
    points = coreOfCloud(positions);
    // Never closer than a small cube around the middle, so one or two records are not filled to the edges.
    const middle = points.reduce((sum, p) => ({ x: sum.x + p.x / points.length, y: sum.y + p.y / points.length, z: sum.z + p.z / points.length }), { x: 0, y: 0, z: 0 });
    points.push(...cubeCorners(middle, { x: 60, y: 60, z: 60 }));
    const target = (graph.controls() as { target?: THREE.Vector3 }).target ?? new THREE.Vector3();
    direction = camera.position.clone().sub(target);
  }
  const fit = fitCamera(points, direction, camera.fov, width / height, margins);
  if (fit) graph.cameraPosition(fit.position, fit.target, ms);
}

function cubeCorners(center: Point3, size: Point3): Point3[] {
  const corners: Point3[] = [];
  for (const dx of [-0.5, 0.5]) for (const dy of [-0.5, 0.5]) for (const dz of [-0.5, 0.5]) {
    corners.push({ x: center.x + dx * size.x, y: center.y + dy * size.y, z: center.z + dz * size.z });
  }
  return corners;
}

interface BoxLabel {
  key: string;
  sprite: THREE.Sprite;
  // Bigger boxes win when labels would overlap; the floor legend always wins.
  priority: number;
  // Sprite height on screen, in CSS pixels.
  px: number;
}

// Each frame the camera has moved: size labels to a fixed screen height, then show only those
// that do not overlap a bigger box's label. Returns a function that stops the loop.
function declutterLoop(graph: Graph, element: HTMLElement, labels: BoxLabel[]): () => void {
  const host = element as HTMLElement & { __flightDeck3dLabelRects?: LabelCandidate[] };
  const last = new Float64Array(18);
  const projected = new THREE.Vector3();
  let frame = 0;
  const tick = () => {
    frame = requestAnimationFrame(tick);
    const camera = graph.camera() as THREE.PerspectiveCamera;
    const width = element.clientWidth;
    const height = element.clientHeight;
    if (width === 0 || height === 0) return;
    camera.updateMatrixWorld();
    const current = [...camera.matrixWorld.elements, width, height];
    if (current.every((value, i) => value === last[i])) return;
    last.set(current);

    const tanHalf = Math.tan(THREE.MathUtils.degToRad(camera.fov) / 2);
    const candidates: LabelCandidate[] = [];
    for (const label of labels) {
      projected.copy(label.sprite.position).applyMatrix4(camera.matrixWorldInverse);
      const depth = -projected.z;
      if (depth <= 0) continue;
      const worldPerPx = (2 * depth * tanHalf) / height;
      const aspect = (label.sprite.userData.aspect as number | undefined) ?? 4;
      label.sprite.scale.set(label.px * aspect * worldPerPx, label.px * worldPerPx, 1);
      projected.copy(label.sprite.position).project(camera);
      const x = ((projected.x + 1) / 2) * width;
      const y = ((1 - projected.y) / 2) * height;
      // The sprite's centre is the point of it that sits on its anchor, measured from its
      // bottom-left corner; screen y runs downwards.
      const w = label.px * aspect;
      candidates.push({
        key: label.key,
        priority: label.priority,
        left: x - label.sprite.center.x * w,
        top: y - (1 - label.sprite.center.y) * label.px,
        width: w,
        height: label.px
      });
    }
    const shown = declutterLabels(candidates, { width, height });
    for (const label of labels) label.sprite.visible = shown.has(label.key);
    element.dataset.boxLabels = `${shown.size}/${labels.length}`;
    host.__flightDeck3dLabelRects = candidates.filter((candidate) => shown.has(candidate.key));
  };
  frame = requestAnimationFrame(tick);
  return () => {
    cancelAnimationFrame(frame);
    delete element.dataset.boxLabels;
    delete host.__flightDeck3dLabelRects;
  };
}

// Translucent box, outline, and label per group: the same boxing the schema cards use. With
// floors, each storey is its own tinted box, and a legend names the storeys at the left.
// Labels are returned separately: the declutter loop sizes and shows them.
function boxObjects(
  plan: ModelBoxPlan,
  geometries: { fill: THREE.BufferGeometry; edges: THREE.BufferGeometry },
  extraMaterials: Map<string, THREE.Material>
): { group: THREE.Group; labels: BoxLabel[] } {
  const labels: BoxLabel[] = [];
  const group = new THREE.Group();
  group.name = "model-boxes";
  const floorColors = new Map((plan.floors?.keys ?? []).map((key, i) => [key, plan.floors!.colors[i]]));
  const addCell = (cell: { center: { x: number; y: number; z: number }; size: { x: number; y: number; z: number } }, fillColor: string, edgeColor: string, edgeOpacity: number) => {
    const fill = new THREE.Mesh(
      geometries.fill,
      sharedMaterial(extraMaterials, `box-fill:${fillColor}`, () => new THREE.MeshBasicMaterial({ color: fillColor, transparent: true, opacity: 0.045, depthWrite: false }))
    );
    const outline = new THREE.LineSegments(
      geometries.edges,
      sharedMaterial(extraMaterials, `box-edge:${edgeColor}:${edgeOpacity}`, () => new THREE.LineBasicMaterial({ color: edgeColor, transparent: true, opacity: edgeOpacity }))
    );
    for (const object of [fill, outline]) {
      object.position.set(cell.center.x, cell.center.y, cell.center.z);
      object.scale.set(cell.size.x, cell.size.y, cell.size.z);
      group.add(object);
    }
  };
  for (const box of plan.boxes) {
    if (box.floors.length > 0) {
      // Storeys are tinted by floor; the box colour stays on the outline.
      for (const floor of box.floors) addCell(floor, floorColors.get(floor.key) ?? box.color, box.color, 0.4);
    } else {
      addCell(box, box.color, box.color, 0.55);
    }
    // Sits on the top front edge of its box.
    const label = labelSprite(`${box.label} · ${box.count}`, extraMaterials, `box:${box.key}`, undefined, true);
    label.center.set(0.5, -0.15);
    label.position.set(box.center.x, box.center.y + box.size.y / 2, box.center.z + box.size.z / 2);
    group.add(label);
    labels.push({ key: `box:${box.key}`, sprite: label, priority: box.count, px: BOX_LABEL_PX });
  }
  if (plan.floors && plan.boxes.length > 0) {
    // The legend hangs off the front-left edge of the leftmost box, level with each storey.
    const leftmost = plan.boxes.reduce((best, box) => box.center.x - box.size.x / 2 < best.center.x - best.size.x / 2 ? box : best);
    const left = leftmost.center.x - leftmost.size.x / 2;
    const front = leftmost.center.z + leftmost.size.z / 2;
    plan.floors.labels.forEach((text, i) => {
      const key = `floor:${plan.floors!.keys[i]}`;
      const legend = labelSprite(text, extraMaterials, key, undefined, true);
      legend.center.set(1.08, 0.5);
      legend.position.set(left, (i + 0.5) * plan.floorHeight, front);
      group.add(legend);
      labels.push({ key, sprite: legend, priority: Number.MAX_SAFE_INTEGER - i, px: FLOOR_LEGEND_PX });
    });
  }
  return { group, labels };
}

// Centres the clicked record and frames it with its direct neighbours, keeping the current
// viewing angle so the scene does not swing round. Never closer than where the record is
// FLY_TO_NODE_PX in radius, and never further back than the camera already is: a click
// focuses, it does not zoom out. Already closer than that, it only re-centres.
function flyTo(graph: Graph, node: ForceNode, element: HTMLElement): CameraPlace {
  const target = { x: node.x ?? 0, y: node.y ?? 0, z: node.z ?? 0 };
  const camera = graph.camera() as THREE.PerspectiveCamera;
  const pivot = (graph.controls() as { target?: THREE.Vector3 }).target ?? new THREE.Vector3();
  const offset = camera.position.clone().sub(pivot);
  const direction = offset.lengthSq() > 1e-6 ? offset : new THREE.Vector3(0, 0.4, 1);
  const endpointId = (end: unknown) => typeof end === "object" && end !== null ? (end as ForceNode).id : end as string;
  const { nodes, links } = graph.graphData();
  const neighbourIds = new Set<string>();
  for (const link of links) {
    const source = endpointId(link.source);
    const linkTarget = endpointId(link.target);
    if (source === node.id) neighbourIds.add(linkTarget);
    else if (linkTarget === node.id) neighbourIds.add(source);
  }
  const points: Point3[] = [target];
  for (const other of nodes) {
    if (neighbourIds.has(other.id) && Number.isFinite(other.x)) points.push({ x: other.x!, y: other.y!, z: other.z! });
  }
  const aspect = (element.clientWidth || 1) / (element.clientHeight || 1);
  const needed = distanceToFrame(points, target, direction, camera.fov, aspect, 0.75);
  const tanHalf = Math.tan(THREE.MathUtils.degToRad(camera.fov) / 2);
  const minimum = (node.radius * (element.clientHeight || 1)) / 2 / (tanHalf * FLY_TO_NODE_PX);
  const distance = Math.min(Math.max(needed, minimum), offset.length());
  const back = direction.clone().normalize();
  const position = { x: target.x + back.x * distance, y: target.y + back.y * distance, z: target.z + back.z * distance };
  graph.cameraPosition(
    position,
    target,
    900
  );
  return { position, target };
}

// Says on the canvas element that the layout has stopped moving and the fit has started, and
// counts how many times it has: browser tests wait on these instead of guessing a delay.
function markLayoutSettled(element: HTMLElement) {
  element.dataset.layout = "settled";
  element.dataset.layoutGeneration = String(Number(element.dataset.layoutGeneration ?? 0) + 1);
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
