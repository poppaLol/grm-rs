// Renderer-neutral render model for the flight-deck graph views.
//
// This module turns a bounded snapshot, the visual projection, and an optional
// container map into plain nodes and edges with resolved labels, colours,
// glyphs, sizes, and stroke styles. Renderers (Cytoscape 2D today, a 3D view
// later) draw this model; they do not re-interpret projection hints.
//
// Everything here is advisory presentation over typed workspace truth. It never
// changes graph semantics.

import { colorForToken } from "./modelColors";
import type { VisualContainerMap } from "./containerMap";
import type { FlightDeckSnapshot, FlightDeckVisualProjection, GraphView, JsonValue } from "./types";

/** Node glyphs. The names match Cytoscape shapes; other renderers map them to their own geometry. */
export type RenderNodeShape = "ellipse" | "round-rectangle" | "hexagon" | "diamond";

export type RenderEdgeLineStyle = "solid" | "dashed" | "dotted";

export type RenderNodeKind = "data-node" | "container" | "schema-model";

export interface RenderNodeBorder {
  color: string;
  opacity: number;
  width: number;
}

export interface RenderContainer {
  renderAs: string;
  collapsed: boolean;
  memberCount: number;
}

export interface RenderNode {
  id: string;
  kind: RenderNodeKind;
  /** Graph node this entry selects; differs from `id` for container regions. */
  anchorId?: string;
  /** Containing region id, when a container map owns this node. */
  parentId?: string;
  label: string;
  displayLabel: string;
  model: string;
  group?: string;
  color: string;
  shape: RenderNodeShape;
  width: number;
  height: number;
  border: RenderNodeBorder;
  /** Wrapped label width for multi-line schema cards. */
  textWidth?: number;
  container?: RenderContainer;
  props: Record<string, JsonValue>;
}

export interface RenderEdge {
  id: string;
  /** Workspace edge id, for selection; schema edges use the render id. */
  sourceEntityId?: string;
  source: string;
  target: string;
  label: string;
  displayLabel: string;
  model: string;
  group: string;
  width: number;
  lineStyle: RenderEdgeLineStyle;
  color: string;
  opacity: number;
  arrowScale: number;
  selfLoop: boolean;
  props: Record<string, JsonValue>;
}

export interface RenderModel {
  view: GraphView;
  nodes: RenderNode[];
  edges: RenderEdge[];
}

type SchemaNodeModel = { name: string; idField: string; fields: { name: string; valueType: string; required: boolean }[] };

export function buildRenderModel(
  snapshot: FlightDeckSnapshot,
  graphView: GraphView,
  visualProjection: FlightDeckVisualProjection | null,
  containerMap: VisualContainerMap | null
): RenderModel {
  return graphView === "schema"
    ? buildSchemaRenderModel(snapshot, visualProjection)
    : buildDataRenderModel(snapshot, visualProjection, containerMap);
}

function buildSchemaRenderModel(snapshot: FlightDeckSnapshot, visualProjection: FlightDeckVisualProjection | null): RenderModel {
  const nodes: RenderNode[] = schemaNodes(snapshot).map((model) => {
    const hint = schemaNodeProjection(visualProjection, model.name);
    const width = schemaModelWidth(model);
    return {
      id: `schema-node:${model.name}`,
      kind: "schema-model",
      label: hint?.label ?? model.name,
      displayLabel: schemaModelLabel(model, visualProjection),
      model: model.name,
      group: hint?.group ?? model.name,
      color: colorForToken(hint?.colorToken, model.name),
      shape: visualNodeShape(hint?.shape, true),
      width,
      height: schemaModelHeight(model),
      border: visualRoleBorder(hint?.visualRole),
      textWidth: Math.max(120, width - 24),
      props: {
        kind: "node_model",
        idField: model.idField,
        fields: model.fields.map((field) => ({
          name: field.name,
          valueType: field.valueType,
          required: field.required
        }))
      }
    };
  });

  const edges: RenderEdge[] = schemaEdges(snapshot).map((edge, index) => {
    const source = `schema-node:${edge.fromModel}`;
    const target = `schema-node:${edge.toModel}`;
    const selfLoop = source === target;
    const hint = schemaEdgeProjection(visualProjection, edge.model);
    return {
      id: `schema-edge:${edge.model}:${index}`,
      source,
      target,
      label: hint?.label ?? edge.model,
      displayLabel: hint?.label ?? edge.model,
      model: edge.model,
      group: hint?.group ?? edge.model,
      ...edgeStroke(hint),
      selfLoop,
      props: {
        kind: "edge_model",
        fromModel: edge.fromModel,
        toModel: edge.toModel,
        selfLoop
      }
    };
  });

  return { view: "schema", nodes, edges };
}

