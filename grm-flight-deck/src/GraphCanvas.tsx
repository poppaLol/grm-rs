import { useEffect, useMemo, useRef, useState } from "react";
import cytoscape, { Core, ElementDefinition } from "cytoscape";
import { Maximize, PanelRightOpen, RefreshCw, RotateCcw } from "lucide-react";

import { buildRenderModel, orderedGroups, type RenderModel } from "./renderModel";
import { DimensionToggle, type RenderDimension } from "./DimensionToggle";
import { buildVisualContainerMap, type VisualContainerMap } from "./containerMap";
import { isLayoutName, LAYOUT_LABELS, layoutDecision, modelBlockLayout, type LayoutName } from "./cheapLayout";
import { readBoxLens, writeBoxLens } from "./boxLens";
import { BAND_COLORS, bandOfRenderNode, buildBandView, CARD_HEIGHT, CARD_WIDTH, dragBoundsOfRenderNode, layoutBands, statusLanesDrawn, type BandSettingsOverlay, type BandView } from "./orderedBands";
import type { VisualProjectionContainerOverlay } from "./projectionOverlay";
import type { FlightDeckSnapshot, FlightDeckVisualProjection, GraphView, SelectedGraphItem } from "./types";

interface GraphCanvasProps {
  snapshot: FlightDeckSnapshot | null;
  graphView: GraphView;
  onSelect: (item: SelectedGraphItem | null) => void;
  onHover: (label: string | null) => void;
  visualProjection: FlightDeckVisualProjection | null;
  visualLayoutMode?: string;
  visualLayoutStyle?: string;
  visualContainers?: Record<string, VisualProjectionContainerOverlay>;
  /** Ordered-band settings, used when the layout mode is "bands". */
  visualBands?: BandSettingsOverlay;
  /** When set, the toolbar offers a button that reloads the snapshot from the service. */
  onRefresh?: () => void;
  refreshing?: boolean;
  onLayoutStyleChange?: (style: string) => void;
  /**
   * The size of the snapshot on which the force layout was chosen during this connection, or
   * null. A large snapshot is laid out by force only then (see src/cheapLayout.ts).
   */
  forceChosenAt?: number | null;
  onOpenDetails?: () => void;
  /** When set, the toolbar offers a 2D/3D switch. */
  onDimensionChange?: (dimension: RenderDimension) => void;
  /** When set, double-clicking a record (or, in the Schema view, a model) opens the focus view on it. */
  onFocusRecord?: (model: string, id: string) => void;
  /**
   * Kept as it is, out of sight, while the focus view stands in front of it: the arrangement,
   * the framing and the selected record are all there when the focus is cleared.
   */
  parked?: boolean;
}

type LayoutMode = LayoutName;
const MIN_RENDERING_MS = 380;
const RENDER_START_DELAY_MS = 35;
const FIT_PADDING = 72;
const TOOLBAR_GAP = 8;

/**
 * Frames the whole graph like `fit` with the usual margin, except that the top margin reaches
 * below the toolbar, however tall it is at this width. The toolbar never takes more than a third
 * of the height.
 */
function fitBelowToolbar(graph: Core, toolbar: HTMLElement | null) {
  const width = graph.width();
  const height = graph.height();
  const toolbarBottom = toolbar ? toolbar.offsetTop + toolbar.offsetHeight + TOOLBAR_GAP : 0;
  const top = Math.max(FIT_PADDING, Math.min(toolbarBottom, height / 3));
  const box = graph.elements().boundingBox();
  const roomX = width - 2 * FIT_PADDING;
  const roomY = height - top - FIT_PADDING;
  if (!(box.w > 0) || !(box.h > 0) || roomX <= 0 || roomY <= 0) {
    graph.fit(undefined, FIT_PADDING);
    return;
  }
  const zoom = Math.max(graph.minZoom(), Math.min(graph.maxZoom(), roomX / box.w, roomY / box.h));
  graph.viewport({
    zoom,
    pan: {
      x: FIT_PADDING + (roomX - box.w * zoom) / 2 - box.x1 * zoom,
      y: top + (roomY - box.h * zoom) / 2 - box.y1 * zoom
    }
  });
}

// How long the canvas size must hold still before the layout is run again for it.
const RESIZE_RELAYOUT_DELAY_MS = 120;

