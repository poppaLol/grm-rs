// Ordered bands: records of one chosen model, put into one band per value of a chosen field,
// with the bands in order (numbers ascending, dates by time, text alphabetically, missing
// values last). An optional status field pulls finished records into a first band and parked
// ones into a last band, so a roadmap reads "done so far -> next -> later -> parked".
// The same plan drives the 2D lanes and the 3D boxes. Pure and deterministic, so it can be
// unit-tested in Node.

import { buildVisualContainerMap, type VisualContainerMap } from "./containerMap";
import type { VisualProjectionContainerOverlay } from "./projectionOverlay";
import type { FlightDeckNode, FlightDeckSnapshot, JsonValue } from "./types";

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
  /** Empty when no status grouping applies. */
  statusField: string;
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

export type OrderScale = "number" | "time" | "text";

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

const FIRST_PREFIXES = ["complete", "merged", "done", "closed", "resolved", "shipped", "answered", "accepted", "proven", "mitigated", "delivered", "finished"];
const LAST_PREFIXES = ["deferred", "idea", "parked", "on hold", "on-hold", "someday", "superseded", "rejected", "abandoned", "withdrawn", "cancel", "won't", "wont"];

/** Which status band a record belongs to: finished records go first, parked ones last. */
export function statusBand(status: unknown): "first" | "last" | null {
  if (typeof status !== "string") return null;
  const value = status.trim().toLowerCase();
  if (FIRST_PREFIXES.some((prefix) => value.startsWith(prefix))) return "first";
  if (LAST_PREFIXES.some((prefix) => value.startsWith(prefix))) return "last";
  return null;
}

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
 * ordering field that the snapshot knows have been chosen. The status field defaults to a
 * field named "status" when the model has one, as the 3D status floors already read it.
 */
export function resolveBandSettings(stored: BandSettingsOverlay | undefined, snapshot: FlightDeckSnapshot): BandSettings | null {
  const model = stored?.model ?? "";
  if (!model || !bandModelOptions(snapshot).includes(model)) return null;
  const fields = bandFieldOptions(snapshot, model).map((field) => field.name);
  const field = stored?.field ?? "";
  if (!field || !fields.includes(field)) return null;
  const grouping: BandGrouping = stored?.grouping === "hide" || stored?.grouping === "off" ? stored.grouping : "show";
  const statusField = grouping === "off" ? ""
    : stored?.statusField && fields.includes(stored.statusField) ? stored.statusField
    : fields.includes("status") ? "status" : "";
  return {
    model,
    field,
    statusField,
    grouping: statusField ? grouping : "off",
    others: stored?.others === "show" ? "show" : "hide",
    orientation: stored?.orientation === "rows" ? "rows" : "columns"
  };
}

function isMissing(value: JsonValue | undefined): boolean {
  return value === undefined || value === null || (typeof value === "string" && value.trim() === "");
}

const NUMBER_TYPE = /^(int|integer|i\d+|u\d+|f\d+|float|double|number|decimal|long|short)\b/i;
const TIME_TYPE = /(date|time)/i;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}/;

/** How a field's values order: from its schema type when it names one, else from the values. */
export function orderScale(values: (JsonValue | undefined)[], valueType = ""): OrderScale {
  if (NUMBER_TYPE.test(valueType)) return "number";
  if (TIME_TYPE.test(valueType)) return "time";
  const present = values.filter((value) => !isMissing(value));
  if (present.length === 0) return "text";
  if (present.every((value) => typeof value === "number" || (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))))) {
    return "number";
  }
  if (present.every((value) => typeof value === "string" && ISO_DATE.test(value.trim()) && Number.isFinite(Date.parse(value.trim())))) {
    return "time";
  }
  return "text";
}

type SortKey = { kind: "number" | "time"; value: number; text: string } | { kind: "text"; value: string; text: string };

function sortKey(value: JsonValue | undefined, scale: OrderScale): SortKey | null {
  if (isMissing(value)) return null;
  const text = typeof value === "string" ? value.trim() : JSON.stringify(value);
  if (scale === "number") {
    const number = typeof value === "number" ? value : Number(text);
    return Number.isFinite(number) ? { kind: "number", value: number, text: String(number) } : null;
  }
  if (scale === "time") {
    const time = Date.parse(text);
    return Number.isFinite(time) ? { kind: "time", value: time, text } : null;
  }
  return { kind: "text", value: text, text };
}

