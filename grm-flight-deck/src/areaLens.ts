// Area lenses for the 3D box layout: what decides a record's box (its model, or the
// workstream it belongs to) and which floor of that box it sits on (lifecycle status or
// risk severity). Pure functions over the 3D data, so they are unit-testable in Node.

import type { Graph3DData } from "./graph3dModel";
import { colorForModel } from "./modelColors";
import { planBoxes, type BoxCell, type BoxPlanNode, type FloorSpec, type ModelBoxPlan, type Vec3 } from "./modelBoxes";
import { BAND_COLORS, bandOfRenderNode, type BandView } from "./orderedBands";

export type BoxGrouping = "model" | "workstream";
export type BoxFloors = "none" | "status" | "severity";

/** Workstreams are anchored on roadmap items, the shape both project memories share. */
export const WORKSTREAM_ANCHOR_MODEL = "RoadmapItem";
/** Records reach a workstream through at most this many links. */
const WORKSTREAM_DEPTH = 2;
/** A record linked to more workstreams than this is a hub (e.g. the product context): it
 * belongs to none and is not walked through, or every workstream would merge. */
const WORKSTREAM_HUB_LIMIT = 3;

export const SHARED_BOX_KEY = "shared";
export const OUTSIDE_BOX_KEY = "outside";

export type WorkstreamMembership =
  | { kind: "workstream"; anchorId: string }
  | { kind: "shared"; anchorIds: string[] }
  | { kind: "none" };

/**
 * Assigns each record to the nearest workstream anchor within WORKSTREAM_DEPTH links,
 * ignoring direction. Paths never pass through another anchor or a hub. Records equally
 * near several anchors are shared; records out of reach belong to none.
 */
export function assignWorkstreams(
  nodes: { id: string; model: string }[],
  links: { source: string; target: string }[],
  anchorModel = WORKSTREAM_ANCHOR_MODEL
): Map<string, WorkstreamMembership> {
  const ids = new Set(nodes.map((node) => node.id));
  const adjacency = new Map<string, Set<string>>(nodes.map((node) => [node.id, new Set<string>()]));
  for (const link of links) {
    if (link.source === link.target || !ids.has(link.source) || !ids.has(link.target)) continue;
    adjacency.get(link.source)!.add(link.target);
    adjacency.get(link.target)!.add(link.source);
  }
  const anchors = new Set(nodes.filter((node) => node.model === anchorModel).map((node) => node.id));
  const hubs = new Set(nodes
    .filter((node) => !anchors.has(node.id) && [...adjacency.get(node.id)!].filter((id) => anchors.has(id)).length > WORKSTREAM_HUB_LIMIT)
    .map((node) => node.id));

  const owners = new Map<string, Set<string>>([...anchors].map((id) => [id, new Set([id])]));
  let frontier = [...anchors];
  for (let depth = 1; depth <= WORKSTREAM_DEPTH; depth += 1) {
    const reached = new Map<string, Set<string>>();
    for (const id of frontier) {
      for (const neighbour of adjacency.get(id)!) {
        if (owners.has(neighbour) || hubs.has(neighbour)) continue;
        const set = reached.get(neighbour) ?? new Set<string>();
        for (const owner of owners.get(id)!) set.add(owner);
        reached.set(neighbour, set);
      }
    }
    for (const [id, set] of reached) owners.set(id, set);
    frontier = [...reached.keys()];
  }

  const result = new Map<string, WorkstreamMembership>();
  for (const node of nodes) {
    const set = owners.get(node.id);
    if (!set || set.size === 0) {
      result.set(node.id, { kind: "none" });
    } else if (set.size === 1) {
      result.set(node.id, { kind: "workstream", anchorId: [...set][0] });
    } else {
      result.set(node.id, { kind: "shared", anchorIds: [...set].sort() });
    }
  }
  return result;
}

// Floors are listed bottom to top.
export const STATUS_FLOORS: FloorSpec = {
  keys: ["unknown", "planned", "active", "done"],
  labels: ["no status", "planned", "in progress", "done"],
  colors: ["#5c6b73", "#6db6e8", "#d19a4a", "#2dbe8f"]
};