export function GraphCanvas({
  snapshot,
  graphView,
  onSelect,
  onHover,
  visualProjection,
  visualLayoutMode,
  visualLayoutStyle,
  visualContainers,
  visualBands,
  onRefresh,
  refreshing = false,
  onLayoutStyleChange,
  forceChosenAt = null,
  onOpenDetails,
  onDimensionChange,
  onFocusRecord,
  parked = false
}: GraphCanvasProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  // Read when the double-click happens, so a new callback does not rebuild the graph.
  const onFocusRecordRef = useRef(onFocusRecord);
  onFocusRecordRef.current = onFocusRecord;
  // A parked canvas ignores resizes (the selection panel opening beside the focus view would
  // otherwise re-run the layout); it catches up, if its size really changed, when it returns.
  const parkedRef = useRef(parked);
  parkedRef.current = parked;
  const resizeRef = useRef<((returning?: boolean) => void) | null>(null);
  const wasParkedRef = useRef(parked);
  useEffect(() => {
    if (wasParkedRef.current && !parked) resizeRef.current?.(true);
    wasParkedRef.current = parked;
  }, [parked]);
  const reticuleRef = useRef<HTMLDivElement | null>(null);
  const graphRef = useRef<Core | null>(null);
  const manualPositionsRef = useRef<{ snapshot: FlightDeckSnapshot; graphView: GraphView; positions: Record<string, cytoscape.Position> } | null>(null);
  const [manuallyArranged, setManuallyArranged] = useState(false);
  const [layoutRevision, setLayoutRevision] = useState(0);
  const [layoutModes, setLayoutModes] = useState<Record<GraphView, LayoutMode>>({ data: "force", schema: "grid" });
  const preferredLayout = layoutModes[graphView];
  const setLayoutMode = (mode: LayoutMode) => setLayoutModes((modes) => ({ ...modes, [graphView]: mode }));
  const bandsWanted = graphView === "data" && visualLayoutMode === "bands";
  const bandView = useMemo(() => snapshot && bandsWanted
    ? buildBandView(snapshot, visualBands, visualContainers ?? {})
    : null, [snapshot, bandsWanted, visualBands, visualContainers]);
  // Status lanes: the 3D view's "Floors: status" choice, read from and written to the same place.
  const [statusLanesWanted, setStatusLanesWanted] = useState(() => readBoxLens().floors === "status");
  const statusLanes = bandView ? statusLanesDrawn(bandView, statusLanesWanted) : false;
  const containerMap = useMemo(() => bandView ? bandView.containerMap
    : snapshot && graphView === "data" && visualLayoutMode === "container-map"
      ? buildVisualContainerMap(snapshot, visualContainers ?? {})
      : null, [bandView, snapshot, graphView, visualLayoutMode, visualContainers]);
  // Where the records are laid out by the Layout control's own choice (not in bands, and not in
  // a container map), a large snapshot does not open in the force layout by itself.
  const plainData = graphView === "data" && !bandView && !containerMap?.regions.length;
  const records = snapshot?.nodes.length ?? 0;
  const decision = useMemo(() => plainData
    ? layoutDecision({ records, preferred: preferredLayout, forceStored: visualLayoutStyle === "force", forceChosenAt })
    : null, [plainData, records, preferredLayout, visualLayoutStyle, forceChosenAt]);
  const layoutMode = decision?.layout ?? preferredLayout;
  const layoutName = bandView ? "bands" : containerMap?.regions.length ? "map" : layoutMode;

  useEffect(() => {
    if (graphView !== "data") return;
    const preferred = layoutModeFromVisualIntent(visualLayoutMode, visualLayoutStyle) ?? "force";
    if (preferred) {
      manualPositionsRef.current = null;
      setManuallyArranged(false);
      setRendering(true);
      setLayoutMode(preferred);
      setLayoutRevision((revision) => revision + 1);
    }
  }, [graphView, visualLayoutMode, visualLayoutStyle]);
  const [rendering, setRendering] = useState(false);

  useEffect(() => {
    if (!containerRef.current || !snapshot) {
      return;
    }

    let cancelled = false;
    let startTimer = 0;
    let clearTimer = 0;
    let resizeObserver: ResizeObserver | undefined;
    let relayoutTimer: number | undefined;
    let removeDoubleClick = () => {};
    let removeWindowResize = () => {};
    setRendering(true);
    const renderStartedAt = window.performance.now();

    startTimer = window.setTimeout(() => {
      if (cancelled || !containerRef.current) {
        return;
      }

      graphRef.current?.destroy();
      const graph = cytoscape({
        container: containerRef.current,
        elements: bandView
          ? bandElements(bandView, visualProjection, statusLanes)
          : graphElements(snapshot, graphView, visualProjection, containerMap),
        layout: { name: "preset" },
        style: [
          {
            selector: "node",
            style: {
              label: "data(displayLabel)",
              shape: "data(shape)" as cytoscape.Css.NodeShape,
              "background-color": "data(color)",
              "border-color": "data(roleBorderColor)",
              "border-opacity": "data(roleBorderOpacity)" as unknown as number,
              "border-width": "data(roleBorderWidth)",
              color: "#dce8ea",
              "font-size": "8px",
              "font-weight": 600,
              "min-zoomed-font-size": 5,
              "text-background-color": "#0a0d0e",
              "text-background-opacity": 0.78,
              "text-background-padding": "2px",
              "text-halign": "center",
              "text-margin-y": 8,
              "text-max-width": "96px",
              "text-valign": "bottom",
              "text-wrap": "wrap",
              "overlay-color": "#62c6f2",
              "overlay-opacity": 0,
              "overlay-padding": 4,
              "active-bg-color": "#62c6f2",
              "active-bg-opacity": 0.14,
              "active-bg-size": 24,
              width: "data(nodeWidth)",
              height: "data(nodeHeight)"
            }
          },
          {
            selector: "node.visual-container",
            style: {
              shape: "round-rectangle",
              "background-opacity": 0.08,
              "border-width": 1.5,
              "border-color": "data(color)",
              "border-opacity": 0.65,
              padding: "30px",
              "text-valign": "top",
              "text-margin-y": -10,
              "text-max-width": "240px",
              "font-size": "10px",
              "text-background-opacity": 0,
              "compound-sizing-wrt-labels": "include"
            }
          },
          {
            selector: "node.visual-container.render-card",
            style: { "background-opacity": 0.18, "border-width": 2 }
          },
          {
            selector: "node.visual-container.render-lane",
            style: { shape: "rectangle", "border-style": "dashed" }
          },
          {
            selector: "node.visual-container.render-section",
            style: { shape: "rectangle", "background-opacity": 0.03, "border-style": "dotted" }
          },
          {
            selector: "node.visual-container.collapsed",
            style: {
              width: 210, height: 64,
              "background-opacity": 0.2,
              "text-valign": "center",
              "text-margin-y": 0,
              "text-max-width": "190px"
            }
          },
          {
            selector: "node.band-lane",
            style: {
              shape: "round-rectangle",
              width: "data(nodeWidth)",
              height: "data(nodeHeight)",
              "background-color": "data(color)",
              "background-opacity": 0.06,
              "border-width": 1,
              "border-color": "data(color)",
              "border-opacity": 0.35,
              label: "",
              events: "no",
              "z-index-compare": "manual",
              "z-index": 1
            }
          },
          {
            // With status lanes the tint belongs to the status; a band keeps its outline, as
            // a 3D box does around its tinted storeys.
            selector: "node.band-lane.band-lane-outline",
            style: { "background-opacity": 0 }
          },
          {
            selector: "node.band-status-lane",
            style: {
              shape: "round-rectangle",
              width: "data(nodeWidth)",
              height: "data(nodeHeight)",
              "background-color": "data(color)",
              "background-opacity": 0.11,
              "border-width": 1,
              "border-color": "data(color)",
              "border-opacity": 0.5,
              label: "",
              events: "no",
              "z-index-compare": "manual",
              "z-index": 0
            }
          },
          {
            selector: "node.band-header",
            style: {
              width: 1,
              height: 1,
              "background-opacity": 0,
              "border-width": 0,
              color: "data(color)",
              "font-size": "16px",
              "font-weight": 700,
              "min-zoomed-font-size": 0,
              "text-valign": "center",
              "text-halign": "center",
              "text-margin-y": 0,
              // As wide as the room the label has, so it wraps instead of spilling out.
              "text-max-width": "data(textWidth)",
              "text-background-opacity": 0,
              events: "no",
              "z-index-compare": "manual",
              "z-index": 2
            }
          },
          {
            selector: "node.band-card",
            style: {
              shape: "round-rectangle",
              width: CARD_WIDTH,
              height: CARD_HEIGHT,
              // Solid, so links pass behind the cards rather than across their titles.
              "background-color": "#13232a",
              "background-opacity": 1,
              "border-width": 1.5,
              "border-color": "data(color)",
              "border-opacity": 0.9,
              color: "#eef7f8",
              "font-size": "11px",
              "line-height": 1.15,
              "min-zoomed-font-size": 4,
              "text-valign": "center",
              "text-halign": "center",
              "text-margin-y": 0,
              "text-max-width": `${CARD_WIDTH - 18}px`,
              "text-background-opacity": 0,
              "z-index-compare": "manual",
              "z-index": 10
            }
          },
          {
            selector: "node.visual-container.band-region",
            style: {
              label: "",
              padding: "0px",
              "background-opacity": 0.1,
              "z-index-compare": "manual",
              "z-index": 5
            }
          },
          {
            selector: "node.schema-model",
            style: {
              shape: "round-rectangle",
              width: "data(width)",
              height: "data(height)",
              "background-opacity": 0.9,
              "border-color": "#d5f8ff",
              "border-opacity": 0.55,
              "border-width": 1.5,
              color: "#eef7f8",
              "font-family": "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
              "font-size": "11px",
              "min-zoomed-font-size": 0,
              "font-weight": 500,
              "text-background-opacity": 0,
              "text-halign": "center",
              "text-margin-y": 0,
              "text-max-width": "data(textWidth)",
              "text-valign": "center",
              "text-wrap": "wrap",
              "text-justification": "left"
            }
          },
          {
            selector: "edge",
            style: {
              label: "data(displayLabel)",
              width: "data(edgeWidth)" as unknown as number,
              "line-color": "data(edgeColor)",
              "target-arrow-color": "data(edgeColor)",
              "target-arrow-shape": "triangle",
              "arrow-scale": "data(arrowScale)" as unknown as number,
              "curve-style": "bezier",
              color: "#98aaa9",
              "font-size": "7px",
              "min-zoomed-font-size": 5,
              "text-background-color": "#0a0d0e",
              "text-background-opacity": 0.78,
              "text-background-padding": "2px",
              "text-rotation": "autorotate",
              opacity: "data(edgeOpacity)" as unknown as number,
              "line-style": "data(edgeLineStyle)" as cytoscape.Css.LineStyle,
              "overlay-opacity": 0,
              "active-bg-opacity": 0
            }
          },
          {
            selector: "edge.self-loop",
            style: {
              width: 2.8,
              "line-color": "#f0c46f",
              "target-arrow-color": "#f0c46f",
              "arrow-scale": 0.95,
              "curve-style": "bezier",
              "control-point-step-size": 112,
              "loop-direction": "-28deg",
              "loop-sweep": "-315deg",
              opacity: 0.94,
              "line-style": "dashed",
              "z-index": 18,
              "text-background-color": "#10171a",
              "text-background-opacity": 0.95,
              "text-background-padding": "3px",
              "text-margin-y": -16,
              color: "#fff2c8",
              "font-size": "8px",
              "font-weight": 800
            }
          },
          {
            // Elbow connectors: straight runs with right-angle turns, turning in the gap just
            // past the source's lane, like the roadmap mock-up. After the base edge rule, which
            // would otherwise set the curve style back to bezier.
            selector: "edge.band-link",
            style: {
              "curve-style": "taxi",
              "taxi-direction": "data(taxiDirection)" as unknown as "horizontal",
              "taxi-turn": 44,
              "taxi-turn-min-distance": 6,
              "z-index-compare": "manual",
              "z-index": 3
            }
          },
          {
            selector: "node:selected",
            style: {
              "overlay-opacity": 0,
              "underlay-opacity": 0,
              "z-index": 30
            }
          },
          {
            selector: "edge:selected",
            style: {
              opacity: 0.96,
              width: 2.2,
              "line-color": "#ffd166",
              "source-arrow-color": "#ffd166",
              "target-arrow-color": "#ffd166",
              "overlay-opacity": 0,
              "z-index": 28
            }
          }
        ]
      });

      graphRef.current = graph;

      graph.on("dragfree", "node", () => {
        const positions: Record<string, cytoscape.Position> = {};
        graph.nodes().forEach((node) => { positions[node.id()] = { ...node.position() }; });
        manualPositionsRef.current = { snapshot, graphView, positions };
        setManuallyArranged(true);
      });

      // Ordered bands: a dragged record stays inside its band's lane (a card's children stay in
      // their record's lane), so moving things about never changes which band they read as in.
      if (bandView) {
        const bandLayout = layoutBands(bandView, statusLanes);
        graph.on("drag", "node", (event) => {
          const node = event.target as cytoscape.NodeSingular;
          if (node.isParent()) return;
          // With status lanes, the lane is where the record's band crosses its status lane.
          const lane = dragBoundsOfRenderNode(bandView, bandLayout, node.id(), node.data("anchorId"));
          if (!lane) return;
          const halfWidth = Math.min(node.outerWidth() / 2, lane.width / 2);
          const halfHeight = Math.min(node.outerHeight() / 2, lane.height / 2);
          const { x, y } = node.position();
          const clampedX = Math.min(Math.max(x, lane.x - lane.width / 2 + halfWidth), lane.x + lane.width / 2 - halfWidth);
          const clampedY = Math.min(Math.max(y, lane.y - lane.height / 2 + halfHeight), lane.y + lane.height / 2 - halfHeight);
          if (clampedX !== x || clampedY !== y) node.position({ x: clampedX, y: clampedY });
        });
      }

      // The reticule follows the selected record as it moves. A layout moves every record, and
      // looking for the selected one each time is a pass over all of them: at 5,000 records that
      // alone held the page for over two seconds. So it waits for the layout to stop.
      let layoutRunning = false;
      const updateReticule = () => {
        if (!layoutRunning) updateNodeReticule(graph, reticuleRef.current);
      };
      graph.on("layoutstart", () => { layoutRunning = true; });
      graph.on("layoutstop", () => {
        layoutRunning = false;
        updateReticule();
      });

      graph.on("select unselect position render pan zoom", "node", updateReticule);
      graph.on("pan zoom render resize", updateReticule);

      graph.on("tap", "node", (event) => {
        const data = event.target.data();
        onSelect({
          kind: "node",
          id: data.anchorId ?? data.id,
          label: data.label,
          model: data.model,
          props: data.props ?? {}
        });
        window.requestAnimationFrame(updateReticule);
      });

      // Double-click focuses on a record (in the Schema view, on a model). Cytoscape reports one when two taps land on the same
      // record soon enough. That misses when the first click of the pair moved the record: it
      // selects it, which can open the selection panel, resize the canvas and run the layout
      // again. So the browser's own double-click is heard as well, and taken to mean the
      // record the first click landed on, wherever that record is by the second.
      type Tap = { node: cytoscape.NodeSingular; x: number; y: number };
      let lastTap: Tap | null = null;
      let earlierTap: Tap | null = null;
      let focusedAt = Number.NEGATIVE_INFINITY;
      const canFocusOn = (node: cytoscape.NodeSingular): boolean => {
        const data = node.data();
        // Band lanes and their headers are drawn as nodes but stand for no record or model.
        if (!data.model || !onFocusRecordRef.current) return false;
        // Both ways of hearing one double-click may fire: act on the first.
        return window.performance.now() - focusedAt >= 700;
      };
      const focusOnTapped = (node: cytoscape.NodeSingular) => {
        if (!canFocusOn(node)) return;
        focusedAt = window.performance.now();
        const data = node.data();
        onFocusRecordRef.current?.(data.model, String(data.anchorId ?? data.id));
      };
      graph.on("tap", (event) => {
        earlierTap = lastTap;
        const target = event.target as cytoscape.NodeSingular | Core;
        // A tap made by code, not by a pointer, has no place on screen.
        const at = event.renderedPosition as cytoscape.Position | undefined;
        lastTap = at && target !== graph && (target as cytoscape.NodeSingular).isNode()
          ? { node: target as cytoscape.NodeSingular, x: at.x, y: at.y }
          : null;
      });
      graph.on("dbltap", "node", (event) => {
        focusOnTapped(event.target as cytoscape.NodeSingular);
      });
      const onDoubleClick = (event: MouseEvent) => {
        const first = earlierTap;
        const rect = containerRef.current?.getBoundingClientRect();
        if (!first || !rect || first.node.removed()) return;
        if (Math.hypot(event.clientX - rect.left - first.x, event.clientY - rect.top - first.y) > 6) return;
        if (!canFocusOn(first.node)) return;
        // The second click selected whatever it landed on, or nothing: put the selection back
        // on the record first, so that is what clearing the focus returns to.
        graph.elements().unselect();
        first.node.select();
        const data = first.node.data();
        onSelect({ kind: "node", id: data.anchorId ?? data.id, label: data.label, model: data.model, props: data.props ?? {} });
        focusOnTapped(first.node);
      };
      const doubleClickHost = containerRef.current;
      doubleClickHost.addEventListener("dblclick", onDoubleClick);
      removeDoubleClick = () => doubleClickHost.removeEventListener("dblclick", onDoubleClick);

      graph.on("tap", "edge", (event) => {
        const data = event.target.data();
        onSelect({
          kind: "edge",
          id: String(data.sourceId ?? data.id),
          label: data.label,
          model: data.model,
          props: data.props ?? {}
        });
      });

      graph.on("tap", (event) => {
        if (event.target === graphRef.current) {
          hideNodeReticule(reticuleRef.current);
          onSelect(null);
        }
      });

      graph.on("mouseover", "node, edge", (event) => {
        const data = event.target.data();
        onHover(`${data.model}: ${data.label}`);
      });

      graph.on("mouseout", "node, edge", () => {
        onHover(null);
      });

      graph.one("layoutstop", () => {
        const elapsed = window.performance.now() - renderStartedAt;
        const remaining = Math.max(0, MIN_RENDERING_MS - elapsed);
        clearTimer = window.setTimeout(() => {
          if (!cancelled) {
            setRendering(false);
          }
        }, remaining);
      });
      // Every layout, the ordered bands included, is framed the same way after it stops and
      // after a resize: an even margin, with the top of it clear of the toolbar.
      graph.on("layoutstop", () => fitBelowToolbar(graph, toolbarRef.current));
      // data-layout-mode names the layout that was last run to its end, and
      // data-layout-generation counts those runs: something to wait on that cannot be met
      // before the layout began.
      const layoutHost = containerRef.current;
      graph.on("layoutstop", () => {
        layoutHost.dataset.layoutMode = layoutName;
        layoutHost.dataset.layoutGeneration = String(Number(layoutHost.dataset.layoutGeneration ?? 0) + 1);
      });
      const runLayout = () => graph.layout(bandView
        ? { name: "preset", positions: bandPositions(bandView, statusLanes), fit: false, animate: false }
        : containerMap?.regions.length
          ? containerLayoutOptions(graph, containerMap)
          : layoutOptions(layoutMode, snapshot, visualProjection, graphView, graph)).run();
      const manual = manualPositionsRef.current;
      if (manual?.snapshot === snapshot && manual.graphView === graphView) {
        graph.layout({ name: "preset", positions: manual.positions, fit: true, padding: 72 }).run();
      } else {
        manualPositionsRef.current = null;
        setManuallyArranged(false);
        runLayout();
      }
      let canvasWidth = graph.width();
      let canvasHeight = graph.height();
      // A layout that arranges records to the shape of the canvas (a grid, a hierarchy spread
      // across it) is run again for a new size. Every other layout puts records where their
      // links and groups say, whatever the canvas: those keep their arrangement, and only the
      // framing follows the canvas. So opening the selection panel beside a force layout does
      // not move the records being looked at.
      const plain = !bandView && !containerMap?.regions.length;
      const followsCanvas = plain && (layoutMode === "grid" || layoutMode === "hierarchy");
      // A force layout is spread to the proportions of the canvas it was made for, so it is
      // made again when the window itself is resized: the whole page is being reshaped then.
      // A panel opening or its edge being dragged is not that; the records stay put.
      let windowResized = false;
      let forgetWindowResize: number | undefined;
      const onWindowResize = () => {
        windowResized = true;
        // A window resize that leaves this canvas the size it was is not held against the next
        // panel that opens.
        window.clearTimeout(forgetWindowResize);
        forgetWindowResize = window.setTimeout(() => {
          if (element?.dataset.size !== "settling") windowResized = false;
        }, RESIZE_RELAYOUT_DELAY_MS * 3);
      };
      window.addEventListener("resize", onWindowResize);
      removeWindowResize = () => {
        window.removeEventListener("resize", onWindowResize);
        window.clearTimeout(forgetWindowResize);
      };
      const remade = () => plain && layoutMode === "force" && windowResized;
      const element = graph.container();
      const markSettled = () => {
        if (!element) return;
        element.dataset.size = "settled";
        element.dataset.sizeGeneration = String(Number(element.dataset.sizeGeneration ?? 0) + 1);
      };
      // Set when a new size was met while parked behind the focus view, where nothing is done
      // about it: the framing is put right on return.
      let fitOwed = false;
      // The canvas follows its box at once, and keeps the graph framed; a layout that follows
      // the canvas is only run again when the size has settled, so dragging a panel edge does
      // not lay out every frame.
      resizeRef.current = (returning = false) => {
        if (cancelled || parkedRef.current) return;
        graph.resize();
        const changed = graph.width() !== canvasWidth || graph.height() !== canvasHeight;
        if (returning) {
          // Back from behind the focus view. Nothing is laid out again, so every record is
          // where it was left; the view is framed again only if the canvas is another size now.
          if (!changed && !fitOwed) return;
          canvasWidth = graph.width();
          canvasHeight = graph.height();
          fitOwed = false;
          window.clearTimeout(relayoutTimer);
          if (!manualPositionsRef.current) fitBelowToolbar(graph, toolbarRef.current);
          markSettled();
          return;
        }
        if (changed) {
          canvasWidth = graph.width();
          canvasHeight = graph.height();
          // data-size says when the new size has been dealt with, laid out again or not.
          if (element) element.dataset.size = "settling";
          window.clearTimeout(relayoutTimer);
          relayoutTimer = window.setTimeout(() => {
            if (cancelled) return;
            if (parkedRef.current) {
              fitOwed = true;
            } else if (!manualPositionsRef.current) {
              if (followsCanvas || remade()) runLayout();
              fitBelowToolbar(graph, toolbarRef.current);
            }
            windowResized = false;
            markSettled();
          }, RESIZE_RELAYOUT_DELAY_MS);
        }
        if (!manualPositionsRef.current) fitBelowToolbar(graph, toolbarRef.current);
      };
      resizeObserver = new ResizeObserver(() => resizeRef.current?.());
      resizeObserver.observe(containerRef.current);
    }, RENDER_START_DELAY_MS);

    return () => {
      cancelled = true;
      window.clearTimeout(startTimer);
      window.clearTimeout(clearTimer);
      window.clearTimeout(relayoutTimer);
      // A relayout that was still waiting is not coming: this canvas is rebuilt at its new size.
      if (containerRef.current?.dataset.size === "settling") containerRef.current.dataset.size = "settled";
      resizeObserver?.disconnect();
      removeDoubleClick();
      removeWindowResize();
      resizeRef.current = null;
      hideNodeReticule(reticuleRef.current);
      graphRef.current?.destroy();
      graphRef.current = null;
    };
  }, [graphView, layoutMode, layoutName, layoutRevision, snapshot, onHover, onSelect, visualProjection, visualLayoutMode, visualLayoutStyle, containerMap, bandView, statusLanes]);

  const fitToView = () => {
    if (graphRef.current) fitBelowToolbar(graphRef.current, toolbarRef.current);
  };

  return (
    <section className="graph-shell" aria-label="Graph visualisation">
      <div className="graph-toolbar" ref={toolbarRef}>
        {onDimensionChange && <DimensionToggle value="2d" onChange={onDimensionChange} />}
        <label className="layout-control">
          Layout
          <span className="layout-select-row">
          <select
            aria-label="Layout"
            value={layoutName}
            onChange={(event) => {
              manualPositionsRef.current = null;
              setManuallyArranged(false);
              setRendering(true);
              setLayoutMode(event.target.value as LayoutMode);
              setLayoutRevision((revision) => revision + 1);
              if (graphView === "data") onLayoutStyleChange?.(event.target.value);
            }}
            disabled={!snapshot || Boolean(bandView) || Boolean(containerMap?.regions.length)}
          >
            {bandView && <option value="bands">Ordered bands</option>}
            {!bandView && Boolean(containerMap?.regions.length) && <option value="map">Container map</option>}
            <option value="force">{LAYOUT_LABELS.force}</option>
            {/* Records by model: the Schema view draws the models themselves. */}
            {graphView === "data" && <option value="models">{LAYOUT_LABELS.models}</option>}
            <option value="groups">{LAYOUT_LABELS.groups}</option>
            <option value="hierarchy">{LAYOUT_LABELS.hierarchy}</option>
            <option value="circle">{LAYOUT_LABELS.circle}</option>
            <option value="grid">{LAYOUT_LABELS.grid}</option>
          </select>
          {manuallyArranged && <span className="layout-modified" title="Nodes moved from the automatic layout" aria-label="Arrangement moved">*</span>}
          </span>
        </label>
        {manuallyArranged && <button type="button" className="icon-button" title="Restore automatic layout" aria-label="Restore automatic layout" onClick={() => {
          manualPositionsRef.current = null;
          setManuallyArranged(false);
          setRendering(true);
          setLayoutRevision((revision) => revision + 1);
        }}><RotateCcw size={18} aria-hidden="true" /></button>}
        {onRefresh && <button type="button" className="icon-button" title="Reload the snapshot from the service" aria-label="Refresh snapshot" onClick={onRefresh} disabled={refreshing} aria-busy={refreshing}>
          <RefreshCw size={18} aria-hidden="true" className={refreshing ? "icon-spin" : undefined} />
        </button>}
        <button type="button" className="icon-button" title="Fit graph to view" aria-label="Fit" onClick={fitToView} disabled={!snapshot}>
          <Maximize size={18} aria-hidden="true" />
        </button>
        {onOpenDetails && <button type="button" className="icon-button" title="Open selection details" aria-label="Open selection details" aria-expanded={false} onClick={onOpenDetails}><PanelRightOpen size={18} aria-hidden="true" /></button>}
        {bandView && (
          <select className="graph-3d-select" aria-label="Status lanes"
            title={bandView.hasStatus
              ? "Put the records of each status in a lane of their own across the bands. The same choice as Floors: status in 3D."
              : `No ${bandView.settings.model} record carries a status, so there are no status lanes.`}
            value={statusLanes ? "status" : "none"} disabled={!bandView.hasStatus}
            onChange={(event) => {
              const wanted = event.target.value === "status";
              writeBoxLens({ ...readBoxLens(), floors: wanted ? "status" : "none" });
              manualPositionsRef.current = null;
              setManuallyArranged(false);
              setStatusLanesWanted(wanted);
            }}>
            <option value="none">No lanes</option>
            <option value="status">Lanes: status</option>
          </select>
        )}
        {bandView && (
          <span className="container-map-summary" role="status">
            {bandView.plan.bands.length} {bandView.plan.bands.length === 1 ? "band" : "bands"} by {bandView.settings.field}
            {statusLanes && `, ${bandView.statusGroups.length} status ${bandView.statusGroups.length === 1 ? "lane" : "lanes"}`}
          </span>
        )}
        {!bandView && containerMap && (
          <span className="container-map-summary" role="status">
            {containerMap.regions.length} {containerMap.regions.length === 1 ? "region" : "regions"} / {containerMap.regions.filter((region) => region.collapsed).length} collapsed
          </span>
        )}
        {decision?.message && (
          <p className="layout-note" role="status" data-testid="layout-note" data-reason={decision.reason} data-records={records}>
            {decision.message}
          </p>
        )}
      </div>
      <div ref={reticuleRef} className="selection-reticule" aria-hidden="true"><div className="selection-glow" /></div>
      <div ref={containerRef} className="graph-canvas" data-testid="graph-2d" />
      {!snapshot && <div className="empty-state">Load a bounded workspace snapshot.</div>}
      {snapshot && bandsWanted && !bandView && snapshot.nodes.length > 0 && (
        <div className="empty-state">Choose a band model and an order-by field under Design, Ordered Bands.</div>
      )}
      {snapshot && bandView && bandView.plan.bands.length === 0 && (
        <div className="empty-state">No {bandView.settings.model} records to put in bands.</div>
      )}
      {snapshot && graphView === "data" && snapshot.nodes.length === 0 && (
        <div className="empty-state">No graph items match the current filter.</div>
      )}
      {snapshot && graphView === "schema" && snapshot.nodeModels.length === 0 && (
        <div className="empty-state">No schema models are available.</div>
      )}
      {rendering && (
        <div className="rendering-overlay" role="status" aria-live="polite">
          <span className="spinner" />
          <span>{decision?.waitMessage ?? "Rendering graph"}</span>
        </div>
      )}
    </section>
  );
}

