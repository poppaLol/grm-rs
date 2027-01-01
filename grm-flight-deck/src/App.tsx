import { FormEvent, lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, ChevronUp, Crosshair, LoaderCircle, PanelLeftClose, PanelLeftOpen, PanelRightClose, PanelRightOpen, Plug, Plus, Save, Trash2, Unplug, X } from "lucide-react";

import { executeQueryCommand, fetchFocus, fetchSecurityAuditStatus, fetchSecurityStatus, fetchSnapshot, fetchVisualProjection, fetchWorkspaceOverview } from "./api";
import {
  createFlightDeckGraphStore,
  DEFAULT_GRAPH_FILTER,
  focusIsShown,
  schemaFocusIsShown,
  useFlightDeckGraphStore
} from "./graphStore";
import { schemaFocusResponse, schemaNodeId } from "./schemaFocus";
import { directionLabel, focusTargets, readFocusBounds, sanitizeFocusBounds, writeFocusBounds, type FocusBounds, type FocusTarget } from "./focusEntry";
import { drawingDecision } from "./drawingBudget";
import { DrawingBudgetPanel } from "./DrawingBudgetPanel";
import { GraphCanvas } from "./GraphCanvas";
import { GraphErrorBoundary } from "./GraphErrorBoundary";
import { SummaryView } from "./SummaryView";
import { SelectionResizeHandle } from "./SelectionResizeHandle";
import { readRenderDimension, writeRenderDimension, type RenderDimension } from "./DimensionToggle";
import { colorForToken } from "./modelColors";
import { bandFieldOptions, bandModelOptions, resolveBandSettings, type BandSettingsOverlay } from "./orderedBands";
import {
  applyVisualProjectionOverlay,
  emptyVisualProjectionOverlay,
  overlayHasOverrides,
  readVisualProjectionOverlay,
  removeVisualProjectionOverlays,
  writeVisualProjectionOverlay,
  type VisualProjectionContainerOverlay,
  type VisualProjectionEdgeOverlay,
  type VisualProjectionNodeOverlay,
  type VisualProjectionOverlay
} from "./projectionOverlay";
import type {
  ConnectionSettings,
  FlightDeckSecurityAuditStatus,
  FlightDeckSecurityStatus,
  FlightDeckSnapshot,
  FlightDeckVisualProjection,
  FocusRequest,
  FocusState,
  GraphFilter,
  GraphView,
  QueryEvidence,
  QueryExecutionContext,
  SelectedGraphItem
} from "./types";

const graphStore = createFlightDeckGraphStore(window.localStorage);

// The connection and query bars can be hidden to give the graph more height; the choice is
// remembered.
export const CONNECTION_BAR_HIDDEN_STORAGE_KEY = "grm-flight-deck.connection-bar-hidden.v1";
export const QUERY_BAR_HIDDEN_STORAGE_KEY = "grm-flight-deck.query-bar-hidden.v1";

function readHidden(key: string): boolean {
  try {
    return window.localStorage.getItem(key) === "true";
  } catch {
    return false;
  }
}

function writeHidden(key: string, hidden: boolean) {
  try {
    window.localStorage.setItem(key, String(hidden));
  } catch {
    // Storage can be unavailable (private mode); the choice then lasts for this page only.
  }
}
// three.js is only fetched when someone switches the graph to 3D.
const Graph3DCanvas = lazy(() => import("./Graph3DCanvas"));
// The focus view is 3D only, and shares that chunk's three.js.
const FocusView3D = lazy(() => import("./FocusView3D"));

const PROJECTION_COLOR_OPTIONS = [
  "flight-deck-blue",
  "flight-deck-teal",
  "flight-deck-indigo",
  "flight-deck-green",
  "flight-deck-violet",
  "flight-deck-amber",
  "flight-deck-rose",
  "flight-deck-sky"
];

const NODE_SHAPE_OPTIONS = ["generated", "dot", "card", "hex", "diamond", "lane"];
const NODE_DETAIL_OPTIONS = ["generated", "compact", "standard", "rich"];
const NODE_ROLE_OPTIONS = ["generated", "anchor", "context", "evidence", "decision", "risk", "actor", "object", "process"];
const EDGE_STYLE_OPTIONS = ["generated", "directed", "dependency", "evidence", "warning"];
const EDGE_DIRECTION_OPTIONS = ["generated", "normal", "strong", "muted"];
const EDGE_WEIGHT_OPTIONS = ["generated", "fine", "normal", "strong"];
const EDGE_LINE_OPTIONS = ["generated", "solid", "dashed", "dotted"];
const EDGE_LABEL_OPTIONS = ["generated", "hidden", "self-loops", "always"];
const CONTAINER_RENDER_OPTIONS = ["generated", "region", "card", "lane", "section"];
const CONTAINER_COLLAPSE_OPTIONS = ["generated", "expanded", "collapsed"];
const LAYOUT_STYLE_OPTIONS = ["generated", "force", "models", "groups", "hierarchy", "circle", "grid"];

