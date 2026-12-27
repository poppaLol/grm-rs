// Focus view: one record as the root, and what hangs off it as a branching tree. Branches are
// relationship models (by direction), read from the loaded schema and the links themselves, so
// nothing here names a model. Pure and deterministic (no three.js, no randomness), so the tree,
// its ordering and its layout can be unit-tested in Node.

import { colorForModel } from "./modelColors";
import {
  bandFieldOptions,
  planBands,
  resolveBandSettings,
  type BandSettings,
  type BandSettingsOverlay
} from "./orderedBands";
import {
  DEFAULT_STATUS_FIELD,
  NO_STATUS_FACE_COLOR,
  orderScale,
  STATUS_GROUPS,
  statusGroup,
  statusGroupColor,
  statusGroupRank,
  type StatusGroup,
  type StatusGroupKey
} from "./statusGroups";
import type { FlightDeckEdge, FlightDeckFocusResponse, FlightDeckNode, FlightDeckSnapshot, FocusRequest } from "./types";

export const FOCUS_DEFAULT_DEPTH = 2;
export const FOCUS_MAX_DEPTH = 3;
/** The gateway's default record cap, which fixture mode mirrors. */
export const FOCUS_RECORD_CAP = 500;
/** Most boxes one tree draws; a record can be drawn under each record that links to it. */
export const FOCUS_MAX_BOXES = 4000;

// Status at a glance.

// The groups, their labels, colours and order are the status groups of statusGroups.ts, the
// same ones the 2D status lanes and the 3D status floors use.

/** A record's status group; a record with no status has none. */
export type FocusStatusKey = Exclude<StatusGroupKey, "none">;

/** The groups a status can be in, in order. */
export const FOCUS_STATUSES: (StatusGroup & { key: FocusStatusKey })[] =
  STATUS_GROUPS.filter((group): group is StatusGroup & { key: FocusStatusKey } => group.key !== "none");

/** The status group of a status value. Null when the record carries no status at all. */
export function focusStatus(status: unknown): FocusStatusKey | null {
  const group = statusGroup(status);
  return group === "none" ? null : group;
}

/**
 * The face of a record that carries no status. Not the model's colour: the model palette
 * shares hues with the status colours, so a green model would read as finished work.
 */
export const FOCUS_NO_STATUS_COLOR = NO_STATUS_FACE_COLOR;

export function focusStatusColor(key: FocusStatusKey): string {
  return statusGroupColor(key);
}

const TEXT_ORDER = new Intl.Collator("en", { numeric: true, sensitivity: "base" });
const TITLE_FIELDS = ["title", "name", "path", "question", "text"];

/** A record's own name, without the "Model: " prefix the gateway puts on labels. */
export function recordTitle(node: Pick<FlightDeckNode, "label" | "model" | "props">): string {
  for (const field of TITLE_FIELDS) {
    const value = node.props[field];
    if (typeof value === "string" && value.trim() !== "") return value.trim();
  }
  const prefix = `${node.model}: `;
  return node.label.startsWith(prefix) ? node.label.slice(prefix.length) : node.label;
}

// Ordering within a branch.

export interface BranchOrder {
  ids: string[];
  /** The field the order follows, for the branch's caption. */
  by: string;
}

/**
 * Orders the records of one branch, all of one model. A field chosen under Design, Ordered
 * Bands for that model wins, with that feature's handling: numbers ascending, dates by time,
 * finished records first and parked ones last. Otherwise: a numeric `rank` when the records
 * have one, else status (finished first), else name.
 */
