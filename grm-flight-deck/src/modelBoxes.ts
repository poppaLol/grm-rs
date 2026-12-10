// "Schema as the floor plan": one box per model, laid out on the x-y plane, with every
// record placed inside its model's box. Pure and deterministic (no three.js, no randomness)
// so the same snapshot always produces the same plan, and it can be unit-tested in Node.

export interface Vec3 {
  x: number;
  y: number;
  z: number;
}

export interface ModelBox {
  /** The model name; boxes are keyed by model. */
  key: string;
  label: string;
  color: string;
  count: number;
  center: Vec3;
  /** Full extent along each axis. */
  size: Vec3;
}

export interface ModelBoxPlan {
  boxes: ModelBox[];
  /** Node id -> box key. */
  boxOf: Map<string, string>;
  /** Deterministic starting position for each node, inside its box. */
  seeds: Map<string, Vec3>;
}

export interface BoxPlanNode {
  id: string;
  model: string;
  color: string;
}

export interface BoxPlanLink {
  source: string;
  target: string;
}

/** Room each record needs, as a cube side: about one link length. */
const NODE_SPACING = 26;
/** Schema cards are 1.7 x 1.1 x 1.1; model boxes keep the same proportions. */
const PROPORTIONS: Vec3 = { x: 1.7, y: 1.1, z: 1.1 };
const MIN_SCALE = 34;
/** Clear floor between neighbouring boxes. */
export const BOX_GAP = 36;
const ITERATIONS = 320;

export function planModelBoxes(nodes: BoxPlanNode[], links: BoxPlanLink[]): ModelBoxPlan {
  const byModel = new Map<string, BoxPlanNode[]>();
  for (const node of nodes) {
    const members = byModel.get(node.model) ?? [];
    members.push(node);
    byModel.set(node.model, members);
  }
  // Largest boxes first so they start nearest the middle; ties by name for stability.
  const keys = [...byModel.keys()].sort((a, b) => byModel.get(b)!.length - byModel.get(a)!.length || a.localeCompare(b));
  const index = new Map(keys.map((key, i) => [key, i]));
  const sizes = keys.map((key) => boxSize(byModel.get(key)!.length));

  const modelOf = new Map(nodes.map((node) => [node.id, node.model]));
  const weights = new Map<string, number>();
  for (const link of links) {
    const a = modelOf.get(link.source);
    const b = modelOf.get(link.target);
    if (a === undefined || b === undefined || a === b) continue;
    const pair = a < b ? `${a}\u0000${b}` : `${b}\u0000${a}`;
    weights.set(pair, (weights.get(pair) ?? 0) + 1);
  }
  const springs = [...weights].map(([pair, weight]) => {
    const [a, b] = pair.split("\u0000");
    return { a: index.get(a)!, b: index.get(b)!, weight };
  }).sort((p, q) => p.a - q.a || p.b - q.b);

  const centers = arrange(sizes, springs);
  const boxes: ModelBox[] = keys.map((key, i) => ({
    key,
    label: key,
    color: byModel.get(key)![0].color,
    count: byModel.get(key)!.length,
    center: { x: round(centers[i].x), y: round(centers[i].y), z: 0 },
    size: sizes[i]
  }));

  const boxOf = new Map<string, string>();
  const seeds = new Map<string, Vec3>();
  for (const box of boxes) {
    const members = [...byModel.get(box.key)!].sort((a, b) => a.id.localeCompare(b.id));
    members.forEach((node, i) => {
      boxOf.set(node.id, box.key);
      seeds.set(node.id, seedInBox(box, i, members.length));
    });
  }
  return { boxes, boxOf, seeds };
}

export function boxSize(count: number): Vec3 {
  const volume = Math.max(1, count) * NODE_SPACING ** 3;
  const scale = Math.max(MIN_SCALE, Math.cbrt(volume / (PROPORTIONS.x * PROPORTIONS.y * PROPORTIONS.z)));
  return { x: round(scale * PROPORTIONS.x), y: round(scale * PROPORTIONS.y), z: round(scale * PROPORTIONS.z) };
}