export const SEVERITY_FLOORS: FloorSpec = {
  keys: ["none", "low", "medium", "high", "critical"],
  labels: ["no risk", "low", "medium", "high", "critical"],
  colors: ["#5c6b73", "#2f9fd0", "#c9a227", "#e07b39", "#d64550"]
};

const DONE_PREFIXES = ["complete", "merged", "done", "closed", "resolved", "answered", "accepted", "proven", "shipped", "mitigated", "superseded"];
const ACTIVE_PREFIXES = ["active", "in-progress", "in progress", "in-review", "in review", "review", "implement", "partial", "confirmed", "started", "blocked"];
const PLANNED_PREFIXES = ["proposed", "open", "next", "ready", "approved", "pending", "planned", "idea", "deferred", "recommended", "strategic", "todo", "backlog", "draft"];

/** Maps free-text statuses ("planned - next slice", "completed - issue closed") onto lifecycle stages. */
export function statusStage(status: unknown): string {
  if (typeof status !== "string") return "unknown";
  const value = status.trim().toLowerCase();
  if (DONE_PREFIXES.some((prefix) => value.startsWith(prefix))) return "done";
  if (ACTIVE_PREFIXES.some((prefix) => value.startsWith(prefix))) return "active";
  if (PLANNED_PREFIXES.some((prefix) => value.startsWith(prefix))) return "planned";
  return "unknown";
}

const SEVERITY_RANK: Record<string, number> = { low: 1, medium: 2, high: 3, critical: 4 };

export function severityLevel(severity: unknown): string {
  if (typeof severity !== "string") return "none";
  const value = severity.trim().toLowerCase();
  return SEVERITY_RANK[value] ? value : "none";
}

/**
 * A record's own severity, or else the highest severity among the records it links to
 * directly, so work carrying a critical risk rises with that risk.
 */
export function derivedSeverity(
  nodes: { id: string; props: Record<string, unknown> }[],
  links: { source: string; target: string }[]
): Map<string, string> {
  const own = new Map(nodes.map((node) => [node.id, severityLevel(node.props.severity)]));
  const result = new Map(own);
  const raise = (id: string, level: string) => {
    if (own.get(id) !== "none") return;
    const current = result.get(id) ?? "none";
    if ((SEVERITY_RANK[level] ?? 0) > (SEVERITY_RANK[current] ?? 0)) result.set(id, level);
  };
  for (const link of links) {
    if (!own.has(link.source) || !own.has(link.target)) continue;
    raise(link.source, own.get(link.target)!);
    raise(link.target, own.get(link.source)!);
  }
  return result;
}

/** Builds the box plan for the 3D data view under the chosen grouping and floors. */
export function buildBoxPlan(data: Graph3DData, grouping: BoxGrouping, floors: BoxFloors): ModelBoxPlan {
  const links = data.links.filter((link) => !link.membership).map((link) => ({ source: link.source, target: link.target }));
  const records = data.nodes.map((node) => ({ id: node.id, model: node.render.model, props: node.render.props as Record<string, unknown> }));
  // Workstream boxes are named by the roadmap item's own title, without the projection prefix.
  const labels = new Map(data.nodes.map((node) => {
    const title = node.render.props.title;
    return [node.id, typeof title === "string" && title.trim() ? title.trim() : node.render.label];
  }));

  const workstreams = grouping === "workstream" && hasWorkstreams(data) ? assignWorkstreams(records, links) : null;
  const severities = floors === "severity" ? derivedSeverity(records, links) : null;

  const drawn = new Set(data.nodes.map((node) => node.id));
  const inputs: BoxPlanNode[] = data.nodes.map((node) => {
    // An open container region sits with the record it stands for. A collapsed region hides
    // that record and takes over its links, so it is grouped by its own id.
    const anchorId = node.render.kind === "container" ? node.render.anchorId : undefined;
    const groupId = anchorId && drawn.has(anchorId) ? anchorId : node.id;
    const floor = floors === "status" ? statusStage(node.render.props.status)
      : severities ? severities.get(node.id) ?? "none"
      : undefined;
    const membership = workstreams?.get(groupId);
    if (membership?.kind === "workstream") {
      return { id: node.id, box: `workstream:${membership.anchorId}`, label: labels.get(membership.anchorId) ?? membership.anchorId, color: colorForModel(membership.anchorId), floor };
    }
    if (membership?.kind === "shared") {
      return { id: node.id, box: SHARED_BOX_KEY, label: "Shared across workstreams", color: "#9aa7ad", floor };
    }
    if (membership?.kind === "none") {
      // One box for everything out of reach (threats, trust boundaries, product direction...),
      // rather than a scatter of small per-model boxes.
      return { id: node.id, box: OUTSIDE_BOX_KEY, label: "Outside workstreams", color: "#7d8b91", floor };
    }
    return { id: node.id, box: `model:${node.render.model}`, label: node.render.model, color: node.render.color, floor };
  });

  const spec = floors === "status" ? STATUS_FLOORS : floors === "severity" ? SEVERITY_FLOORS : null;
  return planBoxes(inputs, links, spec);
}

