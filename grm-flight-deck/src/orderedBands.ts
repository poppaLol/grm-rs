// Ordered bands: records of one chosen model, put into one band per value of a chosen field,
// with the bands in order (numbers ascending, dates by time, text alphabetically, missing
// values last). An optional status field pulls finished records into a first band and parked
// ones into a last band, so a roadmap reads "done so far -> next -> later -> parked".
// The same plan drives the 2D lanes and the 3D boxes. Status lanes (2D) and status floors (3D)
// cut across the bands: one lane per status group, with the records of each lane still in band
// order. Which group a record is in, and the order of values, come from statusGroups.ts.
// Pure and deterministic, so it can be unit-tested in Node.

import { buildVisualContainerMap, type VisualContainerMap } from "./containerMap";
import type { VisualProjectionContainerOverlay } from "./projectionOverlay";
import {
  DEFAULT_STATUS_FIELD,
  groupByStatus,
  orderByField,
  recordStatusGroup,
  type OrderScale,
  type SortKey,
  type StatusGroupKey,
  type StatusGroupMembers
} from "./statusGroups";
import type { FlightDeckNode, FlightDeckSnapshot } from "./types";

export { orderScale, type OrderScale } from "./statusGroups";

export type BandOrientation = "columns" | "rows";
/** show: first and last bands drawn; hide: their records left out; off: no status grouping. */
export type BandGrouping = "show" | "hide" | "off";
export type BandOthers = "hide" | "show";

/** Stored band settings. Every value is a string so the overlay sanitiser keeps it. */
export interface BandSettingsOverlay {
  model?: string;
  field?: string;
  statusField?: string;
  grouping?: string;
  others?: string;
  orientation?: string;
}

export interface BandSettings {
  model: string;
  field: string;
  /** The field holding the band model's status; empty when the model has none. */
  statusField: string;
  /** How finished and parked records are banded; "off" also when there is no status field. */
  grouping: BandGrouping;
  others: BandOthers;
  orientation: BandOrientation;
}

export type BandKind = "first" | "value" | "missing" | "last" | "other";

export interface Band {
  key: string;
  label: string;
  caption: string;
  kind: BandKind;
  /** Records of the band, in order: by the field's value, then label, then id. */
  memberIds: string[];
}

export interface BandPlan {
  bands: Band[];
  /** Record id -> band key. */
  bandOf: Map<string, string>;
  scale: OrderScale;
}

export const FIRST_BAND_KEY = "band:first";
export const LAST_BAND_KEY = "band:last";
export const MISSING_BAND_KEY = "band:missing";
export const OTHER_BAND_KEY = "band:other";

export const BAND_COLORS: Record<BandKind, string> = {
  first: "#2dbe8f",
  value: "#6db6e8",
  missing: "#8a7fb8",
  last: "#7d8b91",
  other: "#5c6b73"
};

/** Fields offered for a model: its schema fields, or else the properties its records carry. */
export function bandFieldOptions(snapshot: FlightDeckSnapshot, model: string): { name: string; valueType: string }[] {
  const schema = snapshot.schemaNodeModels?.find((entry) => entry.name === model);
  if (schema && schema.fields.length > 0) {
    return schema.fields.map((field) => ({ name: field.name, valueType: field.valueType }));
  }
  const names = new Set<string>();
  for (const node of snapshot.nodes) {
    if (node.model === model) Object.keys(node.props).forEach((name) => names.add(name));
  }
  return [...names].sort().map((name) => ({ name, valueType: "" }));
}

/** Models offered for bands: schema models, or else the models present in the snapshot. */
export function bandModelOptions(snapshot: FlightDeckSnapshot): string[] {
  const names = snapshot.schemaNodeModels?.map((model) => model.name) ?? [];
  return [...new Set([...names, ...snapshot.nodeModels])].sort();
}

/**
 * Fills in the stored settings against the snapshot. Returns null until a model and an
 * ordering field that the snapshot knows have been chosen. The status field is the one chosen,
 * or else the default status field when the model has it; it is kept when the first and last
 * bands are switched off, since the status lanes and floors still read it.
 */