export function orderBranch(
  children: FlightDeckNode[],
  model: string,
  snapshot: FlightDeckSnapshot,
  bands: BandSettingsOverlay | undefined
): BranchOrder {
  const fields = bandFieldOptions(snapshot, model);
  const chosen = bands?.model === model ? resolveBandSettings(bands, snapshot) : null;
  const byField = (settings: BandSettings): BranchOrder => {
    const valueType = fields.find((field) => field.name === settings.field)?.valueType ?? "";
    const plan = planBands(children, settings, valueType);
    const placed = plan.bands.flatMap((band) => band.memberIds);
    const seen = new Set(placed);
    // "Hidden" completed and parked bands leave records out of the plan; a tree keeps them.
    return { ids: [...placed, ...children.map((node) => node.id).filter((id) => !seen.has(id))], by: settings.field };
  };
  if (chosen) return byField(chosen);

  const hasStatus = children.some((node) => focusStatus(node.props[DEFAULT_STATUS_FIELD]) !== null);
  const ranks = children.map((node) => node.props.rank);
  const rankType = fields.find((field) => field.name === "rank")?.valueType ?? "";
  if (ranks.some((rank) => rank !== undefined && rank !== null) && orderScale(ranks, rankType) === "number") {
    return byField({
      model,
      field: "rank",
      statusField: hasStatus ? DEFAULT_STATUS_FIELD : "",
      grouping: hasStatus ? "show" : "off",
      others: "hide",
      orientation: "columns"
    });
  }
  const byName = (a: FlightDeckNode, b: FlightDeckNode) => TEXT_ORDER.compare(recordTitle(a), recordTitle(b)) || a.id.localeCompare(b.id);
  if (hasStatus) {
    const rank = (node: FlightDeckNode) => statusGroupRank(statusGroup(node.props[DEFAULT_STATUS_FIELD]));
    return { ids: [...children].sort((a, b) => rank(a) - rank(b) || byName(a, b)).map((node) => node.id), by: "status" };
  }
  return { ids: [...children].sort(byName).map((node) => node.id), by: "name" };
}

// The tree.

export type FocusDirection = "out" | "in";

export interface FocusTreeNode {
  /** The field holding this record's status, when it is not the default status field. */
  statusField?: string;
  /** Unique per drawn box: a record drawn under two parents has two keys. */
  key: string;
  node: FlightDeckNode;
  /** Links from the root along this path. */
  depth: number;
  /** Already drawn elsewhere in the tree: shown here as a reference only. */
  repeat: boolean;
  /** Whether its own links are drawn under it here. */
  walked: boolean;
  branches: FocusBranch[];
}

export interface FocusBranch {
  key: string;
  edgeModel: string;
  /** out: the parent points at these records; in: these records point at the parent. */
  direction: FocusDirection;
  childModel: string;
  orderedBy: string;
  children: FocusTreeNode[];
}

export interface FocusTree {
  root: FocusTreeNode;
  /** Distinct records drawn. */
  recordCount: number;
  /** Boxes that repeat a record already drawn elsewhere. */
  repeatCount: number;
  /** True when FOCUS_MAX_BOXES stopped the tree before every link was drawn. */
  clipped: boolean;
}

export interface FocusTreeOptions {
  /**
   * Draw a link from a node to itself, as that node shown again under itself. Off for records;
   * a schema focus turns it on, since a model that links to itself is part of what it shows.
   */
  selfLinks?: boolean;
}

/**
 * Builds the tree for a focus result, breadth first. Under each record, one branch per
 * relationship model and direction. A record reached by several parents is walked from only
 * once, where an outgoing link first meets it; under its other parents it is a repeat, so
 * each parent still shows everything linked to it.
 *
 * Links arriving at a record are drawn only when the fetch read them, and the record such a
 * link comes from is a leaf: it is shown, and nothing hangs off it. Walking up to a parent and
 * back down would bring in all of that parent's other children. The gateway walks the same way.
 */