function buildDataRenderModel(
  snapshot: FlightDeckSnapshot,
  visualProjection: FlightDeckVisualProjection | null,
  containerMap: VisualContainerMap | null
): RenderModel {
  const nodes: RenderNode[] = [];
  const edges: RenderEdge[] = [];
  const regions = new Map(containerMap?.regions.map((region) => [region.id, region]));
  const nodeById = new Map(snapshot.nodes.map((node) => [node.id, node]));

  for (const region of regions.values()) {
    const anchor = nodeById.get(region.anchorId)!;
    const label = projectedNodeLabel(anchor, visualProjection);
    nodes.push({
      id: region.id,
      kind: "container",
      anchorId: anchor.id,
      label,
      displayLabel: `${compactGraphLabel(label)}\n${region.memberIds.length} ${region.memberIds.length === 1 ? "item" : "items"}`,
      model: anchor.model,
      color: colorForToken(region.styleToken ?? schemaNodeProjection(visualProjection, anchor.model)?.colorToken, anchor.model),
      shape: "round-rectangle",
      width: 210,
      height: 64,
      border: { color: "#d5f8ff", opacity: 0.65, width: 1.5 },
      container: { renderAs: region.renderAs, collapsed: region.collapsed, memberCount: region.memberIds.length },
      props: anchor.props
    });
  }

  for (const node of snapshot.nodes) {
    const owner = containerMap?.ownerByNode.get(node.id);
    if (owner && regions.get(owner)?.collapsed) {
      continue;
    }
    const hint = schemaNodeProjection(visualProjection, node.model);
    const label = projectedNodeLabel(node, visualProjection);
    nodes.push({
      id: node.id,
      kind: "data-node",
      ...(owner ? { parentId: owner } : {}),
      label,
      displayLabel: compactGraphLabel(label),
      model: node.model,
      group: hint?.group ?? node.model,
      color: colorForToken(hint?.colorToken, node.model),
      shape: visualNodeShape(hint?.shape, false),
      width: visualNodeWidth(hint?.shape, hint?.detailDensity),
      height: visualNodeHeight(hint?.shape, hint?.detailDensity),
      border: visualRoleBorder(hint?.visualRole),
      props: node.props
    });
  }

  for (const edge of snapshot.edges) {
    if (!nodeById.has(edge.from) || !nodeById.has(edge.to)) {
      continue;
    }
    const fromOwner = containerMap?.ownerByNode.get(edge.from);
    const toOwner = containerMap?.ownerByNode.get(edge.to);
    const source = fromOwner && regions.get(fromOwner)?.collapsed ? fromOwner : edge.from;
    const target = toOwner && regions.get(toOwner)?.collapsed ? toOwner : edge.to;
    if (source === target && (source !== edge.from || target !== edge.to)) {
      continue;
    }
    const selfLoop = edge.from === edge.to;
    const hint = schemaEdgeProjection(visualProjection, edge.model);
    edges.push({
      id: `e${edge.id}`,
      sourceEntityId: edge.id,
      source,
      target,
      label: hint?.label ?? edge.model,
      displayLabel: visualEdgeLabel(edge.model, selfLoop, visualProjection),
      model: edge.model,
      group: hint?.group ?? edge.model,
      ...edgeStroke(hint),
      selfLoop,
      props: { ...edge.props, selfLoop }
    });
  }

  return { view: "data", nodes, edges };
}

function edgeStroke(hint: FlightDeckVisualProjection["edgeModels"][number] | null) {
  return {
    width: visualEdgeWidth(hint?.lineWeight, hint?.styleToken),
    lineStyle: visualEdgeLineStyle(hint?.lineStyle, hint?.styleToken),
    color: visualEdgeColor(hint?.styleToken),
    opacity: visualEdgeOpacity(hint?.directionEmphasis),
    arrowScale: visualArrowScale(hint?.directionEmphasis)
  };
}