export function resolveBandSettings(stored: BandSettingsOverlay | undefined, snapshot: FlightDeckSnapshot): BandSettings | null {
  const model = stored?.model ?? "";
  if (!model || !bandModelOptions(snapshot).includes(model)) return null;
  const fields = bandFieldOptions(snapshot, model).map((field) => field.name);
  const field = stored?.field ?? "";
  if (!field || !fields.includes(field)) return null;
  const grouping: BandGrouping = stored?.grouping === "hide" || stored?.grouping === "off" ? stored.grouping : "show";
  const statusField = stored?.statusField && fields.includes(stored.statusField) ? stored.statusField
    : fields.includes(DEFAULT_STATUS_FIELD) ? DEFAULT_STATUS_FIELD : "";
  return {
    model,
    field,
    statusField,
    grouping: statusField ? grouping : "off",
    others: stored?.others === "show" ? "show" : "hide",
    orientation: stored?.orientation === "rows" ? "rows" : "columns"
  };
}

function bandKeyOf(key: SortKey): string {
  return key.kind === "text" ? `band:value:${key.value.toLowerCase()}` : `band:value:${key.value}`;
}

function count(n: number): string {
  return `${n} ${n === 1 ? "item" : "items"}`;
}

export function planBands(
  nodes: Pick<FlightDeckNode, "id" | "model" | "label" | "props">[],
  settings: BandSettings,
  valueType = ""
): BandPlan {
  const { ordered, scale, keyOf } = orderByField(nodes.filter((node) => node.model === settings.model), settings.field, valueType);

  const first: string[] = [];
  const last: string[] = [];
  const missing: string[] = [];
  const values = new Map<string, { key: SortKey; ids: string[] }>();
  for (const node of ordered) {
    const group = settings.statusField && settings.grouping !== "off" ? recordStatusGroup(node.props, settings.statusField) : null;
    if (group === "done") { first.push(node.id); continue; }
    if (group === "parked") { last.push(node.id); continue; }
    const key = keyOf.get(node.id)!;
    if (key === null) { missing.push(node.id); continue; }
    const bandKey = bandKeyOf(key);
    const band = values.get(bandKey) ?? { key, ids: [] };
    band.ids.push(node.id);
    values.set(bandKey, band);
  }

  const bands: Band[] = [];
  const showGrouped = settings.grouping === "show";
  if (showGrouped && first.length > 0) {
    bands.push({ key: FIRST_BAND_KEY, label: "Completed", caption: `${count(first.length)}, by ${settings.field}`, kind: "first", memberIds: first });
  }
  for (const [key, band] of values) {
    const label = band.key.kind === "number" ? `${settings.field} ${band.key.text}` : band.key.text;
    bands.push({ key, label, caption: count(band.ids.length), kind: "value", memberIds: band.ids });
  }
  if (missing.length > 0) {
    bands.push({ key: MISSING_BAND_KEY, label: `No ${settings.field}`, caption: count(missing.length), kind: "missing", memberIds: missing });
  }
  if (showGrouped && last.length > 0) {
    bands.push({ key: LAST_BAND_KEY, label: "Parked", caption: count(last.length), kind: "last", memberIds: last });
  }
  const bandOf = new Map<string, string>();
  for (const band of bands) band.memberIds.forEach((id) => bandOf.set(id, band.key));
  return { bands, bandOf, scale };
}

export interface BandView {
  settings: BandSettings;
  plan: BandPlan;
  /** The snapshot cut down to what the bands draw: their records, those records' children, and, when shown, everything else. */
  snapshot: FlightDeckSnapshot;
  /** Container regions whose anchor is a banded record. */
  containerMap: VisualContainerMap | null;
  /** The status group of every drawn record, by id. The 2D lanes and the 3D floors both read it. */
  statusOf: Map<string, StatusGroupKey>;
  /** The status groups that hold a banded record, in group order; each group's records in band order. */
  statusGroups: StatusGroupMembers[];
  /** Whether any record of the band model carries a status. Without one there are no status lanes. */
  hasStatus: boolean;
}

/**
 * Builds the band view for a snapshot. Container rules whose parent is the banded model put
 * children inside their record's card; a rule from the model to itself is ignored, since it
 * would pull records out of their own bands.
 */