/** True when two boxes keep at least `gap` of clear floor between them on some axis. */
export function boxesSeparated(a: ModelBox, b: ModelBox, gap = 0): boolean {
  const dx = Math.abs(a.center.x - b.center.x) - (a.size.x + b.size.x) / 2;
  const dy = Math.abs(a.center.y - b.center.y) - (a.size.y + b.size.y) / 2;
  return dx >= gap - 1e-6 || dy >= gap - 1e-6;
}

/** Point within the box's inner region, spread on a Fibonacci ellipsoid shell. */
function seedInBox(box: ModelBox, i: number, count: number): Vec3 {
  if (count === 1) return { ...box.center };
  const t = (i + 0.5) / count;
  const polar = Math.acos(1 - 2 * t);
  const azimuth = i * Math.PI * (3 - Math.sqrt(5));
  const shell = 0.3 + 0.1 * (i % 3);
  return {
    x: round(box.center.x + Math.sin(polar) * Math.cos(azimuth) * box.size.x * shell),
    y: round(box.center.y + Math.sin(polar) * Math.sin(azimuth) * box.size.y * shell),
    z: round(box.center.z + Math.cos(polar) * box.size.z * shell)
  };
}

// Springs pull linked models together, a weak pull keeps the plan compact, and
// axis-aligned collision keeps every pair of boxes apart by BOX_GAP.
function arrange(sizes: Vec3[], springs: { a: number; b: number; weight: number }[]): { x: number; y: number }[] {
  const n = sizes.length;
  const spacing = Math.max(...sizes.map((size) => size.x), 1) * 0.8;
  // Sunflower spiral start: deterministic and already roughly packed.
  const pos = sizes.map((_, i) => {
    const r = spacing * Math.sqrt(i);
    const angle = i * Math.PI * (3 - Math.sqrt(5));
    return { x: r * Math.cos(angle), y: r * Math.sin(angle) };
  });
  const maxWeight = Math.max(1, ...springs.map((spring) => spring.weight));

  for (let step = 0; step < ITERATIONS; step += 1) {
    const cooling = 1 - step / ITERATIONS;
    const move = pos.map(() => ({ x: 0, y: 0 }));
    for (const { a, b, weight } of springs) {
      const strength = 0.04 * (0.3 + 0.7 * weight / maxWeight) * cooling;
      const dx = pos[b].x - pos[a].x;
      const dy = pos[b].y - pos[a].y;
      move[a].x += dx * strength; move[a].y += dy * strength;
      move[b].x -= dx * strength; move[b].y -= dy * strength;
    }
    for (let i = 0; i < n; i += 1) {
      move[i].x -= pos[i].x * 0.01 * cooling;
      move[i].y -= pos[i].y * 0.01 * cooling;
      pos[i].x += move[i].x;
      pos[i].y += move[i].y;
    }
    separate(pos, sizes);
  }
  // Settle collisions fully once the springs have stopped.
  for (let pass = 0; pass < 200 && separate(pos, sizes); pass += 1);
  return pos;
}

/** Pushes overlapping boxes apart along the axis of least overlap. Returns whether anything moved. */
function separate(pos: { x: number; y: number }[], sizes: Vec3[]): boolean {
  let moved = false;
  for (let i = 0; i < pos.length; i += 1) {
    for (let j = i + 1; j < pos.length; j += 1) {
      const dx = pos[j].x - pos[i].x;
      const dy = pos[j].y - pos[i].y;
      const overlapX = (sizes[i].x + sizes[j].x) / 2 + BOX_GAP - Math.abs(dx);
      const overlapY = (sizes[i].y + sizes[j].y) / 2 + BOX_GAP - Math.abs(dy);
      if (overlapX <= 0 || overlapY <= 0) continue;
      moved = true;
      // Exactly coincident centres separate along x, by index, so the result stays deterministic.
      if (overlapX < overlapY) {
        const push = (overlapX / 2 + 0.01) * (dx === 0 ? 1 : Math.sign(dx));
        pos[i].x -= push; pos[j].x += push;
      } else {
        const push = (overlapY / 2 + 0.01) * (dy === 0 ? 1 : Math.sign(dy));
        pos[i].y -= push; pos[j].y += push;
      }
    }
  }
  return moved;
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}