/** Group order used by grouped layouts: projection groups when present, else model names. */
export function orderedGroups(
  snapshot: FlightDeckSnapshot,
  projection: FlightDeckVisualProjection | null,
  graphView: GraphView
): string[] {
  if (!projection) {
    return [...snapshot.nodeModels].sort();
  }
  const groups = graphView === "schema"
    ? projection.nodeModels.map((hint) => hint.group)
    : snapshot.nodeModels.map((model) => schemaNodeProjection(projection, model)?.group ?? model);
  return [...new Set(groups)].sort();
}

function schemaNodes(snapshot: FlightDeckSnapshot): SchemaNodeModel[] {
  if (snapshot.schemaNodeModels && snapshot.schemaNodeModels.length > 0) {
    return snapshot.schemaNodeModels;
  }

  return snapshot.nodeModels.map((name) => ({
    name,
    idField: "id",
    fields: inferNodeModelFields(snapshot, name)
  }));
}

function schemaEdges(snapshot: FlightDeckSnapshot) {
  if (snapshot.schemaEdges && snapshot.schemaEdges.length > 0) {
    return snapshot.schemaEdges;
  }

  const nodesById = new Map(snapshot.nodes.map((node) => [node.id, node]));
  const inferredEdges = new Map<string, { model: string; fromModel: string; toModel: string }>();

  for (const edge of snapshot.edges) {
    const from = nodesById.get(edge.from);
    const to = nodesById.get(edge.to);
    if (!from || !to) {
      continue;
    }

    const key = `${edge.model}:${from.model}:${to.model}`;
    inferredEdges.set(key, {
      model: edge.model,
      fromModel: from.model,
      toModel: to.model
    });
  }

  return [...inferredEdges.values()];
}

function schemaNodeProjection(projection: FlightDeckVisualProjection | null, model: string) {
  return projection?.nodeModels.find((hint) => hint.model === model) ?? null;
}

function schemaEdgeProjection(projection: FlightDeckVisualProjection | null, model: string) {
  return projection?.edgeModels.find((hint) => hint.model === model) ?? null;
}

function projectedNodeLabel(
  node: FlightDeckSnapshot["nodes"][number],
  projection: FlightDeckVisualProjection | null
): string {
  const hint = schemaNodeProjection(projection, node.model);
  const semanticField = hint?.detailFields.find((field) => field !== hint.idField && node.props[field] !== undefined);
  if (semanticField) {
    return `${hint?.label ?? node.model}: ${String(node.props[semanticField])}`;
  }
  return node.label;
}

function orderSchemaFields(fields: SchemaNodeModel["fields"], detailFields: string[]) {
  const byName = new Map(fields.map((field) => [field.name, field]));
  const ordered = detailFields.flatMap((name) => byName.get(name) ? [byName.get(name)!] : []);
  const used = new Set(ordered.map((field) => field.name));
  return [
    ...ordered,
    ...fields.filter((field) => !used.has(field.name))
  ];
}

function visualNodeShape(shape: string | undefined, schemaModel: boolean): RenderNodeShape {
  if (schemaModel) {
    return "round-rectangle";
  }
  switch (shape) {
    case "card":
    case "lane":
      return "round-rectangle";
    case "hex":
      return "hexagon";
    case "diamond":
      return "diamond";
    default:
      return "ellipse";
  }
}

function visualNodeWidth(shape: string | undefined, detailDensity: string | undefined): number {
  if (shape === "card") {
    return detailDensity === "rich" ? 46 : 36;
  }
  if (shape === "lane") {
    return 58;
  }
  return detailDensity === "rich" ? 24 : 16;
}

function visualNodeHeight(shape: string | undefined, detailDensity: string | undefined): number {
  if (shape === "card") {
    return detailDensity === "rich" ? 28 : 22;
  }
  if (shape === "lane") {
    return 20;
  }
  return detailDensity === "rich" ? 24 : 16;
}

function visualRoleBorder(role: string | undefined): RenderNodeBorder {
  const emphasised = Boolean(role && role !== "generated");
  return {
    color: visualRoleBorderColor(role),
    opacity: emphasised ? 0.88 : 0.32,
    width: emphasised ? 2.2 : 1
  };
}

function visualRoleBorderColor(role: string | undefined): string {
  switch (role) {
    case "anchor":
      return "#ffd166";
    case "risk":
      return "#ff6a3d";
    case "decision":
      return "#d5f8ff";
    case "evidence":
      return "#89d59b";
    case "actor":
      return "#c6a8ff";
    default:
      return "#d5f8ff";
  }
}