function layoutModeFromVisualIntent(
  visualLayoutMode: string | undefined,
  visualLayoutStyle: string | undefined
): LayoutMode | null {
  if (isLayoutName(visualLayoutStyle)) {
    return visualLayoutStyle;
  }
  if (visualLayoutMode === "container-map") {
    return "groups";
  }
  if (visualLayoutMode === "edge-network") {
    return "force";
  }
  return null;
}

function updateNodeReticule(graph: Core, reticule: HTMLDivElement | null) {
  if (!reticule) {
    return;
  }
  const selectedNode = graph.nodes(":selected").first();
  if (!selectedNode || selectedNode.empty()) {
    hideNodeReticule(reticule);
    return;
  }

  const box = selectedNode.renderedBoundingBox({ includeLabels: false, includeOverlays: false });
  const padding = selectedNode.hasClass("schema-model") ? 8 : 9;
  const left = box.x1 - padding;
  const top = box.y1 - padding;
  const width = box.w + padding * 2;
  const height = box.h + padding * 2;

  if (box.x2 < 0 || box.y2 < 0 || box.x1 > graph.width() || box.y1 > graph.height()) {
    hideNodeReticule(reticule);
    return;
  }

  reticule.style.opacity = "1";
  reticule.style.transform = `translate(${left}px, ${top}px)`;
  reticule.style.width = `${width}px`;
  reticule.style.height = `${height}px`;
  reticule.dataset.shape = selectedNode.style("shape");
  reticule.style.setProperty("--selection-padding", `${padding}px`);
  reticule.style.setProperty("--selection-radius", `${Math.min(selectedNode.width() / 4, selectedNode.height() / 4, 8) * graph.zoom()}px`);
}