const TEXT_ORDER = new Intl.Collator("en", { numeric: true, sensitivity: "base" });

function compareKeys(a: SortKey | null, b: SortKey | null): number {
  if (a === null || b === null) return a === null ? (b === null ? 0 : 1) : -1;
  if (a.kind === "text" || b.kind === "text") return TEXT_ORDER.compare(String(a.value), String(b.value));
  return a.value - b.value;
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
  const records = nodes.filter((node) => node.model === settings.model);
  const scale = orderScale(records.map((node) => node.props[settings.field]), valueType);
  const keyOf = new Map(records.map((node) => [node.id, sortKey(node.props[settings.field], scale)]));
  const ordered = [...records].sort((a, b) => compareKeys(keyOf.get(a.id)!, keyOf.get(b.id)!)
    || TEXT_ORDER.compare(a.label, b.label) || a.id.localeCompare(b.id));

  const first: string[] = [];
  const last: string[] = [];
  const missing: string[] = [];
  const values = new Map<string, { key: SortKey; ids: string[] }>();
  for (const node of ordered) {
    const group = settings.statusField && settings.grouping !== "off" ? statusBand(node.props[settings.statusField]) : null;
    if (group === "first") { first.push(node.id); continue; }
    if (group === "last") { last.push(node.id); continue; }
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
  return {
    settings,
    plan,
    snapshot: {
      ...snapshot,
      nodes: snapshot.nodes.filter((node) => keep.has(node.id)),
      edges: snapshot.edges.filter((edge) => keep.has(edge.from) && keep.has(edge.to))
    },
    containerMap
  };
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

export interface BandLayout {
  lanes: LaneRect[];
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
/** A lane holding more blocks than this wraps onto another line within the lane. */
export const BLOCK_WRAP = 10;

interface Block {
  ids: string[];
  width: number;
  height: number;
}

function blocksFor(view: BandView, band: Band): Block[] {
  const regionByAnchor = new Map(view.containerMap?.regions.map((region) => [region.anchorId, region]));
  return band.memberIds.map((id) => {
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

/**
 * Lays bands out as lanes: side by side left to right ("columns", the Gantt-like default) or
 * stacked top to bottom ("rows"). Every lane has the same length, so the band headers line up.
 */
export function layoutBands(view: BandView): BandLayout {
  const columns = view.settings.orientation === "columns";
  const positions: BandLayout["positions"] = {};
  // Each band is split into lines of at most BLOCK_WRAP blocks; a line runs along the lane.
  const bands = view.plan.bands.map((band) => {
    const blocks = blocksFor(view, band);
    const lines: Block[][] = [];
    for (let i = 0; i < blocks.length; i += BLOCK_WRAP) lines.push(blocks.slice(i, i + BLOCK_WRAP));
    // Across: width of a line for columns (height for rows); along: its stacked length.
    const across = lines.map((line) => Math.max(...line.map((block) => columns ? block.width : block.height)));
    const along = lines.map((line) => line.reduce((sum, block) => sum + (columns ? block.height : block.width), 0) + BLOCK_GAP * (line.length - 1));
    return { band, lines, across, along };
  });
  const header = LANE_HEADER[view.settings.orientation];
  const laneLength = Math.max(CARD_HEIGHT, ...bands.flatMap(({ along }) => along)) + LANE_PADDING * 2 + header;

  const lanes: LaneRect[] = [];
  let offset = 0;
  for (const { band, lines, across, along } of bands) {
    const thickness = across.reduce((sum, size) => sum + size, 0) + BLOCK_GAP * (lines.length - 1) + LANE_PADDING * 2;
    let lineOffset = offset + LANE_PADDING;
    lines.forEach((line, l) => {
      let cursor = header + LANE_PADDING;
      for (const block of line) {
        const left = columns ? lineOffset + (across[l] - block.width) / 2 : cursor;
        const top = columns ? cursor : lineOffset + (across[l] - block.height) / 2;
        placeBlock(block, left, top, positions);
        cursor += (columns ? block.height : block.width) + BLOCK_GAP;
      }
      lineOffset += across[l] + BLOCK_GAP;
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
  return { lanes, positions };
}