function visualEdgeLabel(model: string, isSelfLoop: boolean, projection: FlightDeckVisualProjection | null): string {
  const hint = schemaEdgeProjection(projection, model);
  const label = hint?.label ?? model;
  switch (hint?.labelVisibility) {
    case "always":
      return label;
    case "hidden":
      return "";
    case "self-loops":
      return isSelfLoop ? label : "";
    default:
      return isSelfLoop ? label : "";
  }
}

function visualEdgeWidth(weight: string | undefined, styleToken: string | undefined): number {
  if (weight === "strong" || styleToken === "warning") {
    return 2.4;
  }
  if (weight === "fine") {
    return 0.8;
  }
  return styleToken === "dependency" || styleToken === "evidence" ? 1.7 : 1;
}

function visualEdgeLineStyle(lineStyle: string | undefined, styleToken: string | undefined): RenderEdgeLineStyle {
  if (lineStyle === "dashed" || styleToken === "dependency") {
    return "dashed";
  }
  if (lineStyle === "dotted" || styleToken === "evidence") {
    return "dotted";
  }
  return "solid";
}

function visualEdgeColor(styleToken: string | undefined): string {
  switch (styleToken) {
    case "warning":
      return "#ff6a3d";
    case "evidence":
      return "#89d59b";
    case "dependency":
      return "#ffd166";
    default:
      return "#536675";
  }
}

function visualEdgeOpacity(directionEmphasis: string | undefined): number {
  if (directionEmphasis === "strong") {
    return 0.9;
  }
  if (directionEmphasis === "muted") {
    return 0.32;
  }
  return 0.56;
}

function visualArrowScale(directionEmphasis: string | undefined): number {
  if (directionEmphasis === "strong") {
    return 0.9;
  }
  if (directionEmphasis === "muted") {
    return 0.45;
  }
  return 0.62;
}

function compactGraphLabel(label: string): string {
  const withoutModelPrefix = label.replace(/^[A-Za-z][A-Za-z0-9_]*:\s*/, "");
  if (withoutModelPrefix.length <= 34) {
    return withoutModelPrefix;
  }
  return `${withoutModelPrefix.slice(0, 31)}...`;
}

function schemaModelLabel(model: SchemaNodeModel, visualProjection: FlightDeckVisualProjection | null): string {
  const hint = schemaNodeProjection(visualProjection, model.name);
  const orderedFields = orderSchemaFields(model.fields, hint?.detailFields ?? []);
  const fieldLines = orderedFields.length > 0
    ? orderedFields.slice(0, 7).map((field) => {
        const optional = field.required ? "" : "?";
        return `${field.name}${optional}: ${field.valueType}`;
      })
    : [`${model.idField}: id`];
  const omitted = orderedFields.length > fieldLines.length
    ? [`+${orderedFields.length - fieldLines.length} more`]
    : [];

  return [hint?.label ?? model.name, "----------", ...fieldLines, ...omitted].join("\n");
}

function schemaModelWidth(model: SchemaNodeModel): number {
  const longestLine = schemaModelLabel(model, null)
    .split("\n")
    .reduce((longest, line) => Math.max(longest, line.length), 0);
  return clamp(longestLine * 6.8 + 24, 140, 260);
}

function schemaModelHeight(model: SchemaNodeModel): number {
  const lineCount = schemaModelLabel(model, null).split("\n").length;
  return clamp(lineCount * 14.4 + 18, 64, 180);
}

function inferNodeModelFields(snapshot: FlightDeckSnapshot, modelName: string) {
  const fields = new Map<string, { name: string; valueType: string; required: boolean }>();
  for (const node of snapshot.nodes) {
    if (node.model !== modelName) {
      continue;
    }
    for (const [name, value] of Object.entries(node.props)) {
      if (!fields.has(name)) {
        fields.set(name, {
          name,
          valueType: jsonValueType(value),
          required: false
        });
      }
    }
  }
  return [...fields.values()].sort((left, right) => left.name.localeCompare(right.name));
}

function jsonValueType(value: JsonValue): string {
  if (value === null) {
    return "unknown";
  }
  if (Array.isArray(value)) {
    return "array";
  }
  if (typeof value === "object") {
    return "object";
  }
  return typeof value;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}