function hideNodeReticule(reticule: HTMLDivElement | null) {
  if (!reticule) {
    return;
  }
  reticule.style.opacity = "0";
}


function graphElements(snapshot: FlightDeckSnapshot, graphView: GraphView, visualProjection: FlightDeckVisualProjection | null, containerMap: VisualContainerMap | null): ElementDefinition[] {
  return cytoscapeElements(buildRenderModel(snapshot, graphView, visualProjection, containerMap));
}

// Cytoscape adapter over the renderer-neutral model. The data keys are what the
// stylesheet above and the browser regression tests read.
function cytoscapeElements(model: RenderModel): ElementDefinition[] {
  const nodes = model.nodes.map((node): ElementDefinition => {
    const data: Record<string, unknown> = {
      id: node.id,
      ...(node.anchorId ? { anchorId: node.anchorId } : {}),
      ...(node.parentId ? { parent: node.parentId } : {}),
      label: node.label,
      displayLabel: node.displayLabel,
      model: node.model,
      ...(node.group !== undefined ? { group: node.group } : {}),
      color: node.color,
      shape: node.shape,
      roleBorderColor: node.border.color,
      roleBorderOpacity: node.border.opacity,
      roleBorderWidth: node.border.width,
      nodeWidth: node.width,
      nodeHeight: node.height,
      props: node.props
    };
    if (node.kind === "schema-model") {
      data.width = node.width;
      data.height = node.height;
      data.textWidth = node.textWidth;
    }
    const classes = node.kind === "schema-model"
      ? "schema-model"
      : node.container
        ? `visual-container render-${node.container.renderAs}${node.container.collapsed ? " collapsed" : ""}`
        : undefined;
    return classes ? { data, classes } : { data };
  });
  const edges = model.edges.map((edge): ElementDefinition => ({
    data: {
      id: edge.id,
      ...(edge.sourceEntityId !== undefined ? { sourceId: edge.sourceEntityId } : {}),
      source: edge.source,
      target: edge.target,
      label: edge.label,
      displayLabel: edge.displayLabel,
      model: edge.model,
      group: edge.group,
      edgeWidth: edge.width,
      edgeLineStyle: edge.lineStyle,
      edgeColor: edge.color,
      edgeOpacity: edge.opacity,
      arrowScale: edge.arrowScale,
      props: edge.props
    },
    classes: edge.selfLoop ? "self-loop" : ""
  }));
  return [...nodes, ...edges];
}