export function buildFocusTree(response: FlightDeckFocusResponse, bands?: BandSettingsOverlay, options: FocusTreeOptions = {}): FocusTree | null {
  const snapshot = response.result;
  const nodes = new Map(snapshot.nodes.map((node) => [node.id, node]));
  const rootNode = nodes.get(response.root.id);
  if (!rootNode) return null;

  const links = new Map<string, { edge: FlightDeckEdge; other: string; direction: FocusDirection }[]>();
  const link = (id: string, entry: { edge: FlightDeckEdge; other: string; direction: FocusDirection }) => {
    links.set(id, [...(links.get(id) ?? []), entry]);
  };
  for (const edge of snapshot.edges) {
    if (!nodes.has(edge.from) || !nodes.has(edge.to)) continue;
    if (edge.from === edge.to) {
      // One branch, not one each way: the link leaves and arrives at the same node.
      if (options.selfLinks) link(edge.from, { edge, other: edge.to, direction: "out" });
      continue;
    }
    link(edge.from, { edge, other: edge.to, direction: "out" });
    if (response.incoming) link(edge.to, { edge, other: edge.from, direction: "in" });
  }

  // The status field chosen for a model under Design, Ordered Bands is read here too, so a
  // record is in the same status group as in the bands.
  const chosen = resolveBandSettings(bands, snapshot);
  const statusFieldOf = (model: string) => chosen && chosen.model === model && chosen.statusField ? chosen.statusField : undefined;
  const root: FocusTreeNode = { key: `record:${rootNode.id}`, node: rootNode, statusField: statusFieldOf(rootNode.model), depth: 0, repeat: false, walked: true, branches: [] };
  const drawn = new Set([rootNode.id]);
  const walked = new Set([rootNode.id]);
  const ancestors = new Map<string, Set<string>>([[root.key, new Set([rootNode.id])]]);
  let boxes = 1;
  let repeatCount = 0;
  let clipped = false;
  const queue = [root];
  for (let head = 0; head < queue.length; head += 1) {
    const parent = queue[head];
    if (!parent.walked) continue;
    const path = ancestors.get(parent.key)!;
    const groups = new Map<string, { edgeModel: string; direction: FocusDirection; ids: string[] }>();
    for (const entry of links.get(parent.node.id) ?? []) {
      // Never back along the path that led here. (A link to itself is not a step back.)
      if (path.has(entry.other) && entry.other !== parent.node.id) continue;
      const key = `${entry.direction}:${entry.edge.model}`;
      const group = groups.get(key) ?? { edgeModel: entry.edge.model, direction: entry.direction, ids: [] };
      if (!group.ids.includes(entry.other)) group.ids.push(entry.other);
      groups.set(key, group);
    }
    const ordered = [...groups.values()].sort((a, b) =>
      (a.direction === b.direction ? 0 : a.direction === "out" ? -1 : 1) || a.edgeModel.localeCompare(b.edgeModel));
    for (const group of ordered) {
      if (boxes + 1 + group.ids.length > FOCUS_MAX_BOXES) {
        clipped = true;
        continue;
      }
      const children = group.ids.map((id) => nodes.get(id)!);
      const childModel = children[0].model;
      const order = orderBranch(children, childModel, snapshot, bands);
      const branch: FocusBranch = {
        key: `${parent.key}/${group.direction}:${group.edgeModel}`,
        edgeModel: group.edgeModel,
        direction: group.direction,
        childModel,
        orderedBy: order.by,
        children: []
      };
      for (const id of order.ids) {
        const walk = group.direction === "out" && !walked.has(id) && parent.depth + 1 < response.depth;
        if (walk) walked.add(id);
        const repeat = drawn.has(id) && !walk;
        if (repeat) repeatCount += 1;
        drawn.add(id);
        const child: FocusTreeNode = { key: `${branch.key}/${id}`, node: nodes.get(id)!, statusField: statusFieldOf(childModel), depth: parent.depth + 1, repeat, walked: walk, branches: [] };
        ancestors.set(child.key, new Set([...path, id]));
        branch.children.push(child);
        queue.push(child);
      }
      boxes += 1 + branch.children.length;
      parent.branches.push(branch);
    }
  }
  return { root, recordCount: drawn.size, repeatCount, clipped };
}

// Layout: x is distance from the focused record, z is the order within a branch (the first
// record nearest the camera, as the 3D ordered bands do), y is height.

export type FocusBoxKind = "root" | "record" | "branch";

export interface FocusBox {
  key: string;
  kind: FocusBoxKind;
  /** Centre of the box; it stands on the ground, so y is half its height. */
  x: number;
  y: number;
  z: number;
  /** Full extent: w along x, h up, d along z. */
  w: number;
  h: number;
  d: number;
  /** The record a root or record box stands for. */
  recordId?: string;
  model: string;
  /** First line: the model and id of a record, or the relationship of a branch. */
  tag: string;
  title: string;
  status: FocusStatusKey | null;
  /** The record's status as written, for the tooltip. */
  statusText: string;
  /** The face colour: the status colour, or a neutral slate when the record has no status. */
  color: string;
  /** Drawn as a stripe on a record, so its model can be told apart whatever its status. */
  modelColor: string;
  repeat: boolean;
  depth: number;
  direction?: FocusDirection;
  count?: number;
  orderedBy?: string;
}

/**
 * A straight connector on the ground, from (x1, z1) to (x2, z2). A record's connectors meet on
 * a spine half way across the clear ground to the next column.
 */
export type FocusLine = [number, number, number, number];

/**
 * An arrowhead lying on a connector, showing which way the links it carries point. Connectors
 * that carry one run along x, so the head points either away from the focused record or back
 * towards it.
 */