export function buildBandView(
  snapshot: FlightDeckSnapshot,
  stored: BandSettingsOverlay | undefined,
  containers: Record<string, VisualProjectionContainerOverlay>
): BandView | null {
  const settings = resolveBandSettings(stored, snapshot);
  if (!settings) return null;
  const valueType = bandFieldOptions(snapshot, settings.model).find((field) => field.name === settings.field)?.valueType ?? "";
  const plan = planBands(snapshot.nodes, settings, valueType);

  const banded = new Set(plan.bandOf.keys());
  const rules = Object.fromEntries(Object.entries(containers)
    .filter(([, rule]) => rule.parentModel === settings.model && rule.childModel !== settings.model));
  const candidates = snapshot.nodes.filter((node) => node.model !== settings.model || banded.has(node.id));
  const ruleMap = Object.keys(rules).length > 0
    ? buildVisualContainerMap({ ...snapshot, nodes: candidates }, rules)
    : null;
  const regions = ruleMap?.regions.filter((region) => banded.has(region.anchorId)) ?? [];
  const containerMap = regions.length > 0 ? {
    regions,
    ownerByNode: new Map(regions.flatMap((region) => [region.anchorId, ...region.memberIds].map((id) => [id, region.id] as [string, string])))
  } : null;

  untangleBands(plan, snapshot.edges);

  const keep = new Set(banded);
  for (const region of regions) region.memberIds.forEach((id) => keep.add(id));
  if (settings.others === "show") {
    const others = snapshot.nodes.filter((node) => !keep.has(node.id) && node.model !== settings.model).map((node) => node.id);
    if (others.length > 0) {
      plan.bands.push({ key: OTHER_BAND_KEY, label: "Other records", caption: count(others.length), kind: "other", memberIds: others });
      others.forEach((id) => { keep.add(id); plan.bandOf.set(id, OTHER_BAND_KEY); });
    }
  }
  // Status groups. The band model's records are read by its status field; any other record
  // drawn with them (a card's children, the other-records band) by the default status field.
  const nodes = snapshot.nodes.filter((node) => keep.has(node.id));
  const statusFieldOf = (node: { model: string }) => node.model === settings.model ? settings.statusField : DEFAULT_STATUS_FIELD;
  const byId = new Map(nodes.map((node) => [node.id, node]));
  const inBandOrder = plan.bands.flatMap((band) => band.memberIds).map((id) => byId.get(id)!).filter(Boolean);
  const grouping = groupByStatus(inBandOrder, statusFieldOf);
  return {
    settings,
    plan,
    snapshot: {
      ...snapshot,
      nodes,
      edges: snapshot.edges.filter((edge) => keep.has(edge.from) && keep.has(edge.to))
    },
    containerMap,
    statusOf: groupByStatus(nodes, statusFieldOf).groupOf,
    statusGroups: grouping.groups,
    hasStatus: inBandOrder.some((node) => node.model === settings.model && grouping.groupOf.get(node.id) !== "none")
  };
}

/** The record a drawn node stands for: itself, or the record whose card or region holds it. */
function recordOfRenderNode(view: BandView, id: string, anchorId?: string): string {
  if (view.plan.bandOf.has(id)) return id;
  if (anchorId) return anchorId;
  const owner = view.containerMap?.ownerByNode.get(id);
  const region = owner ? view.containerMap?.regions.find((entry) => entry.id === owner) : undefined;
  return region ? region.anchorId : id;
}

/** The status lane a drawn record or region sits in: its own, or its region anchor's. */
export function statusLaneOfRenderNode(view: BandView, id: string, anchorId?: string): StatusGroupKey {
  return view.statusOf.get(recordOfRenderNode(view, id, anchorId)) ?? "none";
}

/**
 * Reorders records within their bands so linked records sit level with each other, the usual
 * layered-graph heuristic: sweep the bands, placing each record at the mean slot of its linked
 * records in the bands already swept. Records with no such links keep their place. The order
 * with the least total slot distance across links wins, the plain order included, so this
 * never makes the drawing worse by that measure.
 */