// Ordered bands: lane backgrounds and their headers sit behind the records; banded records
// are drawn as cards and their container regions frame the card and its children. Status lanes,
// when drawn, are strips behind the band lanes, each labelled in a gutter before the first band.
function bandElements(view: BandView, visualProjection: FlightDeckVisualProjection | null, statusLanes: boolean): ElementDefinition[] {
  const layout = layoutBands(view, statusLanes);
  const columns = view.settings.orientation === "columns";
  const records = cytoscapeElements(buildRenderModel(view.snapshot, "data", visualProjection, view.containerMap)).map((element) => {
    if (element.group === "edges" || element.data.source !== undefined) {
      if (element.classes?.includes("self-loop")) return element;
      // Across bands, run along the bands' axis first; within a band, along the band.
      const sameBand = bandOfRenderNode(view, String(element.data.source)) === bandOfRenderNode(view, String(element.data.target));
      const taxiDirection = columns !== sameBand ? "horizontal" : "vertical";
      return { ...element, data: { ...element.data, taxiDirection }, classes: `${element.classes ?? ""} band-link`.trim() };
    }
    const id = String(element.data.id);
    if (view.plan.bandOf.has(id) && view.plan.bands.some((band) => band.kind !== "other" && band.key === view.plan.bandOf.get(id))) {
      // Cards have room for the whole title, so they drop the model prefix and wrap instead.
      const label = String(element.data.label ?? id);
      const title = label.includes(": ") ? label.slice(label.indexOf(": ") + 2) : label;
      return { ...element, data: { ...element.data, displayLabel: title, statusGroup: view.statusOf.get(id) }, classes: `${element.classes ?? ""} band-card`.trim() };
    }
    if (element.classes?.includes("visual-container") && !element.classes.includes("collapsed")) {
      // A card frame follows its record and children; dragging those (each kept in its lane)
      // moves it, so the frame itself is not grabbed.
      return { ...element, grabbable: false, classes: `${element.classes} band-region` };
    }
    if (element.classes?.includes("collapsed")) {
      return { ...element, classes: `${element.classes} band-card` };
    }
    return element;
  });
  const decoration = (id: string, color: string, label: string, width: number, height: number, x: number, y: number, classes: string, extra: Record<string, unknown> = {}): ElementDefinition => ({
    data: {
      id, label, displayLabel: label, model: "", color, shape: "round-rectangle",
      roleBorderColor: color, roleBorderOpacity: 0, roleBorderWidth: 0, nodeWidth: width, nodeHeight: height, ...extra
    },
    position: { x, y },
    classes,
    selectable: false,
    grabbable: false,
    locked: true
  });
  const outlined = layout.statusLanes.length > 0 ? " band-lane-outline" : "";
  const lanes = layout.lanes.flatMap((lane) => [
    decoration(`band-lane:${lane.key}`, BAND_COLORS[lane.kind], lane.label, lane.width, lane.height, lane.x, lane.y, `band-lane${outlined}`),
    decoration(`band-header:${lane.key}`, BAND_COLORS[lane.kind], `${lane.label}\n${lane.caption}`, 1, 1, lane.headerX, lane.headerY, "band-header",
      { textWidth: `${Math.round(columns ? lane.width - 24 : 150)}px` })
  ]);
  const statuses = layout.statusLanes.flatMap((lane) => [
    decoration(`band-status-lane:${lane.key}`, lane.color, lane.label, lane.width, lane.height, lane.x, lane.y, "band-status-lane", { statusGroup: lane.key, count: lane.count }),
    decoration(`band-status-header:${lane.key}`, lane.color, lane.label, 1, 1, lane.headerX, lane.headerY, "band-header band-status-header", { statusGroup: lane.key, textWidth: `${Math.round(lane.labelWidth)}px` })
  ]);
  return [...statuses, ...lanes, ...records];
}

