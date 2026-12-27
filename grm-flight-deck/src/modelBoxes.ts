// Box layouts for the 3D data view: one box per group (a model, or a workstream), laid out
// on the ground plane (x-z, with y up), with every record placed inside its box. With floors,
// each box is a stack of equal-height storeys shared by all boxes (e.g. planned / in progress
// / done), and each record sits on its own storey.
// Pure and deterministic (no three.js, no randomness), so the same snapshot always produces
// the same plan, and it can be unit-tested in Node.

export interface Vec3 {
  x: number;
  y: number;
  z: number;
}

export interface BoxCell {
  center: Vec3;
  /** Full extent along each axis. */
  size: Vec3;
}

export interface BoxFloor extends BoxCell {
  key: string;
  count: number;
}

export interface ModelBox extends BoxCell {
  key: string;
  label: string;
  color: string;
  count: number;
  /** Storeys bottom to top, when the plan has floors. */
  floors: BoxFloor[];
}

/** Floor keys, display labels and colours, bottom to top. */
export interface FloorSpec {
  keys: string[];
  labels: string[];
  colors: string[];
}

export interface ModelBoxPlan {
  boxes: ModelBox[];
  /** Node id -> box key. */
  boxOf: Map<string, string>;
  /** Node id -> the region it must stay in: its storey, or the whole box. */
  cellOf: Map<string, BoxCell>;
  /** Node id -> the key of the floor it is on; empty without floors. */
  floorOf: Map<string, string>;
  /** Deterministic starting position for each node, inside its cell. */
  seeds: Map<string, Vec3>;
  /** Fixed positions for records that hold their place (ordered bands), when set. */
  pins?: Map<string, Vec3>;
  /** The storeys in use, bottom to top, or null without floors. */
  floors: FloorSpec | null;
  floorHeight: number;
}

export interface BoxPlanNode {
  id: string;
  /** Box key; nodes with the same key share a box. */
  box: string;
  /** Box label; the first node of each box supplies it. */
  label: string;
  color: string;
  /** Floor key from the plan's FloorSpec; unknown keys fall to the bottom storey. */
  floor?: string;
}

export interface BoxPlanLink {
  source: string;
  target: string;
}

/** Room each record needs, as a cube side: about one link length. */
const NODE_SPACING = 26;
/** Schema cards are 1.7 x 1.1 x 1.1; boxes keep the same proportions. */
const PROPORTIONS: Vec3 = { x: 1.7, y: 1.1, z: 1.1 };
const MIN_SCALE = 34;
/** Height of one storey when the plan has floors. */
export const FLOOR_HEIGHT = 46;
const MIN_FLOOR_WIDTH = 60;
/** Clear ground between neighbouring boxes. */
export const BOX_GAP = 36;
const ITERATIONS = 320;

/** One box per model: the original "schema as the floor plan" layout. */
export function planModelBoxes(nodes: { id: string; model: string; color: string }[], links: BoxPlanLink[]): ModelBoxPlan {
  return planBoxes(nodes.map((node) => ({ id: node.id, box: node.model, label: node.model, color: node.color })), links, null);
}

/** Boxes in a fixed order along one ground axis, instead of arranged by their links. */
export interface BoxLine {
  keys: string[];
  /** x: left to right; z: front to back, so the first box is nearest the camera. */
  axis: "x" | "z";
}