export interface FocusArrow {
  /** The middle of the head, on the ground. */
  x: number;
  z: number;
  /** 1: the head points along +x, away from the focused record; -1: back towards it. */
  toward: 1 | -1;
  /** out: the links leave the record nearer the root; in: they arrive at it. */
  direction: FocusDirection;
  /** The box the head sits in front of: a branch, or the first record its connector reaches. */
  key: string;
}

export interface FocusLayout {
  boxes: FocusBox[];
  lines: FocusLine[];
  /** One head in front of each branch, and one in front of each record or row of records. */
  arrows: FocusArrow[];
  bounds: { minX: number; maxX: number; minZ: number; maxZ: number; maxY: number };
}

export const FOCUS_SIZES = {
  root: { w: 54, h: 9, d: 24 },
  record: { w: 44, h: 4, d: 16 },
  branch: { w: 54, h: 2, d: 9 }
};
/** Clear ground between a box and the next column, split by the connector's elbow. */
const COLUMN_GAP = 16;
const ITEM_GAP = 5;
const ROW_GAP = 5;
const BRANCH_GAP = 7;
/** Records without anything under them sit this many to a row. */
export const FOCUS_PER_ROW = 4;
export const FOCUS_BRANCH_COLOR = "#3d4a52";

function isLeaf(node: FocusTreeNode): boolean {
  return node.branches.length === 0;
}

/**
 * Rows of a branch whose records have nothing under them. Ordered by status, each status
 * starts its own row, so the rows read as lanes.
 */
function leafRows(branch: FocusBranch): FocusTreeNode[][] {
  const rows: FocusTreeNode[][] = [];
  let previous: FocusStatusKey | null | undefined;
  for (const child of branch.children) {
    const status = focusStatus(child.node.props[child.statusField ?? DEFAULT_STATUS_FIELD]);
    const row = rows[rows.length - 1];
    if (!row || row.length >= FOCUS_PER_ROW || (branch.orderedBy === "status" && status !== previous)) rows.push([child]);
    else row.push(child);
    previous = status;
  }
  return rows;
}

/** What is written on the boxes, when it is not a record's model, id and name. */
export interface FocusLabels {
  record(node: FlightDeckNode): { tag: string; title: string };
  /** A branch written this way says nothing of an order: `orderedBy` is left off its box. */
  branch(branch: FocusBranch): { title: string };
}