function bandPositions(view: BandView, statusLanes: boolean): Record<string, cytoscape.Position> {
  const layout = layoutBands(view, statusLanes);
  const positions: Record<string, cytoscape.Position> = { ...layout.positions };
  for (const lane of layout.lanes) {
    positions[`band-lane:${lane.key}`] = { x: lane.x, y: lane.y };
    positions[`band-header:${lane.key}`] = { x: lane.headerX, y: lane.headerY };
  }
  for (const lane of layout.statusLanes) {
    positions[`band-status-lane:${lane.key}`] = { x: lane.x, y: lane.y };
    positions[`band-status-header:${lane.key}`] = { x: lane.headerX, y: lane.headerY };
  }
  return positions;
}

function containerLayoutOptions(graph: Core, map: VisualContainerMap): cytoscape.LayoutOptions {
  const positions: Record<string, cytoscape.Position> = {};
  const columns = Math.max(1, Math.ceil(Math.sqrt(map.regions.length + graph.nodes().filter((node) => !node.isParent() && !node.parent().length && !node.hasClass("visual-container")).length)));
  let index = 0;
  let x = 0;
  let y = 0;
  let rowHeight = 0;
  const place = (ids: string[], lane = false) => {
    const innerColumns = lane ? ids.length : Math.min(3, Math.ceil(Math.sqrt(ids.length)));
    const width = Math.max(310, innerColumns * 160 + 80);
    const height = Math.max(150, Math.ceil(ids.length / innerColumns) * 100 + 100);
    ids.forEach((id, member) => {
      positions[id] = { x: x + 80 + (member % innerColumns) * 160, y: y + 80 + Math.floor(member / innerColumns) * 100 };
    });
    x += width + 80;
    rowHeight = Math.max(rowHeight, height);
    index += 1;
    if (index % columns === 0) {
      x = 0;
      y += rowHeight + 80;
      rowHeight = 0;
    }
  };
  for (const region of map.regions) {
    place(region.collapsed ? [region.id] : [region.anchorId, ...region.memberIds], region.renderAs === "lane");
  }
  for (const node of graph.nodes().filter((node) => !node.isParent() && !node.parent().length && !node.hasClass("visual-container"))) {
    place([node.id()]);
  }
  return { name: "preset", positions, fit: true, padding: 72, animate: false };
}