export function untangleBands(plan: BandPlan, edges: { from: string; to: string }[]): void {
  const bandIndex = new Map(plan.bands.map((band, i) => [band.key, i]));
  const neighbours = new Map<string, string[]>();
  for (const edge of edges) {
    const a = plan.bandOf.get(edge.from);
    const b = plan.bandOf.get(edge.to);
    if (a === undefined || b === undefined || a === b) continue;
    neighbours.set(edge.from, [...(neighbours.get(edge.from) ?? []), edge.to]);
    neighbours.set(edge.to, [...(neighbours.get(edge.to) ?? []), edge.from]);
  }
  if (neighbours.size === 0) return;

  const slotsOf = (order: string[][]) => new Map(order.flatMap((ids) => ids.map((id, slot) => [id, slot] as [string, number])));
  const cost = (order: string[][]) => {
    const slot = slotsOf(order);
    let total = 0;
    for (const [id, linked] of neighbours) for (const other of linked) total += Math.abs(slot.get(id)! - slot.get(other)!);
    return total;
  };
  const sweep = (order: string[][], forward: boolean): string[][] => {
    const next = order.map((ids) => [...ids]);
    const indices = forward ? next.map((_, i) => i) : next.map((_, i) => next.length - 1 - i);
    for (const b of indices) {
      const slot = slotsOf(next);
      const keyed = next[b].map((id, current) => {
        const placed = (neighbours.get(id) ?? []).filter((other) => {
          const ob = bandIndex.get(plan.bandOf.get(other)!)!;
          return forward ? ob < b : ob > b;
        });
        const key = placed.length > 0 ? placed.reduce((sum, other) => sum + slot.get(other)!, 0) / placed.length : current;
        return { id, key, current };
      });
      keyed.sort((x, y) => x.key - y.key || x.current - y.current);
      next[b] = keyed.map((entry) => entry.id);
    }
    return next;
  };

  let best = plan.bands.map((band) => band.memberIds);
  let bestCost = cost(best);
  let order = best;
  for (const forward of [true, false, true, false]) {
    order = sweep(order, forward);
    const value = cost(order);
    if (value < bestCost) { best = order; bestCost = value; }
  }
  plan.bands.forEach((band, i) => { band.memberIds = best[i]; });
}

/** The band a drawn record or region sits in: its own, or its region anchor's. */
export function bandOfRenderNode(view: BandView, id: string, anchorId?: string): string | undefined {
  const own = view.plan.bandOf.get(id);
  if (own) return own;
  if (anchorId) return view.plan.bandOf.get(anchorId);
  const owner = view.containerMap?.ownerByNode.get(id);
  const region = owner ? view.containerMap?.regions.find((entry) => entry.id === owner) : undefined;
  return region ? view.plan.bandOf.get(region.anchorId) : undefined;
}

// 2D lane layout.

export interface LaneRect {
  key: string;
  label: string;
  caption: string;
  kind: BandKind;
  /** Centre and full size. */
  x: number;
  y: number;
  width: number;
  height: number;
  /** Centre of the header area, where the band's label goes. */
  headerX: number;
  headerY: number;
}

/** A status lane: a strip across every band, holding the records of one status group. */
export interface StatusLaneRect {
  key: StatusGroupKey;
  label: string;
  color: string;
  count: number;
  /** Centre and full size, the label's gutter included. */
  x: number;
  y: number;
  width: number;
  height: number;
  /** Centre of the gutter, where the lane's label goes. */
  headerX: number;
  headerY: number;
  /** The widest the label may be drawn before it wraps. */
  labelWidth: number;
}

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface BandLayout {
  lanes: LaneRect[];
  /** One per status group in use, in group order; empty when status lanes are not drawn. */
  statusLanes: StatusLaneRect[];
  /** Where a band crosses a status lane, by `cellKey`; empty when status lanes are not drawn. */
  cells: Map<string, Rect>;
  /** Positions for every drawn record and collapsed region; open regions size to their children. */
  positions: Record<string, { x: number; y: number }>;
}

export const CARD_WIDTH = 210;
export const CARD_HEIGHT = 56;
const CHILD_WIDTH = 74;
const CHILD_HEIGHT = 62;
const CHILD_COLUMNS = 3;
const BLOCK_PADDING = 18;
const BLOCK_GAP = 22;
const LANE_PADDING = 26;
/** Room for the band label: above the records in columns, to their left in rows. */
const LANE_HEADER = { columns: 52, rows: 170 };
const LANE_GAP = 18;
/** Extra room for the band labels in columns when status lanes are drawn under them. */
const STATUS_HEADER_EXTRA = 22;
/** Clear space between neighbouring status lanes. */
const STATUS_LANE_GAP = 10;
/**
 * Room for the status lane's label, outside the first band: to the left of the bands in columns,
 * above them in rows. Wide enough for the longest label on two lines in a font a fifth wider
 * than the one it was measured in.
 */
export const STATUS_GUTTER = { columns: 168, rows: 64 };
/** A lane holding more blocks than this wraps onto another line within the lane. */
export const BLOCK_WRAP = 10;
/**
 * With status lanes, the place where a band crosses a status lane wraps sooner: every status
 * lane is as long as its fullest crossing, so short lines keep the whole drawing from
 * stretching along the bands.
 */