export function layoutFocusTree(tree: FocusTree, colorOfModel: (model: string) => string = colorForModel, labels?: FocusLabels): FocusLayout {
  const pitch = FOCUS_SIZES.record.d + ROW_GAP;
  const extents = new Map<string, number>();
  const branchExtent = (branch: FocusBranch): number => branch.children.every(isLeaf)
    ? leafRows(branch).length * pitch
    : branch.children.reduce((sum, child) => sum + extentOf(child), 0);
  const branchesExtent = (node: FocusTreeNode) =>
    node.branches.reduce((sum, branch) => sum + branchExtent(branch), 0) + BRANCH_GAP * Math.max(0, node.branches.length - 1);
  // Room a record needs along the order axis: its own row, or its branches when they need more.
  function extentOf(node: FocusTreeNode): number {
    const known = extents.get(node.key);
    if (known !== undefined) return known;
    const own = (node.depth === 0 ? FOCUS_SIZES.root.d : FOCUS_SIZES.record.d) + ROW_GAP;
    const extent = Math.max(own, branchesExtent(node));
    extents.set(node.key, extent);
    return extent;
  }

  // Placed along "s", which grows away from the camera; turned into z at the end.
  const boxes: FocusBox[] = [];
  const lines: FocusLine[] = [];
  const arrows: FocusArrow[] = [];
  // A head sits in the clear ground between a spine and the box its connector runs to.
  const arrow = (spine: number, s: number, branch: FocusBranch, key: string) => {
    arrows.push({ x: spine + COLUMN_GAP / 4, z: s, toward: branch.direction === "out" ? 1 : -1, direction: branch.direction, key });
  };
  const recordBox = (node: FocusTreeNode, left: number, s: number): FocusBox => {
    const size = node.depth === 0 ? FOCUS_SIZES.root : FOCUS_SIZES.record;
    const statusValue = node.node.props[node.statusField ?? DEFAULT_STATUS_FIELD];
    const status = focusStatus(statusValue);
    const statusText = typeof statusValue === "string" ? statusValue : "";
    const box: FocusBox = {
      key: node.key,
      kind: node.depth === 0 ? "root" : "record",
      x: left + size.w / 2, y: size.h / 2, z: s,
      ...size,
      recordId: node.node.id,
      model: node.node.model,
      ...(labels?.record(node.node) ?? { tag: `${node.node.model} ${node.node.id}`, title: recordTitle(node.node) }),
      status,
      statusText,
      color: status ? focusStatusColor(status) : FOCUS_NO_STATUS_COLOR,
      modelColor: colorOfModel(node.node.model),
      repeat: node.repeat,
      depth: node.depth
    };
    boxes.push(box);
    return box;
  };
  const place = (node: FocusTreeNode, left: number, start: number): FocusBox => {
    const extent = extentOf(node);
    const box = recordBox(node, left, start + extent / 2);
    if (node.branches.length === 0) return box;

    const headerLeft = left + box.w + COLUMN_GAP;
    const childLeft = headerLeft + FOCUS_SIZES.branch.w + COLUMN_GAP;
    const spineX = left + box.w + COLUMN_GAP / 2;
    const childSpineX = headerLeft + FOCUS_SIZES.branch.w + COLUMN_GAP / 2;
    const headerX = headerLeft + FOCUS_SIZES.branch.w / 2;
    let cursor = start + (extent - branchesExtent(node)) / 2;
    const headerStops: number[] = [box.z];
    for (const branch of node.branches) {
      const size = branchExtent(branch);
      const headerS = cursor + size / 2;
      headerStops.push(headerS);
      boxes.push({
        key: branch.key,
        kind: "branch",
        x: headerX, y: FOCUS_SIZES.branch.h / 2, z: headerS,
        ...FOCUS_SIZES.branch,
        model: branch.childModel,
        tag: branch.edgeModel,
        title: labels?.branch(branch).title ?? `${branch.children.length} ${branch.childModel}`,
        status: null,
        statusText: "",
        color: FOCUS_BRANCH_COLOR,
        modelColor: colorOfModel(branch.childModel),
        repeat: false,
        depth: node.depth,
        direction: branch.direction,
        count: branch.children.length,
        orderedBy: labels ? undefined : branch.orderedBy
      });
      lines.push([spineX, headerS, headerX, headerS], [headerX, headerS, childSpineX, headerS]);
      arrow(spineX, headerS, branch, branch.key);

      const childStops: number[] = [headerS];
      if (branch.children.every(isLeaf)) {
        leafRows(branch).forEach((row, r) => {
          const rowS = cursor + (r + 0.5) * pitch;
          childStops.push(rowS);
          row.forEach((child, c) => recordBox(child, childLeft + c * (FOCUS_SIZES.record.w + ITEM_GAP), rowS));
          // One head for the row: one between each pair would read as a chain from record to record.
          arrow(childSpineX, rowS, branch, row[0].key);
          lines.push([childSpineX, rowS, childLeft + (row.length - 1) * (FOCUS_SIZES.record.w + ITEM_GAP) + FOCUS_SIZES.record.w / 2, rowS]);
        });
      } else {
        let childStart = cursor;
        for (const child of branch.children) {
          const placed = place(child, childLeft, childStart);
          childStops.push(placed.z);
          lines.push([childSpineX, placed.z, placed.x, placed.z]);
          arrow(childSpineX, placed.z, branch, child.key);
          childStart += extentOf(child);
        }
      }
      lines.push([childSpineX, Math.min(...childStops), childSpineX, Math.max(...childStops)]);
      cursor += size + BRANCH_GAP;
    }
    lines.push([box.x, box.z, spineX, box.z], [spineX, Math.min(...headerStops), spineX, Math.max(...headerStops)]);
    return box;
  };
  place(tree.root, 0, 0);

  // Centre on the ground, and turn "s" round so the first record of a branch is nearest the camera.
  const span = (values: number[]) => ({ min: Math.min(...values), max: Math.max(...values) });
  const xs = span(boxes.flatMap((box) => [box.x - box.w / 2, box.x + box.w / 2]));
  const ss = span(boxes.flatMap((box) => [box.z - box.d / 2, box.z + box.d / 2]));
  const midX = (xs.min + xs.max) / 2;
  const midS = (ss.min + ss.max) / 2;
  const round = (value: number) => Math.round(value * 100) / 100;
  for (const box of boxes) {
    box.x = round(box.x - midX);
    box.z = round(midS - box.z);
  }
  return {
    boxes,
    lines: lines
      .filter(([x1, s1, x2, s2]) => x1 !== x2 || s1 !== s2)
      .map(([x1, s1, x2, s2]) => [round(x1 - midX), round(midS - s1), round(x2 - midX), round(midS - s2)]),
    arrows: arrows.map((entry) => ({ ...entry, x: round(entry.x - midX), z: round(midS - entry.z) })),
    bounds: {
      minX: round(xs.min - midX), maxX: round(xs.max - midX),
      minZ: round(midS - ss.max), maxZ: round(midS - ss.min),
      maxY: Math.max(...boxes.map((box) => box.h))
    }
  };
}