function SchemaList({
  title,
  models,
  projection,
  onSelect,
  selected
}: {
  title: string;
  models: string[];
  projection: FlightDeckVisualProjection | null;
  /** When set, each entry is a button that selects that model, as clicking its card does. */
  onSelect?: (model: string) => void;
  /** The model selected now, if it is one of these. */
  selected?: string | null;
}) {
  return (
    <section className="schema-list-section">
      <h3>{title}</h3>
      <ul className="model-list">
        {models.map((model) => {
          const label = nodeProjection(projection, model)?.label ?? edgeProjection(projection, model)?.label ?? model;
          const entry = (
            <>
              <span
                className="model-swatch"
                style={{ backgroundColor: colorForToken(nodeProjection(projection, model)?.colorToken, model) }}
              />
              <span>{label}</span>
            </>
          );
          return (
            <li key={model}>
              {onSelect
                ? <button type="button" className="model-list-button" aria-pressed={selected === model} title={`Select the model ${model}`} onClick={() => onSelect(model)}>{entry}</button>
                : entry}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/**
 * Stands where the graph would be while the workspace's records are not loaded: connecting
 * loads the schema and counts only, and the records follow when a view that draws them opens.
 */
function RecordsPending({ status, error, onRetry }: { status: "none" | "loading" | "ready" | "failed"; error: string; onRetry: () => void }) {
  return (
    <section className="graph-shell records-pending" aria-label="Records" data-testid="records-pending" data-status={status}>
      {status === "failed" ? (
        <div className="records-pending-body" role="alert">
          <p>The records could not be loaded: {error}</p>
          <button type="button" onClick={onRetry}>Try again</button>
        </div>
      ) : (
        <div className="records-pending-body" role="status">
          {status === "loading" && <span className="spinner" aria-hidden="true" />}
          <p>{status === "loading" ? "Loading records" : "The records are loaded when this view is shown."}</p>
        </div>
      )}
    </section>
  );
}

function ProjectionPanel({
  projection,
  snapshot,
  graphView
}: {
  projection: FlightDeckVisualProjection | null;
  snapshot: FlightDeckSnapshot | null;
  graphView: GraphView;
}) {
  const activeLayout = graphView === "schema" ? projection?.schemaLayout : projection?.dataLayout;

  return (
    <section className={`projection-panel ${projection ? "available" : "missing"}`} aria-label="Visual projection">
      <div className="projection-panel-heading">
        <h2>Projection</h2>
        <span>{projection ? projectionSourceLabel(projection) : "fallback"}</span>
      </div>
      {projection ? (
        <>
          <p className="projection-note">Generated visual guidance; workspace data remains canonical.</p>
          <dl>
            <dt>From</dt>
            <dd>{projection.provenance.generatedFrom}</dd>
            <dt>Scope</dt>
            <dd>{projection.nodeModels.length} node models / {projection.edgeModels.length} edge models</dd>
            <dt>Layout</dt>
            <dd>{activeLayout?.layoutToken ?? "default"}</dd>
            <dt>Group by</dt>
            <dd>{activeLayout?.groupBy ?? "model"}</dd>
            <dt>Limit</dt>
            <dd>{projection.provenance.modelLimit}</dd>
          </dl>
        </>
      ) : (
        <p className="projection-note">
          No projection hints loaded; using snapshot labels, local colors, and default layouts.
        </p>
      )}
      {snapshot && (
        <div className="snapshot-evidence">
          <p className="projection-footnote">
            Loaded snapshot: {snapshot.source}, {snapshot.nodes.length} nodes / {snapshot.edges.length} edges.
          </p>
          {snapshot.summary && (
            <dl>
              <dt>Workspace</dt>
              <dd>{snapshot.summary.workspace}</dd>
              <dt>Backend</dt>
              <dd>{snapshot.summary.backend}</dd>
              <dt>Full graph</dt>
              <dd>{snapshot.summary.fullWorkspace.nodeCount} nodes / {snapshot.summary.fullWorkspace.edgeCount} relationships</dd>
              <dt>Loaded</dt>
              <dd>{snapshot.summary.loadedSnapshot.nodeCount} nodes / {snapshot.summary.loadedSnapshot.edgeCount} relationships</dd>
              <dt>Bound</dt>
              <dd>{snapshot.summary.completeness.modelLimit} per model</dd>
              <dt>Complete</dt>
              <dd>{snapshot.summary.completeness.complete ? "yes" : "bounded"}</dd>
            </dl>
          )}
          {snapshot.summary?.completeness.reason && (
            <p className="projection-warning">{snapshot.summary.completeness.reason}</p>
          )}
        </div>
      )}
    </section>
  );
}

function projectionSourceLabel(projection: FlightDeckVisualProjection): string {
  switch (projection.provenance.source) {
    case "generated_default":
      return "generated";
    case "fixture_default":
      return "fixture";
    default:
      return "unknown";
  }
}

function ProjectionOverlayControls({
  projection,
  snapshot,
  overlay,
  onOverlayChange,
  onReset
}: {
  projection: FlightDeckVisualProjection | null;
  snapshot: FlightDeckSnapshot | null;
  overlay: VisualProjectionOverlay;
  onOverlayChange: (overlay: VisualProjectionOverlay) => void;
  onReset: () => void;
}) {
  const [selectedNodeModel, setSelectedNodeModel] = useState("");
  const [selectedEdgeModel, setSelectedEdgeModel] = useState("");
  const nodeModels = projection?.nodeModels ?? [];
  const edgeModels = projection?.edgeModels ?? [];
  const activeNode = nodeModels.find((model) => model.model === selectedNodeModel) ?? nodeModels[0] ?? null;
  const activeEdge = edgeModels.find((model) => model.model === selectedEdgeModel) ?? edgeModels[0] ?? null;
  const activeNodeOverride = activeNode ? overlay.nodeModels[activeNode.model] ?? {} : {};
  const activeEdgeOverride = activeEdge ? overlay.edgeModels[activeEdge.model] ?? {} : {};
  const containerKey = activeEdge ? containerKeyFor(activeEdge.model) : "default-container";
  const activeContainer = overlay.containers[containerKey] ?? {};

  useEffect(() => {
    if (!activeNode) {
      setSelectedNodeModel("");
      return;
    }
    if (!nodeModels.some((model) => model.model === selectedNodeModel)) {
      setSelectedNodeModel(activeNode.model);
    }
  }, [activeNode, nodeModels, selectedNodeModel]);

  useEffect(() => {
    if (!activeEdge) {
      setSelectedEdgeModel("");
      return;
    }
    if (!edgeModels.some((model) => model.model === selectedEdgeModel)) {
      setSelectedEdgeModel(activeEdge.model);
    }
  }, [activeEdge, edgeModels, selectedEdgeModel]);

  const updateNode = (patch: VisualProjectionNodeOverlay) => {
    if (!activeNode) {
      return;
    }
    onOverlayChange({
      ...overlay,
      nodeModels: compactRecord({
        ...overlay.nodeModels,
        [activeNode.model]: {
          ...activeNodeOverride,
          ...patch
        }
      })
    });
  };

  const updateEdge = (patch: VisualProjectionEdgeOverlay) => {
    if (!activeEdge) {
      return;
    }
    onOverlayChange({
      ...overlay,
      edgeModels: compactRecord({
        ...overlay.edgeModels,
        [activeEdge.model]: {
          ...activeEdgeOverride,
          ...patch
        }
      })
    });
  };

  const updateContainer = (patch: VisualProjectionContainerOverlay) => {
    if (!activeEdge) {
      return;
    }
    onOverlayChange({
      ...overlay,
      containers: compactRecord({
        ...overlay.containers,
        [containerKey]: {
          parentModel: activeEdge.fromModel,
          childModel: activeEdge.toModel,
          viaEdgeModel: activeEdge.model,
          ...activeContainer,
          ...patch
        }
      })
    });
  };

  return (
    <section className="visual-design-space" aria-label="Visual Design Space">
      <div className="projection-panel-heading">
        <h2>Design</h2>
        <span>{overlayHasOverrides(overlay) ? "custom" : "default"}</span>
      </div>
      <p className="projection-note">Browser-local advisory design intent layered over generated projection defaults.</p>

      <section className="design-space-section" aria-label="Node Setup">
        <div className="design-section-heading">
          <h3>Node Setup</h3>
          <span>models as marks</span>
        </div>
        <label>
          Node model
          <select value={activeNode?.model ?? ""} onChange={(event) => setSelectedNodeModel(event.target.value)} disabled={!activeNode}>
            {nodeModels.map((model) => (
              <option value={model.model} key={model.model}>{model.model}</option>
            ))}
          </select>
        </label>
        <div className="design-grid two">
          <label>
            Display name
            <input value={activeNodeOverride.label ?? ""} onChange={(event) => updateNode({ label: event.target.value })} placeholder={activeNode?.label ?? "generated label"} disabled={!activeNode} />
          </label>
          <label>
            Colour
            <select value={activeNodeOverride.colorToken ?? ""} onChange={(event) => updateNode({ colorToken: event.target.value })} disabled={!activeNode}>
              <option value="">Generated</option>
              {PROJECTION_COLOR_OPTIONS.map((token) => (
                <option value={token} key={token}>{token.replace("flight-deck-", "")}</option>
              ))}
            </select>
          </label>
          <label>
            Glyph / shape
            <select value={activeNodeOverride.shape ?? "generated"} onChange={(event) => updateNode({ shape: event.target.value })} disabled={!activeNode}>
              {NODE_SHAPE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Detail density
            <select value={activeNodeOverride.detailDensity ?? "generated"} onChange={(event) => updateNode({ detailDensity: event.target.value })} disabled={!activeNode}>
              {NODE_DETAIL_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Visual role
            <select value={activeNodeOverride.visualRole ?? "generated"} onChange={(event) => updateNode({ visualRole: event.target.value })} disabled={!activeNode}>
              {NODE_ROLE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Group / lane
            <input value={activeNodeOverride.group ?? ""} onChange={(event) => updateNode({ group: event.target.value })} placeholder={activeNode?.group ?? "generated group"} disabled={!activeNode} />
          </label>
        </div>
      </section>

      <section className="design-space-section" aria-label="Edge Links">
        <div className="design-section-heading">
          <h3>Edge Links</h3>
          <span>relationships as strokes</span>
        </div>
        <label>
          Edge model
          <select value={activeEdge?.model ?? ""} onChange={(event) => setSelectedEdgeModel(event.target.value)} disabled={!activeEdge}>
            {edgeModels.map((model) => (
              <option value={model.model} key={`${model.model}:${model.fromModel}:${model.toModel}`}>{model.model}</option>
            ))}
          </select>
        </label>
        <div className="design-grid two">
          <label>
            Link label
            <input value={activeEdgeOverride.label ?? ""} onChange={(event) => updateEdge({ label: event.target.value })} placeholder={activeEdge?.label ?? "generated label"} disabled={!activeEdge} />
          </label>
          <label>
            Link style
            <select value={activeEdgeOverride.styleToken ?? "generated"} onChange={(event) => updateEdge({ styleToken: event.target.value })} disabled={!activeEdge}>
              {EDGE_STYLE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Direction emphasis
            <select value={activeEdgeOverride.directionEmphasis ?? "generated"} onChange={(event) => updateEdge({ directionEmphasis: event.target.value })} disabled={!activeEdge}>
              {EDGE_DIRECTION_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Line weight
            <select value={activeEdgeOverride.lineWeight ?? "generated"} onChange={(event) => updateEdge({ lineWeight: event.target.value })} disabled={!activeEdge}>
              {EDGE_WEIGHT_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Line style
            <select value={activeEdgeOverride.lineStyle ?? "generated"} onChange={(event) => updateEdge({ lineStyle: event.target.value })} disabled={!activeEdge}>
              {EDGE_LINE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Label visibility
            <select value={activeEdgeOverride.labelVisibility ?? "generated"} onChange={(event) => updateEdge({ labelVisibility: event.target.value })} disabled={!activeEdge}>
              {EDGE_LABEL_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
        </div>
      </section>

      <section className="design-space-section" aria-label="Containers">
        <div className="design-section-heading">
          <h3>Containers</h3>
          <span>visual only</span>
        </div>
        <p className="projection-note">Containment-like rendering is advisory and does not create canonical GRM containment.</p>
        <div className="design-grid two">
          <label>
            Containment source
            <select value={activeEdge?.model ?? ""} onChange={(event) => setSelectedEdgeModel(event.target.value)} disabled={!activeEdge}>
              {edgeModels.map((model) => (
                <option value={model.model} key={`container:${model.model}:${model.fromModel}:${model.toModel}`}>{model.fromModel} {"->"} {model.toModel}</option>
              ))}
            </select>
          </label>
          <label>
            Render as
            <select value={activeContainer.renderAs ?? "generated"} onChange={(event) => updateContainer({ renderAs: event.target.value })} disabled={!activeEdge}>
              {CONTAINER_RENDER_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Collapse affordance
            <select value={activeContainer.collapse ?? "generated"} onChange={(event) => updateContainer({ collapse: event.target.value })} disabled={!activeEdge}>
              {CONTAINER_COLLAPSE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
            </select>
          </label>
          <label>
            Style token
            <input value={activeContainer.styleToken ?? ""} onChange={(event) => updateContainer({ styleToken: event.target.value })} placeholder="warning-lane, roadmap-section" disabled={!activeEdge} />
          </label>
        </div>
      </section>

      <section className="design-space-section" aria-label="Layout Mode">
        <div className="design-section-heading">
          <h3>Layout Mode</h3>
          <span>map strategy</span>
        </div>
        <div className="layout-choice-row" role="group" aria-label="Visual layout strategy">
          <button type="button" className={(overlay.layout.mode ?? "edge-network") === "edge-network" ? "active" : ""} onClick={() => onOverlayChange({ ...overlay, layout: { ...overlay.layout, mode: "edge-network" } })}>
            Edge-network
          </button>
          <button type="button" className={overlay.layout.mode === "container-map" ? "active" : ""} onClick={() => onOverlayChange({ ...overlay, layout: { ...overlay.layout, mode: "container-map" } })}>
            Container/map
          </button>
          <button type="button" className={overlay.layout.mode === "bands" ? "active" : ""} onClick={() => onOverlayChange({ ...overlay, layout: { ...overlay.layout, mode: "bands" } })}>
            Ordered bands
          </button>
        </div>
        <label>
          Layout style
          <select value={overlay.layout.style ?? "generated"} onChange={(event) => onOverlayChange({ ...overlay, layout: { ...overlay.layout, style: event.target.value } })}>
            {LAYOUT_STYLE_OPTIONS.map((option) => <option value={option} key={option}>{option}</option>)}
          </select>
        </label>
      </section>

      <BandControls
        snapshot={snapshot}
        bands={overlay.bands}
        active={overlay.layout.mode === "bands"}
        onChange={(bands) => onOverlayChange({ ...overlay, bands })}
      />

      <button type="button" className="reset-design-button" onClick={onReset} disabled={!overlayHasOverrides(overlay)}>
        Reset to generated defaults
      </button>
    </section>
  );
}

// Ordered bands: one model's records, one band per value of a field, in order. The same
// settings drive the 2D lanes and the 3D boxes.
function BandControls({
  snapshot,
  bands,
  active,
  onChange
}: {
  snapshot: FlightDeckSnapshot | null;
  bands: BandSettingsOverlay;
  active: boolean;
  onChange: (bands: BandSettingsOverlay) => void;
}) {
  const models = snapshot ? bandModelOptions(snapshot) : [];
  const fields = snapshot && bands.model ? bandFieldOptions(snapshot, bands.model) : [];
  const resolved = snapshot ? resolveBandSettings(bands, snapshot) : null;
  const update = (patch: BandSettingsOverlay) => onChange(Object.fromEntries(
    Object.entries({ ...bands, ...patch }).filter(([, value]) => typeof value === "string" && value !== "")
  ) as BandSettingsOverlay);
  return (
    <section className="design-space-section" aria-label="Ordered Bands">
      <div className="design-section-heading">
        <h3>Ordered Bands</h3>
        <span>{active ? (resolved ? "in use" : "choose a model and field") : "used by Ordered bands"}</span>
      </div>
      <div className="design-grid two">
        <label>
          Band model
          <select aria-label="Band model" value={bands.model ?? ""} onChange={(event) => update({ model: event.target.value, field: "", statusField: "" })} disabled={!snapshot}>
            <option value="">Choose a model</option>
            {models.map((model) => <option value={model} key={model}>{model}</option>)}
          </select>
        </label>
        <label>
          Order by
          <select aria-label="Order bands by" value={bands.field ?? ""} onChange={(event) => update({ field: event.target.value })} disabled={fields.length === 0}>
            <option value="">Choose a field</option>
            {fields.map((field) => <option value={field.name} key={field.name}>{field.name}{field.valueType ? ` (${field.valueType})` : ""}</option>)}
          </select>
        </label>
        <label>
          Status field
          <select aria-label="Band status field" value={resolved?.statusField ?? bands.statusField ?? ""} onChange={(event) => update({ statusField: event.target.value })} disabled={fields.length === 0}>
            <option value="">None</option>
            {fields.map((field) => <option value={field.name} key={field.name}>{field.name}</option>)}
          </select>
        </label>
        <label>
          Completed and parked
          <select aria-label="Completed and parked bands" value={bands.grouping ?? "show"} onChange={(event) => update({ grouping: event.target.value })} disabled={fields.length === 0}>
            <option value="show">First and last bands</option>
            <option value="hide">Hidden</option>
            <option value="off">Not grouped</option>
          </select>
        </label>
        <label>
          Other records
          <select aria-label="Other records in bands" value={bands.others ?? "hide"} onChange={(event) => update({ others: event.target.value })}>
            <option value="hide">Hidden</option>
            <option value="show">In a last band</option>
          </select>
        </label>
        <label>
          Orientation
          <select aria-label="Band orientation" value={bands.orientation ?? "columns"} onChange={(event) => update({ orientation: event.target.value })}>
            <option value="columns">Left to right</option>
            <option value="rows">Top to bottom</option>
          </select>
        </label>
      </div>
      <p className="projection-note">Children go inside a record's card through a container rule from the band model. Links between records are drawn as usual. The status field also feeds the status lanes (2D) and status floors (3D), switched on from the graph toolbar.</p>
    </section>
  );
}

function containerKeyFor(edgeModel: string): string {
  return `edge:${edgeModel}`;
}

function compactRecord<T extends object>(record: Record<string, T>): Record<string, T> {
  return Object.fromEntries(
    Object.entries(record).filter(([, value]) =>
      Object.values(value as Record<string, unknown>).some((item) => typeof item === "string" && item.trim() !== "" && item !== "generated")
    )
  );
}

function SelectionPanel({
  selected,
  projection,
  open,
  onOpenChange,
  focus
}: {
  selected: SelectedGraphItem | null;
  projection: FlightDeckVisualProjection | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** When set, what is selected can be made the root of the focus view from here. */
  focus?: SelectionFocus;
}) {
  if (!selected || !open) {
    return null;
  }

  const hint = selected.kind === "node"
    ? nodeProjection(projection, selected.model)
    : edgeProjection(projection, selected.model);
  const orderedProps = orderProps(selected.props, hint?.detailFields ?? []);
  const entries = Object.entries(orderedProps);

  return (
    <>
    <SelectionResizeHandle controls="selection-details" />
    <aside id="selection-details" className="panel inspector open" aria-label="Selection">
      <div className="panel-heading-row">
        <div>
          <h2>{selected.label}</h2>
          <p className="kind">{selected.kind} / {hint?.label ?? selected.model}</p>
        </div>
        <button
          type="button"
          className="icon-button"
          onClick={() => onOpenChange(false)}
          aria-label="Collapse selection details"
          title="Collapse selection details"
          aria-expanded={true}
          aria-controls="selection-details"
        >
          <PanelRightClose size={18} aria-hidden="true" />
        </button>
      </div>
      {focus && <FocusActions focus={focus} />}
      {entries.length > 0 ? (
        <dl className="selection-fields">
          {entries.map(([field, value]) => (
            <div key={field}>
              <dt>{field}</dt>
              <dd>{displayJsonValue(value)}</dd>
            </div>
          ))}
        </dl>
      ) : (
        <p className="muted">No properties are available for this item.</p>
      )}
    </aside>
    </>
  );
}

/** What the selection panel needs to offer the focus view for what is selected. */
interface SelectionFocus {
  /** The selected record, or the record at each end of a selected link. */
  targets: FocusTarget[];
  /** The direction last used, which the main action uses again. */
  incoming: boolean;
  onFocus: (target: FocusTarget, incoming: boolean) => void;
  /** What the focus view is on now, as "model:id". */
  focused?: string;
  /** What is being offered: a record and its tree, or (in the Schema view) a model and the models it links to and from. */
  subject: "record" | "model";
}

const DIRECTION_WORDS = { out: "links out only", both: "links out and in" };

// One row per record that can be focused on: the main action focuses with the direction last
// used, and the button beside it with the other one.
function FocusActions({ focus }: { focus: SelectionFocus }) {
  if (focus.targets.length === 0) return null;
  const model = focus.subject === "model";
  return (
    <div className="focus-actions" role="group" aria-label={model ? "Schema focus" : "Focus view"}>
      {focus.targets.map((target) => {
        if (target.role === "self" && focus.focused === `${target.model}:${target.id}`) {
          return <p className="muted focus-here" key={target.role}>{model ? "The schema focus is on this model." : "The focus view is on this record."}</p>;
        }
        const text = target.role === "self" ? `Focus on this ${focus.subject}` : target.role === "from" ? "Focus on source" : "Focus on target";
        const name = `${text}: ${target.label}`;
        const words = (incoming: boolean) => incoming ? DIRECTION_WORDS.both : DIRECTION_WORDS.out;
        // The other direction, named as the focus view's own switch names it.
        const alternative = focus.incoming ? "Out only" : directionLabel(true);
        return (
          <div className="focus-action" key={target.role}>
            <button
              type="button"
              className="focus-button"
              onClick={() => focus.onFocus(target, focus.incoming)}
              aria-label={`${name}, ${words(focus.incoming)}`}
              title={model
                ? `Show this model and the models it links to and from, taken from the schema, following ${words(focus.incoming)}`
                : `Show this record and what hangs off it as a tree, following ${words(focus.incoming)}`}
            >
              <Crosshair size={16} aria-hidden="true" />
              <span className="focus-button-text">
                <span>{text}</span>
                {target.role !== "self" && <span className="focus-button-record">{target.label}</span>}
                <span className="focus-button-bounds">{words(focus.incoming)}</span>
              </span>
            </button>
            <button
              type="button"
              className="secondary-button focus-alt-button"
              onClick={() => focus.onFocus(target, !focus.incoming)}
              aria-label={`${alternative}: focus on ${target.role === "self" ? "" : target.role === "from" ? "source " : "target "}${target.label}`}
              title={`Focus following ${words(!focus.incoming)} instead`}
            >
              {alternative}
            </button>
          </div>
        );
      })}
    </div>
  );
}

function EventStreamPanel({
  auditStatus,
  events
}: {
  auditStatus: FlightDeckSecurityAuditStatus | null;
  events: ReturnType<typeof graphStore.getState>["events"];
}) {
  const [auditFilter, setAuditFilter] = useState("");
  const needle = auditFilter.trim().toLowerCase();
  const serviceEvents = (auditStatus?.recentEvents ?? []).filter((event) => auditRecordMatches(event, needle));
  const localEvents = events.filter((event) => auditRecordMatches(event, needle));

  return (
    <section className="audit-panel" aria-label="Execution events">
      <div className="audit-toolbar">
        <div>
          <h2>Audit</h2>
          <p className="muted">Service-authored audit evidence and bounded local UI observations.</p>
        </div>
        <label className="audit-search">
          Audit search
          <input
            value={auditFilter}
            onChange={(event) => setAuditFilter(event.target.value)}
            placeholder="principal, workspace, outcome, operation"
          />
        </label>
      </div>
      {auditStatus && (
        <div className={`audit-status ${auditStatus.auditMode} ${auditStatus.sinkHealth}`}>
          <div>
            <span>{securityProfileLabel(auditStatus.securityProfile)}</span>
            <strong>{auditModeLabel(auditStatus.auditMode)}</strong>
          </div>
          <dl>
            <dt>Sink</dt>
            <dd>{auditStatus.sinkHealth}</dd>
            <dt>Mandatory</dt>
            <dd>{auditStatus.mandatoryAuditAvailable ? "available" : "not available"}</dd>
            <dt>Retained</dt>
            <dd>{auditStatus.retainedEventCount} events / max {auditStatus.retentionMaxEvents}</dd>
            <dt>Recovery</dt>
            <dd>{auditStatus.lastRecoveryStatusCode ?? "unknown"}</dd>
          </dl>
        </div>
      )}
      {serviceEvents.length ? (
        <ol className="audit-list service-audit-list">
          {serviceEvents.map((event) => (
            <li className={`audit-item ${event.decision}`} key={`${event.requestId}-${event.serviceSequence}`}>
              <div>
                <span>{event.stage}</span>
                <strong>{event.decision}</strong>
              </div>
              <p>{event.operationFamily ?? event.reasonCode ?? "service audit event"}</p>
              <dl>
                <dt>Principal</dt>
                <dd>{event.principal ? `${event.principal.issuer}/${event.principal.subject}` : "none"}</dd>
                <dt>Workspace</dt>
                <dd>{event.workspace ?? "service"}</dd>
                <dt>Outcomes</dt>
                <dd>{event.runtimeOutcome} / {event.durabilityOutcome} / {event.deliveryOutcome}</dd>
              </dl>
            </li>
          ))}
        </ol>
      ) : (
        <p className="muted">No service-authored audit events match this profile and filter.</p>
      )}
      <ol className="audit-list">
        {localEvents.map((event) => (
          <li className={`audit-item ${event.kind}`} key={event.id}>
            <div>
              <span>{event.kind}</span>
              <strong>{event.status}</strong>
            </div>
            <p>{event.operationSummary ?? event.label}</p>
            <dl>
              <dt>Context</dt>
              <dd>{event.securityContext ?? "local UI event buffer"}</dd>
              <dt>Workspace</dt>
              <dd>{event.workspace ?? "not loaded"}</dd>
              <dt>Outcome</dt>
              <dd>{event.resultState ?? event.label}</dd>
            </dl>
          </li>
        ))}
      </ol>
    </section>
  );
}


function auditRecordMatches(record: unknown, needle: string): boolean {
  if (!needle) {
    return true;
  }
  return String(JSON.stringify(record) ?? "").toLowerCase().includes(needle);
}


function nodeProjection(projection: FlightDeckVisualProjection | null, model: string) {
  return projection?.nodeModels.find((hint) => hint.model === model) ?? null;
}

function edgeProjection(projection: FlightDeckVisualProjection | null, model: string) {
  return projection?.edgeModels.find((hint) => hint.model === model) ?? null;
}

function orderProps(props: SelectedGraphItem["props"], detailFields: string[]) {
  const ordered: SelectedGraphItem["props"] = {};
  for (const field of detailFields) {
    if (Object.prototype.hasOwnProperty.call(props, field)) {
      ordered[field] = props[field];
    }
  }
  for (const [key, value] of Object.entries(props)) {
    if (!Object.prototype.hasOwnProperty.call(ordered, key)) {
      ordered[key] = value;
    }
  }
  return ordered;
}

function displayJsonValue(value: SelectedGraphItem["props"][string]): string {
  if (value === null) {
    return "null";
  }
  if (Array.isArray(value) || typeof value === "object") {
    return JSON.stringify(value);
  }
  return String(value);
}

function auditModeLabel(mode: FlightDeckSecurityAuditStatus["auditMode"]): string {
  switch (mode) {
    case "mandatory":
      return "Mandatory audit";
    case "best_effort":
      return "Best-effort audit";
    case "unavailable":
      return "Audit unavailable";
    case "not_applicable":
      return "Audit not applicable";
    default:
      return "Audit unknown";
  }
}

function QueryInsightPanels({
  explainVisible,
  profileVisible,
  snapshot,
  visibleSnapshot,
  filter,
  graphView,
  lastExecutedQuery,
  queryEvidence
}: {
  explainVisible: boolean;
  profileVisible: boolean;
  snapshot: FlightDeckSnapshot | null;
  visibleSnapshot: FlightDeckSnapshot | null;
  filter: GraphFilter;
  graphView: GraphView;
  lastExecutedQuery: QueryExecutionContext | null;
  queryEvidence: QueryEvidence | null;
}) {
  if (!explainVisible && !profileVisible) {
    return null;
  }

  const serviceRows = metricNumber(queryEvidence?.rowCount);
  const elapsedMicros = metricNumber(queryEvidence?.elapsedMicros);

  return (
    <aside className="query-insights" aria-label="Query explain and profile">
      {explainVisible && (
        <section className="insight-panel">
          <h2>Explain</h2>
          <p className="muted">{evidenceLabel(queryEvidence, "explain")}</p>
          <dl>
            <dt>Operation</dt>
            <dd>{lastExecutedQuery?.queryShape ?? (graphView === "schema" ? "schema projection" : "bounded snapshot filter")}</dd>
            <dt>Workspace</dt>
            <dd>{lastExecutedQuery?.workspace ?? snapshot?.workspace ?? "not loaded"}</dd>
            <dt>Source</dt>
            <dd>{sourceSummary(snapshot, queryEvidence)}</dd>
            <dt>Model scope</dt>
            <dd>{graphView === "schema" ? "schema catalogue" : filter.model || "all models"}</dd>
            <dt>Predicates</dt>
            <dd>{lastExecutedQuery?.commandText || (graphView === "schema" ? "not applied to schema view" : predicateSummary(filter))}</dd>
            <dt>Result shape</dt>
            <dd>{resultShapeSummary(snapshot, visibleSnapshot, graphView, lastExecutedQuery)}</dd>
            <dt>Capability</dt>
            <dd>{queryEvidence?.provenance === "service" ? queryEvidence.planKind ?? "service evidence" : graphView === "schema" ? "local schema projection" : "local summary only"}</dd>
            {queryEvidence?.steps?.length ? (
              <>
                <dt>Steps</dt>
                <dd>{queryEvidence.steps.join(" / ")}</dd>
              </>
            ) : null}
            {queryEvidence?.indexes?.length ? (
              <>
                <dt>Indexes</dt>
                <dd>{queryEvidence.indexes.join(", ")}</dd>
              </>
            ) : null}
          </dl>
        </section>
      )}
      {profileVisible && (
        <section className="insight-panel">
          <h2>Profile</h2>
          <p className="muted">{evidenceLabel(queryEvidence, "profile")}</p>
          <dl>
            <dt>Source rows</dt>
            <dd>{sourceRowsSummary(snapshot, graphView, lastExecutedQuery)}</dd>
            <dt>Full workspace</dt>
            <dd>{fullWorkspaceSummary(snapshot)}</dd>
            <dt>Visible rows</dt>
            <dd>{resultShapeSummary(snapshot, visibleSnapshot, graphView, lastExecutedQuery)}</dd>
            {queryEvidence?.provenance === "service" && (
              <>
                <dt>Service rows</dt>
                <dd>{serviceRows ?? "not reported"}</dd>
                <dt>Elapsed</dt>
                <dd>{elapsedMicros === null ? "not reported" : `${elapsedMicros} us`}</dd>
              </>
            )}
            <dt>Limit</dt>
            <dd>{lastExecutedQuery?.limit ?? snapshot?.modelLimit ?? "none"}</dd>
            <dt>Omitted edges</dt>
            <dd>{lastExecutedQuery?.omittedEdges ?? visibleSnapshot?.omittedEdges ?? 0}</dd>
            <dt>Partial</dt>
            <dd>{lastExecutedQuery?.partialReason ?? visibleSnapshot?.partialReason ?? snapshot?.summary?.completeness.reason ?? "no"}</dd>
          </dl>
        </section>
      )}
    </aside>
  );
}

function metricNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function evidenceLabel(evidence: QueryEvidence | null, panel: "explain" | "profile"): string {
  if (evidence?.provenance === "service") {
    return `Service/runtime ${panel} evidence.`;
  }
  if (evidence?.provenance === "unsupported") {
    return evidence.unsupportedReason ?? "Unsupported query shape.";
  }
  return panel === "explain"
    ? "Local view summary, not a service planner result."
    : "Local row counts from the current visible snapshot.";
}

function sourceSummary(snapshot: FlightDeckSnapshot | null, evidence: QueryEvidence | null): string {
  if (evidence?.provenance === "service") {
    return "typed service/runtime query";
  }
  return snapshot?.source === "service" ? "service snapshot, client-side summary" : "fixture/client-side summary";
}

function SecurityStatusPanel({ status }: { status: FlightDeckSecurityStatus | null }) {
  if (!status) {
    return null;
  }

  return (
    <span className={`security-status ${status.securityProfile}`}>
      <strong>{securityProfileLabel(status.securityProfile)}</strong>
      <span>{identityLabel(status)}</span>
      {status.policyVersion && <span>{status.policyVersion}</span>}
    </span>
  );
}

function securityProfileLabel(profile: FlightDeckSecurityStatus["securityProfile"]): string {
  switch (profile) {
    case "anonymous_local":
      return "Anonymous local";
    case "docker_local_insecure":
      return "Docker local insecure";
    case "secured":
      return "Secured";
    case "fixture":
      return "Fixture";
    default:
      return "Unknown";
  }
}

function identityLabel(status: FlightDeckSecurityStatus): string {
  if (status.principal) {
    const method = status.authenticationMethod ? ` via ${status.authenticationMethod}` : "";
    return `${status.principal.issuer}/${status.principal.subject}${method}`;
  }
  switch (status.identityStatus) {
    case "anonymous_local":
      return "anonymous local";
    case "docker_local_insecure":
      return "no application principal";
    case "fixture":
      return "fixture data";
    default:
      return "no authenticated principal";
  }
}

function predicateSummary(filter: GraphFilter): string {
  const predicates = [
    filter.text.trim() ? `text contains ${filter.text.trim()}` : "",
    filter.propertyKey.trim() ? `${filter.propertyKey.trim()} contains ${filter.propertyValue.trim() || "*"}` : ""
  ].filter(Boolean);

  return predicates.length > 0 ? predicates.join(", ") : "none";
}

function resultShapeSummary(
  snapshot: FlightDeckSnapshot | null,
  visibleSnapshot: FlightDeckSnapshot | null,
  graphView: GraphView,
  lastExecutedQuery: QueryExecutionContext | null
): string {
  if (lastExecutedQuery) {
    return graphView === "schema"
      ? `${lastExecutedQuery.visibleNodes} models / ${lastExecutedQuery.visibleEdges} schema edges`
      : `${lastExecutedQuery.visibleNodes} nodes / ${lastExecutedQuery.visibleEdges} edges`;
  }
  if (!snapshot) {
    return "none";
  }
  if (graphView === "schema") {
    return `${snapshot.nodeModels.length} models / ${schemaEdgeCount(snapshot)} schema edges`;
  }
  return visibleSnapshot ? `${visibleSnapshot.nodes.length} nodes / ${visibleSnapshot.edges.length} edges` : "none";
}

function sourceRowsSummary(
  snapshot: FlightDeckSnapshot | null,
  graphView: GraphView,
  lastExecutedQuery: QueryExecutionContext | null
): string {
  if (lastExecutedQuery) {
    return graphView === "schema"
      ? `${lastExecutedQuery.sourceNodes} models / ${lastExecutedQuery.sourceEdges} schema edges`
      : `${lastExecutedQuery.sourceNodes} nodes / ${lastExecutedQuery.sourceEdges} edges`;
  }
  if (!snapshot) {
    return "none";
  }
  return graphView === "schema"
    ? `${snapshot.nodeModels.length} models / ${schemaEdgeCount(snapshot)} schema edges`
    : `${snapshot.nodes.length} nodes / ${snapshot.edges.length} edges`;
}

function fullWorkspaceSummary(snapshot: FlightDeckSnapshot | null): string {
  const full = snapshot?.summary?.fullWorkspace;
  return full ? `${full.nodeCount} nodes / ${full.edgeCount} relationships` : "not reported";
}

function schemaEdgeCount(snapshot: FlightDeckSnapshot): number {
  return snapshot.schemaEdges?.length ?? snapshot.edgeModels.length;
}

function schemaFilteredSnapshot(
  snapshot: FlightDeckSnapshot | null,
  filter: string
): FlightDeckSnapshot | null {
  if (!snapshot) {
    return null;
  }
  const needle = filter.trim().toLowerCase();
  if (!needle) {
    return snapshot;
  }

  const schemaNodeModels = snapshot.schemaNodeModels ?? snapshot.nodeModels.map((name) => ({
    name,
    idField: "id",
    fields: []
  }));
  const schemaEdgeModels = snapshot.schemaEdgeModels ?? snapshot.schemaEdges?.map((edge) => ({
    name: edge.model,
    fromModel: edge.fromModel,
    toModel: edge.toModel,
    idField: "id",
    fields: []
  })) ?? [];
  const matchingNodeNames = new Set(
    schemaNodeModels
      .filter((model) => schemaModelMatches(`${model.name} ${model.idField}`, model.fields, needle))
      .map((model) => model.name)
  );
  const matchingEdgeModels = schemaEdgeModels.filter((model) =>
    schemaModelMatches(`${model.name} ${model.fromModel} ${model.toModel} ${model.idField}`, model.fields, needle)
  );

  for (const edge of matchingEdgeModels) {
    matchingNodeNames.add(edge.fromModel);
    matchingNodeNames.add(edge.toModel);
  }

  const schemaEdges = (snapshot.schemaEdges ?? matchingEdgeModels.map((model) => ({
    model: model.name,
    fromModel: model.fromModel,
    toModel: model.toModel
  }))).filter((edge) =>
    matchingNodeNames.has(edge.fromModel) &&
    matchingNodeNames.has(edge.toModel) &&
    (matchingEdgeModels.some((model) => model.name === edge.model) ||
      edge.model.toLowerCase().includes(needle) ||
      edge.fromModel.toLowerCase().includes(needle) ||
      edge.toModel.toLowerCase().includes(needle))
  );

  return {
    ...snapshot,
    nodeModels: schemaNodeModels
      .filter((model) => matchingNodeNames.has(model.name))
      .map((model) => model.name),
    edgeModels: schemaEdges.map((edge) => edge.model),
    schemaNodeModels: schemaNodeModels.filter((model) => matchingNodeNames.has(model.name)),
    schemaEdgeModels: schemaEdgeModels.filter((model) =>
      schemaEdges.some((edge) => edge.model === model.name && edge.fromModel === model.fromModel && edge.toModel === model.toModel)
    ),
    schemaEdges
  };
}

function schemaModelMatches(
  text: string,
  fields: { name: string; valueType: string; required: boolean }[],
  needle: string
): boolean {
  return `${text} ${fields.map((field) => `${field.name} ${field.valueType}`).join(" ")}`
    .toLowerCase()
    .includes(needle);
}

function sessionCommandFor(mode: "explain" | "profile", command: string): string {
  const baseCommand = command.trim().replace(/^session\.(?:explain|profile)\s+/i, "");
  return `session.${mode} ${baseCommand}`;
}

function connectionKindLabel(
  settings: ReturnType<typeof graphStore.getState>["settings"],
  status: FlightDeckSecurityStatus | null
): string {
  if (settings.useFixtureData) {
    return "fixture";
  }
  if (status && status.securityProfile !== "unknown") {
    return securityProfileLabel(status.securityProfile).toLowerCase();
  }
  if (status?.securityProfile === "unknown") {
    return "status unknown";
  }

  return `configured ${configuredConnectionKindLabel(settings)}`;
}

function configuredConnectionKindLabel(settings: ReturnType<typeof graphStore.getState>["settings"]): string {
  switch (settings.mode) {
    case "anonymous_local":
    case "local-anonymous-dev":
      return "anonymous local";
    case "docker_local_insecure":
      return "docker local insecure";
    case "secured":
      return "secured";
    default:
      return "local gateway";
  }
}

// The tabs, in the order they are shown. Summary is first, and is where a workspace opens.
const WORKSPACE_MODES = ["summary", "data", "schema", "audit", "design"] as const;
type WorkspaceMode = (typeof WORKSPACE_MODES)[number];

export function App() {
  const storeState = useFlightDeckGraphStore(graphStore);
  const [securityStatus, setSecurityStatus] = useState<FlightDeckSecurityStatus | null>(null);
  const [securityAuditStatus, setSecurityAuditStatus] = useState<FlightDeckSecurityAuditStatus | null>(null);
  const [hovered, setHovered] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [queryLoading, setQueryLoading] = useState(false);
  const [profileAction, setProfileAction] = useState<"save" | "create" | "remove" | null>(null);
  const [toast, setToast] = useState<{ message: string; error?: boolean } | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  // Set by "Draw anyway": snapshots over the drawing budget are drawn without asking. It lasts
  // for this connection only, and is never stored.
  const [drawAnyway, setDrawAnyway] = useState(false);
  // Set when the force layout is chosen: the size of the snapshot it was chosen on. A large
  // snapshot is laid out by force only on such a choice (see src/cheapLayout.ts). Like
  // "Draw anyway" it lasts for this connection only, and is never stored.
  const [forceChosenAt, setForceChosenAt] = useState<number | null>(null);
  const loadControllerRef = useRef<AbortController | null>(null);
  const recordsControllerRef = useRef<AbortController | null>(null);
  const queryControllerRef = useRef<AbortController | null>(null);
  const focusControllerRef = useRef<AbortController | null>(null);
  const [focusEntry, setFocusEntry] = useState({ model: "", id: "" });
  // The depth and direction last used: a new focus opens the same way, here and after a reload.
  const [focusBounds, setFocusBounds] = useState<FocusBounds>(() => readFocusBounds(window.localStorage));
  const [schemaPanelOpen, setSchemaPanelOpen] = useState(false);
  const [selectionPanelOpen, setSelectionPanelOpen] = useState(false);
  const [connectionBarHidden, setConnectionBarHidden] = useState(() => readHidden(CONNECTION_BAR_HIDDEN_STORAGE_KEY));
  const changeConnectionBarHidden = (hidden: boolean) => {
    setConnectionBarHidden(hidden);
    writeHidden(CONNECTION_BAR_HIDDEN_STORAGE_KEY, hidden);
  };
  const [queryBarHidden, setQueryBarHidden] = useState(() => readHidden(QUERY_BAR_HIDDEN_STORAGE_KEY));
  const changeQueryBarHidden = (hidden: boolean) => {
    setQueryBarHidden(hidden);
    writeHidden(QUERY_BAR_HIDDEN_STORAGE_KEY, hidden);
  };
  const [renderDimension, setRenderDimension] = useState<RenderDimension>(() => readRenderDimension(window.localStorage));
  const changeRenderDimension = useCallback((dimension: RenderDimension) => {
    setRenderDimension(dimension);
    writeRenderDimension(window.localStorage, dimension);
  }, []);
  // A 3D view that cannot start (no WebGL, or its chunk fails to load) falls back to 2D and
  // saves that, so a remembered 3D choice cannot leave the app blank on every load.
  const handle3dFailure = useCallback((error: unknown) => {
    console.error("3D view failed; showing 2D", error);
    changeRenderDimension("2d");
    setToast({ message: "The 3D view could not start in this browser, so the graph is shown in 2D.", error: true });
  }, [changeRenderDimension]);
  const [projectionOverlay, setProjectionOverlay] = useState(() =>
    readVisualProjectionOverlay(window.localStorage, graphStore.getState().selectedProfileId, graphStore.getState().settings.workspace)
  );
  const fixtureAutoLoaded = useRef(false);

  const {
    profiles,
    selectedProfileId,
    draftProfileName,
    settings,
    filter,
    overview,
    snapshot,
    schemaSnapshot,
    recordsStatus,
    recordsError,
    visibleSnapshot,
    selectedItem,
    status,
    connectionStatus,
    statusDetail,
    lastError,
    events,
    activeWorkspacePanel,
    graphView,
    connectionDetailsOpen,
    explainVisible,
    profileVisible,
    lastExecutedQuery,
    queryCommand,
    queryStatus,
    queryMessage,
    queryEvidence,
    schemaFilter,
    visualProjection,
    focus,
    schemaFocus
  } = storeState;
  const focusShown = focusIsShown(storeState);
  const schemaFocusShown = schemaFocusIsShown(storeState);

  const modelOptions = useMemo(() => {
    if (!snapshot) {
      return [];
    }
    return [...snapshot.nodeModels, ...snapshot.edgeModels].sort();
  }, [snapshot]);
  const schemaGraphSnapshot = useMemo(
    () => schemaFilteredSnapshot(schemaSnapshot, schemaFilter),
    [schemaSnapshot, schemaFilter]
  );
  const effectiveVisualProjection = useMemo(
    () => applyVisualProjectionOverlay(visualProjection, projectionOverlay),
    [projectionOverlay, visualProjection]
  );
  const graphSnapshot = graphView === "schema" ? schemaGraphSnapshot : visibleSnapshot;
  const schemaSidebarSnapshot = graphView === "schema" ? schemaGraphSnapshot : visibleSnapshot;
  const workspaceMode: WorkspaceMode = activeWorkspacePanel === "query" ? graphView : activeWorkspacePanel;
  const insightPanelsVisible = graphView === "data" && (explainVisible || profileVisible);

  useEffect(() => {
    setProjectionOverlay(readVisualProjectionOverlay(window.localStorage, selectedProfileId, settings.workspace));
  }, [selectedProfileId, settings.workspace]);

  useEffect(() => {
    if (selectedProfileId && projectionOverlay.profileId === selectedProfileId && projectionOverlay.workspace === settings.workspace) {
      writeVisualProjectionOverlay(window.localStorage, projectionOverlay);
    }
  }, [projectionOverlay, selectedProfileId, settings.workspace]);

  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(() => setToast(null), 2800);
    return () => window.clearTimeout(timer);
  }, [toast]);

  useEffect(() => () => {
    loadControllerRef.current?.abort();
    recordsControllerRef.current?.abort();
    queryControllerRef.current?.abort();
    focusControllerRef.current?.abort();
    fixtureAutoLoaded.current = false;
  }, []);

  const clearConnection = () => {
    loadControllerRef.current?.abort();
    loadControllerRef.current = null;
    setLoading(false);
    setRefreshing(false);
    recordsControllerRef.current?.abort();
    recordsControllerRef.current = null;
    queryControllerRef.current?.abort();
    queryControllerRef.current = null;
    setQueryLoading(false);
    focusControllerRef.current?.abort();
    focusControllerRef.current = null;
    setSecurityStatus(null);
    setSecurityAuditStatus(null);
    setHovered(null);
    setDrawAnyway(false);
    setForceChosenAt(null);
  };

  const disconnect = () => {
    fixtureAutoLoaded.current = true;
    clearConnection();
    graphStore.disconnect();
    setToast({ message: "Disconnected" });
  };

  const runProfileAction = async (action: "save" | "create" | "remove") => {
    if (loading || profileAction) return;
    setProfileAction(action);
    try {
      await new Promise((resolve) => window.setTimeout(resolve, 250));
      if (action === "save") {
        graphStore.saveCurrentProfile();
        setToast({ message: "Profile saved" });
      } else if (action === "create") {
        clearConnection();
        graphStore.createProfile();
        setToast({ message: "New profile created" });
      } else {
        removeVisualProjectionOverlays(window.localStorage, selectedProfileId);
        clearConnection();
        graphStore.removeCurrentProfile();
        setToast({ message: "Profile removed" });
      }
    } catch {
      setToast({ message: "Could not update the profile", error: true });
    } finally {
      setProfileAction(null);
    }
  };

  // Loads the workspace's records, for the views that draw them. Connecting does not: it reads
  // the schema and counts only, and this runs when the Data or Design tab is first shown.
  const loadRecords = async () => {
    const current = graphStore.getState();
    if (current.connectionStatus !== "connected" || current.recordsStatus === "loading") return;
    recordsControllerRef.current?.abort();
    const controller = new AbortController();
    recordsControllerRef.current = controller;
    graphStore.beginRecordsLoad();
    try {
      const loaded = await fetchSnapshot(current.settings, controller.signal);
      if (controller.signal.aborted || recordsControllerRef.current !== controller) return;
      graphStore.loadSnapshot(loaded);
    } catch (error) {
      if (controller.signal.aborted || recordsControllerRef.current !== controller) return;
      graphStore.failRecordsLoad(error instanceof Error ? error.message : String(error));
    } finally {
      if (recordsControllerRef.current === controller) recordsControllerRef.current = null;
    }
  };

  // Reads the schema and counts again, for the Summary page. No records are fetched.
  const refreshSummary = async () => {
    if (connectionStatus !== "connected" || loading || refreshing) return;
    loadControllerRef.current?.abort();
    const controller = new AbortController();
    loadControllerRef.current = controller;
    setRefreshing(true);
    try {
      const [projection, read] = await Promise.allSettled([
        fetchVisualProjection(settings, controller.signal),
        fetchWorkspaceOverview(settings, controller.signal)
      ]);
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      if (read.status === "rejected") throw read.reason;
      if (projection.status === "fulfilled") graphStore.loadVisualProjection(projection.value);
      graphStore.refreshOverview(read.value);
      setToast({ message: "Summary refreshed" });
    } catch (error) {
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      setToast({ message: `Refresh failed: ${error instanceof Error ? error.message : String(error)}`, error: true });
    } finally {
      if (loadControllerRef.current === controller) {
        loadControllerRef.current = null;
        setRefreshing(false);
      }
    }
  };

  // Reloads the snapshot and visual projection over the current connection, and the schema and
  // counts with them. Unlike Connect it keeps the view and the selection (when the record is
  // still there), and a failure keeps the snapshot already shown.
  const refresh = async (using: ConnectionSettings = settings) => {
    if (connectionStatus !== "connected" || loading || refreshing) return;
    loadControllerRef.current?.abort();
    const controller = new AbortController();
    loadControllerRef.current = controller;
    setRefreshing(true);
    try {
      const [projection, loaded, read] = await Promise.allSettled([
        fetchVisualProjection(using, controller.signal),
        fetchSnapshot(using, controller.signal),
        fetchWorkspaceOverview(using, controller.signal)
      ]);
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      if (loaded.status === "rejected") throw loaded.reason;
      if (projection.status === "fulfilled") graphStore.loadVisualProjection(projection.value);
      if (read.status === "fulfilled") graphStore.refreshOverview(read.value);
      graphStore.loadSnapshot(loaded.value);
      setToast({ message: "Snapshot refreshed" });
    } catch (error) {
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      setToast({ message: `Refresh failed: ${error instanceof Error ? error.message : String(error)}`, error: true });
    } finally {
      if (loadControllerRef.current === controller) {
        loadControllerRef.current = null;
        setRefreshing(false);
      }
    }
  };
  const refreshProps = connectionStatus === "connected"
    ? { onRefresh: () => void refresh(), refreshing }
    : {};
  // Loads the snapshot again with another per-model limit. The limit becomes this connection's
  // setting, as if typed into the connection dialog; the stored profile keeps its own until saved.
  const reloadWithLimit = (limit: number) => {
    graphStore.updateSettings({ limit });
    void refresh(graphStore.getState().settings);
  };

  // Fetches a focus: one record and what is linked to it, by traversal from that record. The
  // same call opens a focus, drills down, changes its bounds and refreshes it; the store keeps
  // what is on screen until the answer when the record is the same.
  const openFocus = async (request: FocusRequest, announce = false) => {
    if (connectionStatus !== "connected") return;
    focusControllerRef.current?.abort();
    const controller = new AbortController();
    focusControllerRef.current = controller;
    const bounds = sanitizeFocusBounds(request);
    setFocusBounds(bounds);
    writeFocusBounds(window.localStorage, bounds);
    graphStore.openFocus(request);
    try {
      const response = await fetchFocus(settings, request, controller.signal);
      if (controller.signal.aborted || focusControllerRef.current !== controller) return;
      graphStore.loadFocusResult(response);
      if (announce) setToast({ message: "Focus refreshed" });
    } catch (error) {
      if (controller.signal.aborted || focusControllerRef.current !== controller) return;
      graphStore.failFocus(error instanceof Error ? error.message : String(error));
    } finally {
      if (focusControllerRef.current === controller) focusControllerRef.current = null;
    }
  };
  // A new focus takes the bounds last used (those of the one on screen, when there is one), so
  // drilling down keeps the chosen depth. A direction given here is used, and remembered.
  const focusOn = (model: string, id: string, incoming = focusBounds.incoming) => void openFocus({
    model,
    // As the gateway writes ids back ("+013" is record 13), so the answer matches the request.
    id: id.trim().replace(/^\+/, "").replace(/^(-?)0+(?=\d)/, "$1"),
    depth: focusBounds.depth,
    incoming
  });
  const focusOnRecord = (model: string, id: string) => focusOn(model, id);

  // Schema focus: a model and the models it links to and from. It is worked out here from the
  // schema already loaded, whole (the schema filter narrows the catalogue, not this), so there
  // is nothing to fetch.
  const schemaFocusRequest = schemaFocus?.request;
  const schemaFocusResult = useMemo(
    () => schemaFocusRequest && schemaSnapshot ? schemaFocusResponse(schemaSnapshot, schemaFocusRequest) : null,
    [schemaFocusRequest, schemaSnapshot]
  );
  const schemaFocusState = useMemo<FocusState | null>(() => schemaFocus && schemaFocusResult
    ? { request: schemaFocus.request, trail: schemaFocus.trail, status: "ready", result: schemaFocusResult, error: "", returnSelection: schemaFocus.returnSelection }
    : null, [schemaFocus, schemaFocusResult]);
  // A refresh can bring a schema that no longer has the model.
  useEffect(() => {
    if (schemaFocus && schemaSnapshot && !schemaFocusResult) graphStore.clearSchemaFocus();
  }, [schemaFocus, schemaSnapshot, schemaFocusResult]);
  const openSchemaFocus = (request: FocusRequest) => {
    const bounds = sanitizeFocusBounds(request);
    setFocusBounds(bounds);
    writeFocusBounds(window.localStorage, bounds);
    graphStore.openSchemaFocus({ ...request, ...bounds });
  };
  const focusOnModel = (model: string, incoming = focusBounds.incoming) =>
    openSchemaFocus({ model, id: schemaNodeId(model), depth: focusBounds.depth, incoming });
  const handleSchemaFocusFailure = useCallback((error: unknown) => {
    console.error("Schema focus failed; returning to the schema", error);
    graphStore.clearSchemaFocus();
    setToast({ message: "The schema focus needs 3D, which could not start in this browser.", error: true });
  }, []);
  const clearFocus = () => {
    focusControllerRef.current?.abort();
    focusControllerRef.current = null;
    graphStore.clearFocus();
  };
  const handleFocusFailure = useCallback((error: unknown) => {
    console.error("Focus view failed; returning to the graph", error);
    focusControllerRef.current?.abort();
    graphStore.clearFocus();
    setToast({ message: "The focus view needs 3D, which could not start in this browser.", error: true });
  }, []);
  // Every view of the records offers the focus view: the Data tab in any layout, 2D or 3D, and
  // the Design tab's live preview.
  const recordsShown = activeWorkspacePanel === "design" || (activeWorkspacePanel === "query" && graphView === "data");
  const focusOffered = connectionStatus === "connected" && recordsShown;
  // The Schema view offers the same on models: a focus on the schema, not on records.
  const schemaFocusOffered = connectionStatus === "connected" && activeWorkspacePanel === "query" && graphView === "schema";
  const selectionFocus: SelectionFocus | undefined = focusOffered ? {
    // A link's ends are looked up among the records on screen.
    targets: focusTargets(selectedItem, focusShown && focus?.result ? focus.result.result : visibleSnapshot),
    incoming: focusBounds.incoming,
    onFocus: (target, incoming) => focusOn(target.model, target.id, incoming),
    focused: focusShown && focus ? `${focus.request.model}:${focus.request.id}` : undefined,
    subject: "record"
  } : schemaFocusOffered ? {
    targets: focusTargets(selectedItem, null),
    incoming: focusBounds.incoming,
    onFocus: (target, incoming) => focusOnModel(target.model, incoming),
    focused: schemaFocusShown && schemaFocus ? `${schemaFocus.request.model}:${schemaFocus.request.id}` : undefined,
    subject: "model"
  } : undefined;
  const focusOnSchemaModel = (model: string) => focusOnModel(model);
  const onFocusRecord = focusOffered ? focusOnRecord : schemaFocusOffered ? focusOnSchemaModel : undefined;

  // Escape leaves the focus view, as Clear focus does. Nothing else in the app acts on Escape;
  // it is left alone while typing in a field (where it belongs to the field) and while the
  // connection dialog is open.
  useEffect(() => {
    if (!focusShown && !schemaFocusShown) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || connectionDetailsOpen) return;
      if (event.target instanceof Element && event.target.closest("input, select, textarea, [contenteditable='true']")) return;
      if (schemaFocusShown) {
        graphStore.clearSchemaFocus();
        return;
      }
      focusControllerRef.current?.abort();
      focusControllerRef.current = null;
      graphStore.clearFocus();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [focusShown, schemaFocusShown, connectionDetailsOpen]);

  const selectWorkspaceMode = (mode: WorkspaceMode) => {
    if (mode === "summary" || mode === "audit" || mode === "design") {
      graphStore.selectWorkspacePanel(mode);
      setSchemaPanelOpen(false);
      return;
    }
    graphStore.selectWorkspacePanel("query");
    graphStore.setGraphView(mode);
    setSchemaPanelOpen(mode === "schema");
  };

  // From the Summary page: the focus view stands in front of the Data view, so that is where it
  // opens. The focus is set first, so the Data view is never shown without it and its records
  // are not loaded for a view that is not on screen.
  const focusFromSummary = (model: string, id: string) => {
    focusOn(model, id);
    selectWorkspaceMode("data");
  };

  const collapseSchemaPanel = () => {
    setSchemaPanelOpen(false);
  };

  const load = async (event?: FormEvent, closeDialog = false) => {
    event?.preventDefault();
    if (!selectedProfileId || !settings.workspace.trim()) return;
    loadControllerRef.current?.abort();
    setLoading(true);
    setDrawAnyway(false);
    setForceChosenAt(null);
    recordsControllerRef.current?.abort();
    recordsControllerRef.current = null;
    graphStore.beginSnapshotLoad(settings.useFixtureData);

    // Connecting reads the schema and the aggregate counts, and no records: those are loaded
    // when a view that draws them is opened (see loadRecords).
    const controller = new AbortController();
    loadControllerRef.current = controller;
    try {
      const [security, audit, projection, loaded] = await Promise.allSettled([
        fetchSecurityStatus(settings, controller.signal),
        fetchSecurityAuditStatus(settings, controller.signal),
        fetchVisualProjection(settings, controller.signal),
        fetchWorkspaceOverview(settings, controller.signal),
        new Promise((resolve) => window.setTimeout(resolve, 200))
      ]);
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      if (loaded.status === "rejected") throw loaded.reason;
      setSecurityStatus(security.status === "fulfilled" ? security.value : {
          securityProfile: "unknown",
          identityStatus: "unknown",
          principal: null,
          authenticationMethod: null,
          policyVersion: null
      });
      setSecurityAuditStatus(audit.status === "fulfilled" ? audit.value : {
          securityProfile: settings.useFixtureData ? "fixture" : "unknown",
          auditMode: "unavailable",
          sinkHealth: "unavailable",
          mandatoryAuditAvailable: false,
          retainedEventCount: 0,
          recentEventCount: 0,
          retentionMaxEvents: 0,
          retentionMaxBytes: 0,
          retentionMaxAgeSeconds: 0,
          futureDatedRecordCount: 0,
          lastRecoveryStatusCode: "gateway_or_service_unavailable",
          recentEvents: []
      });
      graphStore.loadVisualProjection(projection.status === "fulfilled" ? projection.value : null);
      graphStore.loadOverview(loaded.value);
      setSchemaPanelOpen(false);
      if (closeDialog) {
        graphStore.setConnectionDetailsOpen(false);
        setToast({ message: "Connected" });
      }
    } catch (error) {
      if (controller.signal.aborted || loadControllerRef.current !== controller) return;
      const message = error instanceof Error ? error.message : String(error);
      setSecurityStatus(null);
      setSecurityAuditStatus(null);
      graphStore.markConnectionFailed(message);
    } finally {
      if (loadControllerRef.current === controller) {
        loadControllerRef.current = null;
        setLoading(false);
      }
    }
  };

  useEffect(() => {
    if (fixtureAutoLoaded.current || !selectedProfileId || !settings.useFixtureData || overview || loading) {
      return;
    }

    fixtureAutoLoaded.current = true;
    void load();
  }, [selectedProfileId, settings.useFixtureData, overview, loading]);

  // The records are loaded when a view that draws them is on screen: the Data view (not while
  // the focus view stands in front of it, which fetches its own) and the Design tab's preview.
  const recordsWanted = connectionStatus === "connected" && !snapshot && recordsStatus === "none"
    && (workspaceMode === "design" || (workspaceMode === "data" && !focusShown));
  useEffect(() => {
    if (recordsWanted) void loadRecords();
  }, [recordsWanted]);

  useEffect(() => {
    setSelectionPanelOpen(Boolean(selectedItem));
  }, [selectedItem]);

  const handleSelect = useCallback((item: SelectedGraphItem | null) => {
    graphStore.selectGraphItem(item ? { kind: item.kind, id: item.id } : null);
  }, []);

  const executeQuery = async (mode: "query" | "explain" | "profile" = "query") => {
    // A typed query is answered by the service, so it needs a connection, not loaded records.
    if (!selectedProfileId || connectionStatus !== "connected") {
      graphStore.rejectQueryCommand("Connect to a workspace before executing a query.");
      return;
    }
    if (graphView === "schema") {
      graphStore.recordQueryExecution();
      return;
    }
    if (settings.useFixtureData) {
      graphStore.rejectQueryCommand("Typed query execution requires a service connection; fixture mode can use the local filter summary.");
      return;
    }
    const command = mode === "query" ? queryCommand : sessionCommandFor(mode, queryCommand);
    setQueryLoading(true);
    graphStore.beginQueryCommand();
    const controller = new AbortController();
    queryControllerRef.current?.abort();
    queryControllerRef.current = controller;
    try {
      const response = await executeQueryCommand(settings, command, controller.signal);
      if (controller.signal.aborted || queryControllerRef.current !== controller) return;
      graphStore.applyQueryResponse(response);
      graphStore.setExplainVisible(response.kind === "explain");
      graphStore.setProfileVisible(response.kind === "profile");
    } catch (error) {
      if (controller.signal.aborted || queryControllerRef.current !== controller) return;
      graphStore.failQueryCommand(error instanceof Error ? error.message : String(error));
    } finally {
      if (queryControllerRef.current === controller) {
        queryControllerRef.current = null;
        setQueryLoading(false);
      }
    }
  };

  // The focus view stands in front of the view it was opened from, which stays mounted behind
  // it (see "parked"), so clearing the focus shows that view exactly as it was left.
  const focusView = focusShown && focus ? (
    <GraphErrorBoundary key="focus" onError={handleFocusFailure}>
      <Suspense fallback={<section className="graph-shell" aria-label="Focus view"><div className="rendering-overlay" role="status"><span className="spinner" /><span>Loading focus view</span></div></section>}>
        <FocusView3D
          focus={focus}
          visualProjection={effectiveVisualProjection}
          visualBands={projectionOverlay.bands}
          selection={selectedItem ? { kind: selectedItem.kind, id: selectedItem.id } : null}
          onSelect={handleSelect}
          onHover={setHovered}
          onFocus={(request) => void openFocus(request)}
          onClear={clearFocus}
          onRefresh={() => void openFocus(focus.request, true)}
          refreshing={focus.status === "loading" && focus.result !== null}
          onOpenDetails={selectedItem && !selectionPanelOpen ? () => setSelectionPanelOpen(true) : undefined}
        />
      </Suspense>
    </GraphErrorBoundary>
  ) : schemaFocusShown && schemaFocusState ? (
    <GraphErrorBoundary key="schema-focus" onError={handleSchemaFocusFailure}>
      <Suspense fallback={<section className="graph-shell" aria-label="Schema focus"><div className="rendering-overlay" role="status"><span className="spinner" /><span>Loading schema focus</span></div></section>}>
        <FocusView3D
          subject="schema"
          focus={schemaFocusState}
          visualProjection={effectiveVisualProjection}
          selection={selectedItem ? { kind: selectedItem.kind, id: selectedItem.id } : null}
          onSelect={handleSelect}
          onHover={setHovered}
          onFocus={openSchemaFocus}
          onClear={graphStore.clearSchemaFocus}
          onOpenDetails={selectedItem && !selectionPanelOpen ? () => setSelectionPanelOpen(true) : undefined}
        />
      </Suspense>
    </GraphErrorBoundary>
  ) : null;
  // The drawing budget: a snapshot of more records than a view draws comfortably is not laid
  // out or drawn until asked for. What stands in its place is the same wherever the records
  // would be drawn (the Data view in 2D or 3D, and the Design tab's 2D preview), so connecting,
  // refreshing, switching dimension, layout or tab, and leaving the focus view all meet it.
  // The focus view has its own record cap, and the Schema view draws models, not records.
  const recordCount = visibleSnapshot?.nodes.length ?? 0;
  // A layout chosen from either Layout control, the graph toolbar's or the Design tab's.
  const chooseLayoutStyle = (style: string | undefined) => {
    setForceChosenAt(style === "force" ? recordCount : null);
    setProjectionOverlay((overlay) => ({ ...overlay, layout: { ...overlay.layout, style } }));
  };
  const changeProjectionOverlay = (next: VisualProjectionOverlay) => {
    if (next.layout.style !== projectionOverlay.layout.style) setForceChosenAt(next.layout.style === "force" ? recordCount : null);
    setProjectionOverlay(next);
  };
  const drawingBudgetPanel = (dimension: RenderDimension, offerDimension: boolean) => {
    const decision = drawingDecision({ records: recordCount, dimension, drawAnyway });
    if (decision.draw || !visibleSnapshot) return null;
    return (
      <DrawingBudgetPanel
        snapshot={visibleSnapshot}
        budget={decision.budget}
        dimension={dimension}
        limit={snapshot?.modelLimit ?? settings.limit}
        visualProjection={effectiveVisualProjection}
        onFocusRecord={focusOffered ? focusOnRecord : undefined}
        onReload={reloadWithLimit}
        onDrawAnyway={() => setDrawAnyway(true)}
        busy={refreshing}
        onRefresh={refreshProps.onRefresh}
        onDimensionChange={offerDimension ? changeRenderDimension : undefined}
      />
    );
  };
  // Until the records are loaded there is nothing to draw, or to hold against the budget.
  const recordsPending = connectionStatus === "connected" && !snapshot
    ? <RecordsPending status={recordsStatus} error={recordsError} onRetry={() => void loadRecords()} />
    : null;
  const dataBudgetPanel = graphView === "data" ? recordsPending ?? drawingBudgetPanel(renderDimension, true) : null;
  const designBudgetPanel = recordsPending ?? drawingBudgetPanel("2d", false);
  // Behind either focus view, the view it was opened from keeps the selection it was left with.
  const parkedSelection = focusShown && focus ? focus.returnSelection : schemaFocus?.returnSelection ?? null;

  const profileName = profiles.find((profile) => profile.id === selectedProfileId)?.name ?? "No connection";
  // A hidden query bar can still be narrowing the graph, by a filter or by an executed query
  // whose result replaced the snapshot; the button that brings it back says so.
  const queryNarrowed = lastExecutedQuery !== null && lastExecutedQuery.queryKind !== "local_summary";
  const filterActive = queryNarrowed || (graphView === "data"
    ? Object.entries(DEFAULT_GRAPH_FILTER).some(([key, value]) => filter[key as keyof typeof filter] !== value)
    : schemaFilter.trim() !== "");
  const connectButton = (
    <button type="button" className={`action-button ${connectionStatus === "connected" ? "connected-button" : ""}`} onClick={() => connectionStatus === "connected" ? disconnect() : void load(undefined, true)} aria-pressed={connectionStatus === "connected"} disabled={loading || Boolean(profileAction) || !selectedProfileId || (connectionStatus !== "connected" && settings.workspace.trim() === "")}>
      {loading ? <LoaderCircle size={16} className="icon-spin" aria-hidden="true" /> : connectionStatus === "connected" ? <Unplug size={16} aria-hidden="true" /> : <Plug size={16} aria-hidden="true" />}
      {loading ? "Connecting" : connectionStatus === "connected" ? "Disconnect" : "Connect"}
    </button>
  );

  return (
    <main className={connectionBarHidden ? "connection-bar-hidden" : ""}>
      {!connectionBarHidden && (
      <header className="topbar" id="connection-bar">
        <div>
          <p className="eyebrow">First service UI</p>
          <h1>GRM flight-deck</h1>
        </div>
        <div className="connection-summary">
          <span className="connection-summary-text">
            <strong>{profileName}</strong>
            {selectedProfileId && <>{connectionKindLabel(settings, securityStatus)} / {settings.workspace || "Not configured"}</>}
          </span>
          <SecurityStatusPanel status={securityStatus} />
          <button
            type="button"
            className="secondary-button"
            onClick={() => graphStore.setConnectionDetailsOpen(!connectionDetailsOpen)}
            aria-expanded={connectionDetailsOpen}
            disabled={loading || Boolean(profileAction)}
          >
            {connectionDetailsOpen ? "Hide connection" : "Change connection"}
          </button>
          {connectButton}
          <button
            type="button"
            className="icon-button"
            onClick={() => changeConnectionBarHidden(true)}
            aria-label="Hide connection bar"
            title="Hide connection bar"
            aria-expanded={true}
            aria-controls="connection-bar"
          >
            <ChevronUp size={18} aria-hidden="true" />
          </button>
        </div>
      </header>
      )}
      {connectionDetailsOpen && (
        <div className="modal-backdrop" role="presentation" onMouseDown={() => { if (!loading && !profileAction) graphStore.setConnectionDetailsOpen(false); }}>
          <section
            className="connection-modal"
            role="dialog"
            aria-modal="true"
            aria-label="Connection settings"
            onMouseDown={(event) => event.stopPropagation()}
          >
            <div className="modal-heading-row">
              <div>
                <h2>Connection</h2>
                <p className="muted">Safe browser-facing profile settings for the local gateway.</p>
              </div>
              <button
                type="button"
                className="icon-button"
                onClick={() => graphStore.setConnectionDetailsOpen(false)}
                aria-label="Close connection settings"
                title="Close connection settings"
                disabled={loading || Boolean(profileAction)}
              >
                <X size={18} aria-hidden="true" />
              </button>
            </div>
            <form onSubmit={(event) => void load(event, true)}>
            <fieldset className="connection-form modal-form" disabled={loading || Boolean(profileAction)}>
              <label>
                Profile
                <select
                  aria-label="Profile"
                  value={selectedProfileId}
                  onChange={(event) => { clearConnection(); graphStore.selectProfile(event.target.value); }}
                >
                  {!selectedProfileId && <option value="" disabled>{profiles.length ? "Select a profile" : "No profiles"}</option>}
                  {profiles.map((profile) => (
                    <option value={profile.id} key={profile.id}>{profile.name}</option>
                  ))}
                </select>
              </label>
              <label>
                Profile name
                <input
                  value={draftProfileName}
                  placeholder="Profile name"
                  onChange={(event) => graphStore.updateDraftProfileName(event.target.value)}
                />
              </label>
              <label>
                Gateway URL
                <input
                  placeholder="blank uses /api proxy, or http://127.0.0.1:3001"
                  value={settings.serviceBaseUrl}
                  onChange={(event) =>
                    graphStore.updateSettings({ serviceBaseUrl: event.target.value })
                  }
                  disabled={settings.useFixtureData}
                />
              </label>
              <label>
                Workspace
                <input
                  value={settings.workspace}
                  placeholder="Workspace name"
                  onChange={(event) =>
                    graphStore.updateSettings({ workspace: event.target.value })
                  }
                />
              </label>
              <label>
                Connection kind
                <select
                  value={settings.mode}
                  onChange={(event) =>
                    graphStore.updateSettings({ mode: event.target.value as typeof settings.mode })
                  }
                  disabled={settings.useFixtureData}
                >
                  <option value="local-anonymous-dev">Local anonymous dev</option>
                  <option value="anonymous_local">Anonymous local</option>
                  <option value="docker_local_insecure">Docker local insecure</option>
                  <option value="secured">Secured</option>
                </select>
              </label>
              <label>
                Limit
                <input
                  type="number"
                  min="1"
                  max="25000"
                  value={settings.limit}
                  onChange={(event) =>
                    graphStore.updateSettings({ limit: Number(event.target.value) })
                  }
                />
              </label>
              <label className={`fixture-toggle ${settings.useFixtureData ? "checked" : ""}`}>
                <input
                  type="checkbox"
                  checked={settings.useFixtureData}
                  onChange={(event) =>
                    graphStore.updateSettings({ useFixtureData: event.target.checked })
                  }
                />
                <span>Fixture</span>
              </label>
              {lastError && <p className="connection-error" role="alert">{lastError}</p>}
              <div className="modal-actions">
                <button type="button" className="action-button secondary-button" onClick={() => void runProfileAction("save")} disabled={!selectedProfileId}>
                  {profileAction === "save" ? <LoaderCircle size={16} className="icon-spin" aria-hidden="true" /> : <Save size={16} aria-hidden="true" />}
                  {profileAction === "save" ? "Saving" : "Save profile"}
                </button>
                <button type="button" className="action-button secondary-button" onClick={() => void runProfileAction("create")}>
                  {profileAction === "create" ? <LoaderCircle size={16} className="icon-spin" aria-hidden="true" /> : <Plus size={16} aria-hidden="true" />}
                  {profileAction === "create" ? "Creating" : "New profile"}
                </button>
                <button type="button" className="action-button remove-profile-button" onClick={() => void runProfileAction("remove")} disabled={!selectedProfileId}>
                  {profileAction === "remove" ? <LoaderCircle size={16} className="icon-spin" aria-hidden="true" /> : <Trash2 size={16} aria-hidden="true" />}
                  {profileAction === "remove" ? "Removing" : "Remove profile"}
                </button>
                <button type="submit" className="action-button" disabled={!selectedProfileId || settings.workspace.trim() === ""}>
                  {loading ? <LoaderCircle size={16} className="icon-spin" aria-hidden="true" /> : <Plug size={16} aria-hidden="true" />}
                  {loading ? "Connecting" : "Connect"}
                </button>
              </div>
            </fieldset>
            </form>
          </section>
        </div>
      )}

      <div className="workspace-nav-row">
      <section className="workspace-nav" role="tablist" aria-label="Workspace mode">
        {WORKSPACE_MODES.map((mode, index, modes) => (
          <button
            key={mode}
            type="button"
            role="tab"
            id={`workspace-tab-${mode}`}
            aria-controls={`workspace-panel-${mode}`}
            aria-selected={workspaceMode === mode}
            tabIndex={workspaceMode === mode ? 0 : -1}
            className={workspaceMode === mode ? "active" : ""}
            onClick={() => selectWorkspaceMode(mode)}
            onKeyDown={(event) => {
              const nextIndex = event.key === "ArrowRight" ? (index + 1) % modes.length
                : event.key === "ArrowLeft" ? (index + modes.length - 1) % modes.length
                : event.key === "Home" ? 0 : event.key === "End" ? modes.length - 1 : null;
              if (nextIndex === null) return;
              event.preventDefault();
              selectWorkspaceMode(modes[nextIndex]);
              document.getElementById(`workspace-tab-${modes[nextIndex]}`)?.focus();
            }}
          >
            {mode[0].toUpperCase() + mode.slice(1)}
          </button>
        ))}
      </section>
      {/* Snapshot status, hover preview, and the last error, on one line; full text on hover. */}
      <div className="status-line">
        <span className="status-item" title={statusDetail ? `${status} ${statusDetail}` : status}>
          <span>{status}</span>
          {statusDetail && <span>{statusDetail}</span>}
        </span>
        {hovered && <span className="hover-preview" title={hovered}>{hovered}</span>}
        {lastError && <span className="error" title={lastError}>{lastError}</span>}
      </div>
      <div className="nav-actions">
      {/* The schema panel's expand button normally lives in the query bar. */}
      {queryBarHidden && activeWorkspacePanel === "query" && graphView === "schema" && !schemaPanelOpen && (
        <button type="button" className="icon-button" onClick={() => setSchemaPanelOpen(true)} aria-label="Expand schema panel" title="Expand schema panel" aria-expanded={false}>
          <PanelLeftOpen size={18} aria-hidden="true" />
        </button>
      )}
      {queryBarHidden && activeWorkspacePanel === "query" && (
        <button
          type="button"
          className="secondary-button nav-query-button"
          onClick={() => changeQueryBarHidden(false)}
          aria-label={filterActive ? "Show query bar (filter active)" : "Show query bar"}
          title={filterActive ? "Show query bar: a filter is narrowing the graph" : "Show query bar"}
          aria-expanded={false}
        >
          <ChevronDown size={16} aria-hidden="true" />
          {graphView === "data" ? "Query" : "Filter"}
          {filterActive && <span className="filter-badge">filtered</span>}
        </button>
      )}
      {connectionBarHidden && (
        <div className="nav-connection" role="group" aria-label="Connection">
          <span className={`connection-dot ${connectionStatus}`} aria-hidden="true" />
          <span className="connection-summary-text">
            <strong>{profileName}</strong>
            {selectedProfileId && settings.workspace}
          </span>
          {connectButton}
          <button
            type="button"
            className="icon-button"
            onClick={() => changeConnectionBarHidden(false)}
            aria-label="Show connection bar"
            title="Show connection bar"
            aria-expanded={false}
          >
            <ChevronDown size={18} aria-hidden="true" />
          </button>
        </div>
      )}
      </div>
      </div>

      {workspaceMode === "summary" ? (
        <div className="summary-workspace" role="tabpanel" id="workspace-panel-summary" aria-labelledby="workspace-tab-summary" tabIndex={0}>
          <SummaryView
            overview={overview}
            limit={settings.limit}
            connecting={loading}
            visualProjection={effectiveVisualProjection}
            onOpenData={() => selectWorkspaceMode("data")}
            onOpenSchema={() => selectWorkspaceMode("schema")}
            onFocusRecord={focusFromSummary}
            onRefresh={() => void refreshSummary()}
            refreshing={refreshing}
          />
        </div>
      ) : workspaceMode === "design" ? (
        <div className="design-workspace" role="tabpanel" id="workspace-panel-design" aria-labelledby="workspace-tab-design" tabIndex={0}>
          <ProjectionOverlayControls
            projection={visualProjection}
            snapshot={snapshot}
            overlay={projectionOverlay}
            onOverlayChange={changeProjectionOverlay}
            onReset={() => changeProjectionOverlay(emptyVisualProjectionOverlay(selectedProfileId, settings.workspace))}
          />
          <div className={`design-preview ${selectionPanelOpen && selectedItem ? "selection-open" : ""}`}>
            <div className="design-preview-heading"><h2>Preview</h2><span>{settings.workspace}</span></div>
            <div className="graph-stage">
              <div className={`graph-stage-layer${focusView ? " parked" : ""}`} inert={focusView !== null} aria-hidden={focusView !== null || undefined}>
                {designBudgetPanel ?? <GraphCanvas
                  snapshot={visibleSnapshot}
                  graphView="data"
                  onSelect={handleSelect}
                  onHover={setHovered}
                  visualProjection={effectiveVisualProjection}
                  visualLayoutMode={projectionOverlay.layout.mode}
                  visualLayoutStyle={projectionOverlay.layout.style}
                  onLayoutStyleChange={chooseLayoutStyle}
                  forceChosenAt={forceChosenAt}
                  onOpenDetails={selectedItem && !selectionPanelOpen ? () => setSelectionPanelOpen(true) : undefined}
                  visualContainers={projectionOverlay.containers}
                  visualBands={projectionOverlay.bands}
                  {...refreshProps}
                  onFocusRecord={onFocusRecord}
                  parked={focusView !== null}
                />}
              </div>
              {focusView && <div className="graph-stage-layer">{focusView}</div>}
            </div>
            {selectedItem && <SelectionPanel selected={selectedItem} projection={effectiveVisualProjection} open={selectionPanelOpen} onOpenChange={setSelectionPanelOpen} focus={selectionFocus} />}
          </div>
        </div>
      ) : (
      <div role="tabpanel" id={`workspace-panel-${workspaceMode}`} aria-labelledby={`workspace-tab-${workspaceMode}`} tabIndex={0} className={`flight-deck ${schemaPanelOpen ? "schema-open" : "schema-collapsed"} ${selectionPanelOpen && selectedItem ? "selection-open" : "selection-collapsed"}`}>
        {schemaPanelOpen && (
          <aside id="schema-catalogue" className="panel schema-panel open" aria-label="Schema and projection">
            <div className="panel-heading-row">
              <h2>Schema</h2>
              <button
                type="button"
                className="icon-button"
                onClick={collapseSchemaPanel}
                aria-label="Collapse schema panel"
                title="Collapse schema panel"
                aria-expanded={true}
                aria-controls="schema-catalogue"
              >
                <PanelLeftClose size={18} aria-hidden="true" />
              </button>
            </div>
            {/* The keyboard's way to a model: selecting it here opens its definition, and the schema focus from there. */}
            <SchemaList
              title="Node models"
              models={schemaSidebarSnapshot?.nodeModels ?? []}
              projection={effectiveVisualProjection}
              onSelect={schemaFocusOffered ? (model) => graphStore.selectGraphItem({ kind: "node", id: schemaNodeId(model) }) : undefined}
              selected={selectedItem?.kind === "node" && selectedItem.id === schemaNodeId(selectedItem.model) ? selectedItem.model : null}
            />
            <SchemaList title="Edge models" models={schemaSidebarSnapshot?.edgeModels ?? []} projection={effectiveVisualProjection} />
            <ProjectionPanel projection={effectiveVisualProjection} snapshot={snapshot} graphView={graphView} />
            {schemaSidebarSnapshot?.partialReason && (
              <p className="warning">{schemaSidebarSnapshot.partialReason}</p>
            )}
            {schemaSidebarSnapshot && schemaSidebarSnapshot.omittedEdges > 0 && (
              <p className="warning">
                {schemaSidebarSnapshot.omittedEdges} edges omitted outside the bounded node result.
              </p>
            )}
          </aside>
        )}

        <div className="graph-column">

          {activeWorkspacePanel === "query" ? (
            <>
              {!queryBarHidden && (
              <section className="query-bar" id="query-bar" aria-label={graphView === "schema" ? "Schema filter" : "Data query and filter"}>
                {graphView === "schema" && !schemaPanelOpen && (
                  <button type="button" className="icon-button" onClick={() => setSchemaPanelOpen(true)} aria-label="Expand schema panel" title="Expand schema panel" aria-expanded={false}>
                    <PanelLeftOpen size={18} aria-hidden="true" />
                  </button>
                )}
                {graphView === "data" ? (
                  <>
                    <label className="command-input">
                      GRM command
                      <input
                        value={queryCommand}
                        onChange={(event) => graphStore.setQueryCommand(event.target.value)}
                        placeholder="node.find WorkSlice status=active limit=25"
                        disabled={!snapshot && settings.useFixtureData}
                      />
                    </label>
                    <div className="query-controls-row">
                      <label>
                        Search
                        <input
                          value={filter.text}
                          onChange={(event) => graphStore.applyGraphFilter({ ...filter, text: event.target.value })}
                          placeholder="id, label, model, property"
                          disabled={!snapshot}
                        />
                      </label>
                      <label>
                        Model
                        <select
                          value={filter.model}
                          onChange={(event) => graphStore.applyGraphFilter({ ...filter, model: event.target.value })}
                          disabled={!snapshot}
                        >
                          <option value="">Any</option>
                          {modelOptions.map((model) => (
                            <option value={model} key={model}>{model}</option>
                          ))}
                        </select>
                      </label>
                      <label>
                        Property key
                        <input
                          value={filter.propertyKey}
                          onChange={(event) =>
                            graphStore.applyGraphFilter({ ...filter, propertyKey: event.target.value })
                          }
                          placeholder="status"
                          disabled={!snapshot}
                        />
                      </label>
                      <label>
                        Property value
                        <input
                          value={filter.propertyValue}
                          onChange={(event) =>
                            graphStore.applyGraphFilter({ ...filter, propertyValue: event.target.value })
                          }
                          placeholder="planned"
                          disabled={!snapshot}
                        />
                      </label>
                      <form className="focus-entry" aria-label="Focus on a record" onSubmit={(event) => {
                        event.preventDefault();
                        if (focusEntry.model && focusEntry.id.trim()) focusOn(focusEntry.model, focusEntry.id.trim());
                      }}>
                        <label>
                          Focus model
                          <select value={focusEntry.model} onChange={(event) => setFocusEntry({ ...focusEntry, model: event.target.value })} disabled={!schemaSnapshot}>
                            <option value="">Choose</option>
                            {[...(schemaSnapshot?.nodeModels ?? [])].sort().map((model) => (
                              <option value={model} key={model}>{model}</option>
                            ))}
                          </select>
                        </label>
                        <label>
                          Record id
                          <input value={focusEntry.id} onChange={(event) => setFocusEntry({ ...focusEntry, id: event.target.value })} placeholder="520" inputMode="numeric" disabled={!schemaSnapshot} />
                        </label>
                        <button type="submit" disabled={connectionStatus !== "connected" || !focusEntry.model || focusEntry.id.trim() === ""} title="Show this record and what hangs off it as a tree">
                          Focus
                        </button>
                      </form>
                      <div className="query-command-buttons">
                        <button
                          type="button"
                          onClick={() => graphStore.applyGraphFilter(DEFAULT_GRAPH_FILTER)}
                          disabled={!snapshot}
                        >
                          Clear
                        </button>
                        <button type="button" onClick={graphStore.recordQueryExecution} disabled={!snapshot}>
                          Summarize
                        </button>
                        <button type="button" onClick={() => void executeQuery()} disabled={queryLoading || (!snapshot && settings.useFixtureData)}>
                          {queryLoading || queryStatus === "running" ? "Running" : "Execute"}
                        </button>
                        <button type="button" onClick={() => void executeQuery("explain")} disabled={queryLoading || (!snapshot && settings.useFixtureData)}>
                          Explain
                        </button>
                        <button type="button" onClick={() => void executeQuery("profile")} disabled={queryLoading || (!snapshot && settings.useFixtureData)}>
                          Profile
                        </button>
                      </div>
                    </div>
                  </>
                ) : (
                  <>
                    <label className="command-input">
                      Schema filter
                      <input
                        value={schemaFilter}
                        onChange={(event) => graphStore.setSchemaFilter(event.target.value)}
                        placeholder="model, field, or edge direction"
                        disabled={!schemaSnapshot}
                      />
                    </label>
                    <button type="button" onClick={graphStore.recordQueryExecution} disabled={!schemaSnapshot}>
                      Summarize
                    </button>
                  </>
                )}
                <button
                  type="button"
                  className="icon-button query-bar-hide"
                  onClick={() => changeQueryBarHidden(true)}
                  aria-label="Hide query bar"
                  title="Hide query bar"
                  aria-expanded={true}
                  aria-controls="query-bar"
                >
                  <ChevronUp size={18} aria-hidden="true" />
                </button>
              </section>
              )}
              {queryMessage && !queryBarHidden && (
                <section className={`query-message ${queryStatus}`} aria-live="polite">
                  {queryMessage}
                </section>
              )}
              <div className={`query-workbench ${insightPanelsVisible ? "with-insights" : ""}`}>
                <div className="graph-stage">
                  <div className={`graph-stage-layer${focusView ? " parked" : ""}`} inert={focusView !== null} aria-hidden={focusView !== null || undefined}>
                {dataBudgetPanel ?? (renderDimension === "3d" ? (
                  <GraphErrorBoundary key="graph-3d" onError={handle3dFailure}>
                  <Suspense fallback={<section className="graph-shell" aria-label="Graph visualisation"><div className="rendering-overlay" role="status"><span className="spinner" /><span>Loading 3D view</span></div></section>}>
                    <Graph3DCanvas
                      snapshot={graphSnapshot}
                      graphView={graphView}
                      onSelect={handleSelect}
                      onHover={setHovered}
                      visualProjection={effectiveVisualProjection}
                      visualLayoutMode={projectionOverlay.layout.mode}
                      visualContainers={projectionOverlay.containers}
                      visualBands={projectionOverlay.bands}
                      {...refreshProps}
                      onOpenDetails={selectedItem && !selectionPanelOpen ? () => setSelectionPanelOpen(true) : undefined}
                      onDimensionChange={changeRenderDimension}
                      // Behind the focus view the scene keeps the selection it was left with.
                      selection={focusView ? parkedSelection : selectedItem ? { kind: selectedItem.kind, id: selectedItem.id } : null}
                      onFocusRecord={onFocusRecord}
                      parked={focusView !== null}
                    />
                  </Suspense>
                  </GraphErrorBoundary>
                ) : (
                <GraphCanvas
                  snapshot={graphSnapshot}
                  graphView={graphView}
                  onSelect={handleSelect}
                  onHover={setHovered}
                  visualProjection={effectiveVisualProjection}
                  visualLayoutMode={projectionOverlay.layout.mode}
                  visualLayoutStyle={projectionOverlay.layout.style}
                  onLayoutStyleChange={chooseLayoutStyle}
                  forceChosenAt={forceChosenAt}
                  onOpenDetails={selectedItem && !selectionPanelOpen ? () => setSelectionPanelOpen(true) : undefined}
                  visualContainers={projectionOverlay.containers}
                  visualBands={projectionOverlay.bands}
                  {...refreshProps}
                  onDimensionChange={changeRenderDimension}
                  onFocusRecord={onFocusRecord}
                  parked={focusView !== null}
                />
                ))}
                  </div>
                  {focusView && <div className="graph-stage-layer">{focusView}</div>}
                </div>
                <QueryInsightPanels
                  explainVisible={graphView === "data" && explainVisible}
                  profileVisible={graphView === "data" && profileVisible}
                  snapshot={snapshot}
                  visibleSnapshot={visibleSnapshot}
                  filter={filter}
                  graphView={graphView}
                  lastExecutedQuery={lastExecutedQuery}
                  queryEvidence={queryEvidence}
                />
              </div>
            </>
          ) : (
            <EventStreamPanel auditStatus={securityAuditStatus} events={events} />
          )}
        </div>
        <SelectionPanel selected={selectedItem} projection={effectiveVisualProjection} open={selectionPanelOpen} onOpenChange={setSelectionPanelOpen} focus={selectionFocus} />
      </div>
      )}
      {toast && (
        <div className={`notification-toast ${toast.error ? "error" : ""}`} role="status" aria-live="polite" aria-atomic="true">
          {!toast.error && <Check size={18} aria-hidden="true" />}
          <span>{toast.message}</span>
          <button type="button" className="icon-button" aria-label="Dismiss notification" title="Dismiss notification" onClick={() => setToast(null)}><X size={16} aria-hidden="true" /></button>
        </div>
      )}
    </main>
  );
}