/**
 * Builds the box plan for ordered bands: one box per band, in band order along the ground
 * (left to right for columns, front to back for rows), with the usual optional floors.
 */
export function buildBandBoxPlan(data: Graph3DData, view: BandView, floors: BoxFloors): ModelBoxPlan {
  const links = data.links.filter((link) => !link.membership).map((link) => ({ source: link.source, target: link.target }));
  const records = data.nodes.map((node) => ({ id: node.id, model: node.render.model, props: node.render.props as Record<string, unknown> }));
  const severities = floors === "severity" ? derivedSeverity(records, links) : null;
  const bands = new Map(view.plan.bands.map((band) => [band.key, band]));
  const inputs: BoxPlanNode[] = data.nodes.map((node) => {
    const key = bandOfRenderNode(view, node.id, node.render.kind === "container" ? node.render.anchorId : undefined) ?? "band:unplaced";
    const band = bands.get(key);
    const floor = floors === "status" ? statusStage(node.render.props.status)
      : severities ? severities.get(node.id) ?? "none"
      : undefined;
    return { id: node.id, box: key, label: band?.label ?? "Unplaced", color: band ? BAND_COLORS[band.kind] : "#5c6b73", floor };
  });
  const spec = floors === "status" ? STATUS_FLOORS : floors === "severity" ? SEVERITY_FLOORS : null;
  const plan = planBoxes(inputs, links, spec, { keys: view.plan.bands.map((band) => band.key), axis: view.settings.orientation === "columns" ? "x" : "z" });

  // Banded records hold their place in band order, so links can be drawn as tidy arches:
  // a grid facing the camera in each cell, read top to bottom then left to right.
  const drawn = new Set(data.nodes.map((node) => node.id));
  const collapsedByAnchor = new Map(view.containerMap?.regions.filter((region) => region.collapsed).map((region) => [region.anchorId, region.id]));
  const byCell = new Map<BoxCell, string[]>();
  for (const band of view.plan.bands) {
    for (const memberId of band.memberIds) {
      const id = collapsedByAnchor.get(memberId) ?? memberId;
      const cell = plan.cellOf.get(id);
      if (!cell || !drawn.has(id)) continue;
      byCell.set(cell, [...(byCell.get(cell) ?? []), id]);
    }
  }
  const pins = new Map<string, Vec3>();
  for (const [cell, ids] of byCell) {
    const columns = Math.max(1, Math.ceil(Math.sqrt(ids.length * cell.size.x / cell.size.y)));
    const rows = Math.ceil(ids.length / columns);
    ids.forEach((id, i) => {
      const column = Math.floor(i / rows);
      const row = i % rows;
      pins.set(id, {
        x: round2(cell.center.x + ((column + 0.5) / columns - 0.5) * cell.size.x * 0.8),
        y: round2(cell.center.y + (0.5 - (row + 0.5) / rows) * cell.size.y * 0.8),
        z: cell.center.z
      });
    });
  }
  return { ...plan, pins };
}

function round2(value: number): number {
  return Math.round(value * 100) / 100;
}

export function hasWorkstreams(data: Graph3DData): boolean {
  return data.nodes.some((node) => node.render.model === WORKSTREAM_ANCHOR_MODEL);
}