// Fixture mode: the same walk the gateway makes, over a graph held in the browser.

/**
 * Walks `graph` outwards from the requested record, with the gateway's bounds and the same
 * answers: links leaving each record, and those arriving when asked, level by level, to
 * `request.depth` links or `cap` records. A record reached over an arriving link is kept but
 * never walked from, as in the gateway. Null when the model has no such record.
 */
export function focusFromSnapshot(graph: FlightDeckSnapshot, request: FocusRequest, cap = FOCUS_RECORD_CAP): FlightDeckFocusResponse | null {
  const depth = Math.min(FOCUS_MAX_DEPTH, Math.max(1, Number.isFinite(request.depth) ? Math.trunc(request.depth) : FOCUS_DEFAULT_DEPTH));
  const byId = new Map(graph.nodes.map((node) => [node.id, node]));
  const root = byId.get(request.id);
  if (!root || root.model !== request.model) return null;

  const schemaEdges = graph.schemaEdges ?? [];
  const hopsOf = (model: string) => {
    const named = (a: { model: string }, b: { model: string }) => a.model.localeCompare(b.model);
    return [
      ...schemaEdges.filter((edge) => edge.fromModel === model).sort(named).map((edge) => ({ model: edge.model, direction: "out" as const })),
      ...(request.incoming ? schemaEdges.filter((edge) => edge.toModel === model).sort(named).map((edge) => ({ model: edge.model, direction: "in" as const })) : [])
    ];
  };

  const depths: Record<string, number> = { [root.id]: 0 };
  const edges = new Map<string, FlightDeckEdge>();
  let frontier = [root];
  // Records to walk from: the root, and whatever an outgoing link reaches.
  const walked = new Set([root.id]);
  let truncatedAtDepth: number | null = null;
  let unexpandedRecords = 0;
  walk: for (let level = 0; level < depth; level += 1) {
    const next: FlightDeckNode[] = [];
    for (const [index, record] of frontier.entries()) {
      for (const hop of hopsOf(record.model)) {
        const found = graph.edges.filter((edge) => edge.model === hop.model && (hop.direction === "out" ? edge.from : edge.to) === record.id);
        for (const edge of found) {
          const other = byId.get(hop.direction === "out" ? edge.to : edge.from);
          if (!other) continue;
          edges.set(edge.id, edge);
          if (!(other.id in depths)) {
            if (Object.keys(depths).length >= cap) {
              truncatedAtDepth = level + 1;
              continue;
            }
            depths[other.id] = level + 1;
          }
          if (hop.direction === "out" && !walked.has(other.id)) {
            walked.add(other.id);
            next.push(other);
          }
        }
        if (truncatedAtDepth !== null) {
          unexpandedRecords = frontier.length - index - 1 + (level + 1 < depth ? next.length : 0);
          break walk;
        }
      }
    }
    frontier = next;
    if (frontier.length === 0) break;
  }

  const nodes = graph.nodes.filter((node) => node.id in depths);
  const kept = [...edges.values()].filter((edge) => edge.from in depths && edge.to in depths);
  const omittedEdges = edges.size - kept.length;
  const truncated = truncatedAtDepth !== null;
  const partialReason = truncated
    ? `the focus stopped at its cap of ${cap} records, ${truncatedAtDepth === 1 ? "1 link" : `${truncatedAtDepth} links`} from the focused record; records and links beyond the cap are not shown`
    : undefined;
  return {
    workspace: graph.workspace,
    root: { id: root.id, model: root.model },
    depth,
    maxDepth: FOCUS_MAX_DEPTH,
    recordCap: cap,
    incoming: request.incoming,
    truncated,
    truncatedAtDepth,
    unexpandedRecords,
    omittedEdges,
    partialReason,
    serviceCalls: 0,
    depths,
    result: { ...graph, summary: undefined, nodes, edges: kept, modelLimit: cap, omittedEdges, partialReason }
  };
}