export const STATUS_CELL_WRAP = 4;

export function cellKey(bandKey: string, statusKey: StatusGroupKey): string {
  return `${bandKey}|${statusKey}`;
}

interface Block {
  ids: string[];
  width: number;
  height: number;
}

function blocksFor(view: BandView, memberIds: string[]): Block[] {
  const regionByAnchor = new Map(view.containerMap?.regions.map((region) => [region.anchorId, region]));
  return memberIds.map((id) => {
    const region = regionByAnchor.get(id);
    if (region?.collapsed) return { ids: [region.id], width: CARD_WIDTH, height: CARD_HEIGHT };
    if (!region || region.memberIds.length === 0) return { ids: [id], width: CARD_WIDTH, height: CARD_HEIGHT };
    const columns = Math.min(CHILD_COLUMNS, region.memberIds.length);
    const rows = Math.ceil(region.memberIds.length / columns);
    return {
      ids: [id, ...region.memberIds],
      width: Math.max(CARD_WIDTH, columns * CHILD_WIDTH) + BLOCK_PADDING * 2,
      height: CARD_HEIGHT + rows * CHILD_HEIGHT + BLOCK_PADDING * 3
    };
  });
}

function placeBlock(block: Block, left: number, top: number, positions: BandLayout["positions"]) {
  const [anchor, ...children] = block.ids;
  if (children.length === 0) {
    positions[anchor] = { x: left + block.width / 2, y: top + block.height / 2 };
    return;
  }
  positions[anchor] = { x: left + block.width / 2, y: top + BLOCK_PADDING + CARD_HEIGHT / 2 };
  const columns = Math.min(CHILD_COLUMNS, children.length);
  const gridLeft = left + (block.width - columns * CHILD_WIDTH) / 2;
  children.forEach((id, i) => {
    positions[id] = {
      x: gridLeft + (i % columns + 0.5) * CHILD_WIDTH,
      y: top + BLOCK_PADDING * 2 + CARD_HEIGHT + (Math.floor(i / columns) + 0.3) * CHILD_HEIGHT
    };
  });
}

/** Whether status lanes are drawn for a view when they are asked for: only if its records carry a status. */
export function statusLanesDrawn(view: BandView, wanted: boolean): boolean {
  return wanted && view.hasStatus && view.statusGroups.length > 0;
}

/**
 * Lays bands out as lanes: side by side left to right ("columns", the Gantt-like default) or
 * stacked top to bottom ("rows"). Every lane has the same length, so the band headers line up.
 *
 * With status lanes, each status group in use takes a strip across all the bands, in group
 * order: top to bottom under the band headers in columns (the 3D floors seen from the front,
 * first group on top), left to right in rows. A record sits where its band crosses its status
 * lane, so within a status lane the records still run in band order. Without them the layout is
 * what it always was.
 */
