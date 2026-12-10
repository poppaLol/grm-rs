// Maps the renderer-neutral RenderModel onto 3D force-graph data.
//
// Pure data only (no three.js imports) so the mapping is unit-testable in Node.
// Graph3DCanvas turns these entries into meshes and lines.

import type { RenderEdge, RenderModel, RenderNode } from "./renderModel";

export type Node3DGeometry = "sphere" | "box" | "hex-prism" | "octahedron";

export interface Graph3DNode {
  id: string;
  render: RenderNode;
  geometry: Node3DGeometry;
  radius: number;
  /** See-through volume, used for container regions. */
  translucent: boolean;
  /** Emphasis shell for projection roles such as anchor, risk, or evidence. */
  halo: { color: string; opacity: number } | null;
  /** Always-visible text for sparse structural nodes; data nodes use hover tooltips instead. */
  label: string | null;
}

export interface Graph3DLink {
  id: string;
  source: string;
  target: string;
  /** Null for synthetic membership links between a container and its members. */
  render: RenderEdge | null;
  membership: boolean;
  color: string;
  opacity: number;
  width: number;
  /** Dashed and dotted 2D strokes become moving particles: flow reads better than dashes in 3D. */
  particles: number;
  arrowLength: number;
  curvature: number;
}

export interface Graph3DData {
  nodes: Graph3DNode[];
  links: Graph3DLink[];
  /** Preferred link length: schema graphs are small and need room for their labels. */
  linkDistance: number;
}

const GEOMETRY_BY_SHAPE: Record<RenderNode["shape"], Node3DGeometry> = {
  ellipse: "sphere",
  "round-rectangle": "box",
  hexagon: "hex-prism",
  diamond: "octahedron"
};

export function toGraph3DData(model: RenderModel): Graph3DData {
  const nodes = model.nodes.map(toGraph3DNode);
  const nodeIds = new Set(nodes.map((node) => node.id));
  const byId = new Map(model.nodes.map((node) => [node.id, node]));
  const links: Graph3DLink[] = [];

  for (const node of model.nodes) {
    const parent = node.parentId ? byId.get(node.parentId) : undefined;
    if (!parent) {
      continue;
    }
    links.push({
      id: `member:${parent.id}:${node.id}`,
      source: parent.id,
      target: node.id,
      render: null,
      membership: true,
      color: parent.color,
      opacity: 0.14,
      width: 0,
      particles: 0,
      arrowLength: 0,
      curvature: 0
    });
  }

  // Parallel edges between the same pair fan out instead of overlapping.
  const pairCounts = new Map<string, number>();
  for (const edge of model.edges) {
    if (!nodeIds.has(edge.source) || !nodeIds.has(edge.target)) {
      continue;
    }
    const pair = [edge.source, edge.target].sort().join("\u0000");
    const ordinal = pairCounts.get(pair) ?? 0;
    pairCounts.set(pair, ordinal + 1);
    links.push({
      id: edge.id,
      source: edge.source,
      target: edge.target,
      render: edge,
      membership: false,
      color: edge.color,
      opacity: edge.opacity,
      // Ordinary links are 1px lines; only emphasised links pay for tube geometry and arrowheads.
      width: emphasisedEdge(edge) ? round(edge.width * 0.35) : 0,
      particles: edge.lineStyle === "dashed" ? 2 : edge.lineStyle === "dotted" ? 4 : 0,
      arrowLength: emphasisedEdge(edge) || edge.arrowScale >= 0.9 ? round(3.5 * edge.arrowScale) : 0,
      curvature: edge.selfLoop ? 0.8 : round(ordinal * 0.18)
    });
  }

  return { nodes, links, linkDistance: model.view === "schema" ? 90 : 30 };
}

function toGraph3DNode(node: RenderNode): Graph3DNode {
  if (node.kind === "container") {
    const members = node.container?.memberCount ?? 0;
    return {
      id: node.id,
      render: node,
      geometry: "sphere",
      radius: round(clamp(8 + Math.sqrt(members) * 4, 10, 30)),
      translucent: !node.container?.collapsed,
      halo: null,
      label: node.displayLabel.replace("\n", " · ")
    };
  }
  if (node.kind === "schema-model") {
    return {
      id: node.id,
      render: node,
      geometry: "box",
      radius: 7,
      translucent: false,
      halo: null,
      label: node.label
    };
  }
  const emphasised = node.border.width > 1.5;
  return {
    id: node.id,
    render: node,
    geometry: GEOMETRY_BY_SHAPE[node.shape],
    radius: round(clamp(Math.sqrt(node.width * node.height) / 3.2, 3, 16)),
    translucent: false,
    halo: emphasised ? { color: node.border.color, opacity: round(node.border.opacity * 0.45) } : null,
    label: null
  };
}

// Tubes, arrows, and particles are per-link draw calls; reserve them for links the projection emphasises.
function emphasisedEdge(edge: RenderEdge): boolean {
  return edge.width >= 1.7;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}