export function planBoxes(nodes: BoxPlanNode[], links: BoxPlanLink[], floorSpec: FloorSpec | null, line: BoxLine | null = null): ModelBoxPlan {
  const byBox = new Map<string, BoxPlanNode[]>();
  for (const node of [...nodes].sort((a, b) => a.id.localeCompare(b.id))) {
    const members = byBox.get(node.box) ?? [];
    members.push(node);
    byBox.set(node.box, members);
  }

  // Keep only the storeys some record uses, in the spec's order.
  const floorIndex = (node: BoxPlanNode) => Math.max(0, floorSpec?.keys.indexOf(node.floor ?? "") ?? 0);
  const usedFloors = floorSpec
    ? floorSpec.keys.map((key, i) => ({ key, label: floorSpec.labels[i], color: floorSpec.colors[i], i }))
      .filter(({ i }) => nodes.some((node) => floorIndex(node) === i))
    : [];
  const floors: FloorSpec | null = floorSpec
    ? { keys: usedFloors.map((floor) => floor.key), labels: usedFloors.map((floor) => floor.label), colors: usedFloors.map((floor) => floor.color) }
    : null;
  const storeyOf = (node: BoxPlanNode) => usedFloors.findIndex(({ i }) => i === floorIndex(node));

  // Largest boxes first so they start nearest the middle; ties by key for stability. A line
  // keeps its own order, with any box it does not name after it.
  const keys = line
    ? [...line.keys.filter((key) => byBox.has(key)), ...[...byBox.keys()].filter((key) => !line.keys.includes(key)).sort()]
    : [...byBox.keys()].sort((a, b) => byBox.get(b)!.length - byBox.get(a)!.length || a.localeCompare(b));
  const index = new Map(keys.map((key, i) => [key, i]));
  const sizes = keys.map((key) => {
    const members = byBox.get(key)!;
    if (!floors) return boxSize(members.length);
    const perFloor = floors.keys.map((_, storey) => members.filter((node) => storeyOf(node) === storey).length);
    return storeyBoxSize(Math.max(...perFloor), floors.keys.length);
  });

  const boxOfNode = new Map(nodes.map((node) => [node.id, node.box]));
  const weights = new Map<string, number>();
  for (const link of links) {
    const a = boxOfNode.get(link.source);
    const b = boxOfNode.get(link.target);
    if (a === undefined || b === undefined || a === b) continue;
    const pair = a < b ? `${a}\u0000${b}` : `${b}\u0000${a}`;
    weights.set(pair, (weights.get(pair) ?? 0) + 1);
  }
  const springs = [...weights].map(([pair, weight]) => {
    const [a, b] = pair.split("\u0000");
    return { a: index.get(a)!, b: index.get(b)!, weight };
  }).sort((p, q) => p.a - q.a || p.b - q.b);

  const ground = line ? lineUp(sizes, line.axis) : arrange(sizes, springs);
  const boxOf = new Map<string, string>();
  const cellOf = new Map<string, BoxCell>();
  const seeds = new Map<string, Vec3>();
  const floorOf = new Map<string, string>();
  const boxes: ModelBox[] = keys.map((key, i) => {
    const members = byBox.get(key)!;
    const size = sizes[i];
    const center = { x: round(ground[i].x), y: round(size.y / 2), z: round(ground[i].z) };
    const storeys: BoxFloor[] = floors
      ? floors.keys.map((floorKey, storey) => ({
        key: floorKey,
        count: members.filter((node) => storeyOf(node) === storey).length,
        center: { x: center.x, y: round((storey + 0.5) * FLOOR_HEIGHT), z: center.z },
        size: { x: size.x, y: FLOOR_HEIGHT, z: size.z }
      }))
      : [];
    const box: ModelBox = { key, label: members[0].label, color: members[0].color, count: members.length, center, size, floors: storeys };
    const groups = floors ? storeys.map((storey, s) => ({ cell: storey as BoxCell, nodes: members.filter((node) => storeyOf(node) === s) })) : [{ cell: box as BoxCell, nodes: members }];
    for (const { cell, nodes: cellNodes } of groups) {
      const region = { center: cell.center, size: cell.size };
      cellNodes.forEach((node, n) => {
        boxOf.set(node.id, key);
        cellOf.set(node.id, region);
        seeds.set(node.id, seedInCell(region, n, cellNodes.length));
        if (floors) floorOf.set(node.id, (cell as BoxFloor).key);
      });
    }
    return box;
  });
  return { boxes, boxOf, cellOf, seeds, floorOf, floors, floorHeight: FLOOR_HEIGHT };
}

export function boxSize(count: number): Vec3 {
  const volume = Math.max(1, count) * NODE_SPACING ** 3;
  const scale = Math.max(MIN_SCALE, Math.cbrt(volume / (PROPORTIONS.x * PROPORTIONS.y * PROPORTIONS.z)));
  return { x: round(scale * PROPORTIONS.x), y: round(scale * PROPORTIONS.y), z: round(scale * PROPORTIONS.z) };
}

/** Footprint big enough for the fullest storey; height is the number of storeys. */
export function storeyBoxSize(fullestFloor: number, storeys: number): Vec3 {
  const area = Math.max(1, fullestFloor) * NODE_SPACING ** 3 / FLOOR_HEIGHT;
  const width = Math.max(MIN_FLOOR_WIDTH, Math.sqrt(area * PROPORTIONS.x / PROPORTIONS.z));
  return { x: round(width), y: round(storeys * FLOOR_HEIGHT), z: round(width * PROPORTIONS.z / PROPORTIONS.x) };
}

/** True when two boxes keep at least `gap` of clear ground between them on some axis. */
export function boxesSeparated(a: BoxCell, b: BoxCell, gap = 0): boolean {
  const dx = Math.abs(a.center.x - b.center.x) - (a.size.x + b.size.x) / 2;
  const dz = Math.abs(a.center.z - b.center.z) - (a.size.z + b.size.z) / 2;
  return dx >= gap - 1e-6 || dz >= gap - 1e-6;
}