function layoutOptions(layoutMode: LayoutMode, snapshot: FlightDeckSnapshot, visualProjection: FlightDeckVisualProjection | null, graphView: GraphView, graph: Core): cytoscape.LayoutOptions {
  const base = {
    animate: false,
    fit: true,
    padding: 72
  };

  switch (layoutMode) {
    case "models":
      // Worked out here, not by Cytoscape: one pass over the records, whatever their links.
      return {
        ...base,
        name: "preset",
        positions: modelBlockLayout(
          graph.nodes().map((node) => ({ id: node.id(), group: String(node.data("group") ?? node.data("model")) })),
          graph.width() / Math.max(1, graph.height())
        ).positions
      };
    case "groups": {
      const orderedModels = orderedGroups(snapshot, visualProjection, graphView);
      return {
        ...base,
        name: "concentric",
        minNodeSpacing: 48,
        concentric: (node) => {
          const group = String(node.data("group") ?? node.data("model"));
          const index = orderedModels.indexOf(group);
          return index === -1 ? 0 : orderedModels.length - index;
        },
        levelWidth: () => 1
      };
    }
    case "hierarchy":
      return {
        ...base,
        padding: 96,
        name: "breadthfirst",
        directed: true,
        circle: false,
        avoidOverlap: true,
        nodeDimensionsIncludeLabels: false,
        spacingFactor: 2.15,
        grid: false,
        maximal: false,
        transform: (_node, position) => ({
          x: position.x * 0.48,
          y: position.y * 3.4
        })
      };
    case "circle":
      return {
        ...base,
        name: "circle",
        radius: Math.max(120, graphView === "schema" ? snapshot.nodeModels.length * 11 : snapshot.nodes.length * 7),
        spacingFactor: 1.15
      };
    case "grid":
      return {
        ...base,
        name: "grid",
        avoidOverlap: true,
        nodeDimensionsIncludeLabels: true,
        avoidOverlapPadding: 24,
        condense: false
      };
    case "force":
    default:
      return {
        ...base,
        name: "cose",
        boundingBox: { x1: 0, y1: 0, w: Math.max(1, graph.width() - 144) * 2, h: Math.max(1, graph.height() - 144) * 2 },
        nodeRepulsion: 36000,
        nodeOverlap: 22,
        idealEdgeLength: 210,
        edgeElasticity: 90,
        nestingFactor: 1.2,
        gravity: 0.05,
        numIter: 1600,
        componentSpacing: 185
      };
  }
}