export function layoutBands(view: BandView, statusLanes = false): BandLayout {
  const orientation = view.settings.orientation;
  const columns = orientation === "columns";
  const positions: BandLayout["positions"] = {};
  const groups = statusLanesDrawn(view, statusLanes) ? view.statusGroups : null;
  // A segment is a stretch along the bands: one per status lane, or the whole band.
  const segments: (StatusGroupKey | null)[] = groups ? groups.map((group) => group.key) : [null];

  // Each band's records per segment are split into lines of a few blocks; a line runs along
  // the lane.
  const bands = view.plan.bands.map((band) => {
    const cells = segments.map((segment) => {
      const memberIds = segment === null ? band.memberIds : band.memberIds.filter((id) => view.statusOf.get(id) === segment);
      const blocks = blocksFor(view, memberIds);
      const lines: Block[][] = [];
      const wrap = segment === null ? BLOCK_WRAP : STATUS_CELL_WRAP;
      for (let i = 0; i < blocks.length; i += wrap) lines.push(blocks.slice(i, i + wrap));
      // Across: width of a line for columns (height for rows); along: its stacked length.
      const across = lines.map((line) => Math.max(...line.map((block) => columns ? block.width : block.height)));
      const along = lines.map((line) => line.reduce((sum, block) => sum + (columns ? block.height : block.width), 0) + BLOCK_GAP * (line.length - 1));
      const thickness = across.reduce((sum, size) => sum + size, 0) + BLOCK_GAP * Math.max(0, lines.length - 1);
      return { lines, across, along, thickness };
    });
    return { band, cells, inner: Math.max(0, ...cells.map((cell) => cell.thickness)) };
  });

  // Above status lanes a band's label gets room for a third line, so a long caption wraps
  // clear of the first lane instead of running into it.
  const header = LANE_HEADER[orientation] + (groups && columns ? STATUS_HEADER_EXTRA : 0);
  // Each segment is as long as its longest line in any band, and starts after the one before.
  const segmentLength = segments.map((_, s) => Math.max(CARD_HEIGHT, ...bands.flatMap(({ cells }) => cells[s].along)) + LANE_PADDING * 2);
  const segmentStart: number[] = [];
  let along = header;
  segmentLength.forEach((length, s) => {
    segmentStart.push(along);
    along += length + (s < segments.length - 1 ? STATUS_LANE_GAP : 0);
  });
  const laneLength = along;

  const lanes: LaneRect[] = [];
  const cells = new Map<string, Rect>();
  let offset = 0;
  for (const { band, cells: bandCells, inner } of bands) {
    const thickness = inner + LANE_PADDING * 2;
    bandCells.forEach((cell, s) => {
      let lineOffset = offset + LANE_PADDING + (inner - cell.thickness) / 2;
      cell.lines.forEach((line, l) => {
        let cursor = segmentStart[s] + LANE_PADDING;
        for (const block of line) {
          const left = columns ? lineOffset + (cell.across[l] - block.width) / 2 : cursor;
          const top = columns ? cursor : lineOffset + (cell.across[l] - block.height) / 2;
          placeBlock(block, left, top, positions);
          cursor += (columns ? block.height : block.width) + BLOCK_GAP;
        }
        lineOffset += cell.across[l] + BLOCK_GAP;
      });
      const segment = segments[s];
      if (segment !== null) {
        const middleAlong = segmentStart[s] + segmentLength[s] / 2;
        cells.set(cellKey(band.key, segment), {
          x: columns ? offset + thickness / 2 : middleAlong,
          y: columns ? middleAlong : offset + thickness / 2,
          width: columns ? thickness : segmentLength[s],
          height: columns ? segmentLength[s] : thickness
        });
      }
    });
    const middle = offset + thickness / 2;
    lanes.push({
      key: band.key, label: band.label, caption: band.caption, kind: band.kind,
      x: columns ? middle : laneLength / 2,
      y: columns ? laneLength / 2 : middle,
      width: columns ? thickness : laneLength,
      height: columns ? laneLength : thickness,
      headerX: columns ? middle : header / 2,
      headerY: columns ? header / 2 : middle
    });
    offset += thickness + LANE_GAP;
  }

  // Status lanes run across every band, with their label in a gutter before the first band.
  const gutter = STATUS_GUTTER[orientation];
  const acrossEnd = Math.max(0, offset - LANE_GAP);
  const statusRects: StatusLaneRect[] = (groups ?? []).map((group, s) => {
    const middleAlong = segmentStart[s] + segmentLength[s] / 2;
    const middleAcross = (acrossEnd - gutter) / 2;
    return {
      key: group.key, label: group.label, color: group.color, count: group.memberIds.length,
      x: columns ? middleAcross : middleAlong,
      y: columns ? middleAlong : middleAcross,
      width: columns ? acrossEnd + gutter : segmentLength[s],
      height: columns ? segmentLength[s] : acrossEnd + gutter,
      headerX: columns ? -gutter / 2 : middleAlong,
      headerY: columns ? middleAlong : -gutter / 2,
      labelWidth: (columns ? gutter : segmentLength[s]) - 28
    };
  });
  return { lanes, statusLanes: statusRects, cells, positions };
}

/**
 * The rectangle a drawn record must stay inside when it is dragged: where its band crosses its
 * status lane when status lanes are drawn, otherwise its band's whole lane.
 */
export function dragBoundsOfRenderNode(view: BandView, layout: BandLayout, id: string, anchorId?: string): Rect | undefined {
  const band = bandOfRenderNode(view, id, anchorId);
  if (!band) return undefined;
  if (layout.statusLanes.length > 0) {
    const cell = layout.cells.get(cellKey(band, statusLaneOfRenderNode(view, id, anchorId)));
    if (cell) return cell;
  }
  return layout.lanes.find((lane) => lane.key === band);
}