/** Point within the cell's inner region, spread on a Fibonacci ellipsoid shell. */
function seedInCell(cell: BoxCell, i: number, count: number): Vec3 {
  if (count === 1) return { ...cell.center };
  const t = (i + 0.5) / count;
  const polar = Math.acos(1 - 2 * t);
  const azimuth = i * Math.PI * (3 - Math.sqrt(5));
  const shell = 0.3 + 0.1 * (i % 3);
  return {
    x: round(cell.center.x + Math.sin(polar) * Math.cos(azimuth) * cell.size.x * shell),
    y: round(cell.center.y + Math.cos(polar) * cell.size.y * shell),
    z: round(cell.center.z + Math.sin(polar) * Math.sin(azimuth) * cell.size.z * shell)
  };
}

/** Footprints side by side along one axis, BOX_GAP apart, centred on the origin. */
function lineUp(sizes: Vec3[], axis: "x" | "z"): { x: number; z: number }[] {
  const lengths = sizes.map((size) => size[axis]);
  const total = lengths.reduce((sum, length) => sum + length, 0) + BOX_GAP * Math.max(0, sizes.length - 1);
  let cursor = -total / 2;
  return lengths.map((length) => {
    const middle = cursor + length / 2;
    cursor += length + BOX_GAP;
    // The camera looks from +z, so along z the first box takes the front.
    return axis === "x" ? { x: middle, z: 0 } : { x: 0, z: -middle };
  });
}

// Springs pull linked boxes together, a weak pull keeps the plan compact, and
// axis-aligned collision keeps every pair of footprints apart by BOX_GAP.
function arrange(sizes: Vec3[], springs: { a: number; b: number; weight: number }[]): { x: number; z: number }[] {
  const n = sizes.length;
  const spacing = Math.max(...sizes.map((size) => size.x), 1) * 0.8;
  // Sunflower spiral start: deterministic and already roughly packed.
  const pos = sizes.map((_, i) => {
    const r = spacing * Math.sqrt(i);
    const angle = i * Math.PI * (3 - Math.sqrt(5));
    return { x: r * Math.cos(angle), z: r * Math.sin(angle) };
  });
  const maxWeight = Math.max(1, ...springs.map((spring) => spring.weight));

  for (let step = 0; step < ITERATIONS; step += 1) {
    const cooling = 1 - step / ITERATIONS;
    const move = pos.map(() => ({ x: 0, z: 0 }));
    for (const { a, b, weight } of springs) {
      const strength = 0.04 * (0.3 + 0.7 * weight / maxWeight) * cooling;
      const dx = pos[b].x - pos[a].x;
      const dz = pos[b].z - pos[a].z;
      move[a].x += dx * strength; move[a].z += dz * strength;
      move[b].x -= dx * strength; move[b].z -= dz * strength;
    }
    for (let i = 0; i < n; i += 1) {
      move[i].x -= pos[i].x * 0.01 * cooling;
      move[i].z -= pos[i].z * 0.01 * cooling;
      pos[i].x += move[i].x;
      pos[i].z += move[i].z;
    }
    separate(pos, sizes);
  }
  // Settle collisions fully once the springs have stopped.
  for (let pass = 0; pass < 200 && separate(pos, sizes); pass += 1);
  return pos;
}

/** Pushes overlapping footprints apart along the axis of least overlap. Returns whether anything moved. */
function separate(pos: { x: number; z: number }[], sizes: Vec3[]): boolean {
  let moved = false;
  for (let i = 0; i < pos.length; i += 1) {
    for (let j = i + 1; j < pos.length; j += 1) {
      const dx = pos[j].x - pos[i].x;
      const dz = pos[j].z - pos[i].z;
      const overlapX = (sizes[i].x + sizes[j].x) / 2 + BOX_GAP - Math.abs(dx);
      const overlapZ = (sizes[i].z + sizes[j].z) / 2 + BOX_GAP - Math.abs(dz);
      if (overlapX <= 0 || overlapZ <= 0) continue;
      moved = true;
      // Exactly coincident centres separate along x, by index, so the result stays deterministic.
      if (overlapX < overlapZ) {
        const push = (overlapX / 2 + 0.01) * (dx === 0 ? 1 : Math.sign(dx));
        pos[i].x -= push; pos[j].x += push;
      } else {
        const push = (overlapZ / 2 + 0.01) * (dz === 0 ? 1 : Math.sign(dz));
        pos[i].z -= push; pos[j].z += push;
      }
    }
  }
  return moved;
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}
