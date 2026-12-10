// Camera framing and label decluttering for the 3D view. Plain vector maths, no three.js,
// so it can be unit-tested in node.

export interface Point3 {
  x: number;
  y: number;
  z: number;
}

// A record more than this many times the 90th-percentile distance from the median is an
// outlier: an isolated node the force layout has pushed away from everything else.
const OUTLIER_FACTOR = 1.6;
const MIN_POINTS_FOR_OUTLIERS = 10;

// The points that make up the body of the cloud: those within OUTLIER_FACTOR times the
// 90th-percentile distance of the median. A compact cloud keeps every point.
export function coreOfCloud(points: Point3[]): Point3[] {
  if (points.length < MIN_POINTS_FOR_OUTLIERS) return points;
  const median = {
    x: medianOf(points.map((p) => p.x)),
    y: medianOf(points.map((p) => p.y)),
    z: medianOf(points.map((p) => p.z))
  };
  const distances = points.map((p) => Math.hypot(p.x - median.x, p.y - median.y, p.z - median.z));
  const sorted = [...distances].sort((a, b) => a - b);
  const limit = sorted[Math.floor((sorted.length - 1) * 0.9)] * OUTLIER_FACTOR;
  return points.filter((_, i) => distances[i] <= limit);
}

function medianOf(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

export interface CameraFit {
  target: Point3;
  position: Point3;
}

export interface FitMargins {
  // Fraction of the view kept clear on each side, for overlaid toolbars and labels.
  top: number;
  right: number;
  bottom: number;
  left: number;
}

const DEFAULT_MARGINS: FitMargins = { top: 0.06, right: 0.04, bottom: 0.04, left: 0.04 };

// Places a perspective camera looking along -direction so every point is in view, as close
// as it can get. Tighter than fitting a bounding sphere: a flat floor plan seen from above
// fills the screen instead of sitting small in the middle.
export function fitCamera(
  points: Point3[],
  direction: Point3,
  verticalFovDegrees: number,
  aspect: number,
  margins: FitMargins = DEFAULT_MARGINS
): CameraFit | null {
  if (points.length === 0) return null;
  const back = normalize(direction) ?? { x: 0, y: 0, z: 1 };
  const worldUp = Math.abs(back.y) > 0.999 ? { x: 0, y: 0, z: -1 } : { x: 0, y: 1, z: 0 };
  const right = normalize(cross(worldUp, back))!;
  const up = cross(back, right);

  const centre = boundsCentre(points);
  const projected = points.map((p) => {
    const rel = { x: p.x - centre.x, y: p.y - centre.y, z: p.z - centre.z };
    return { x: dot(rel, right), y: dot(rel, up), z: dot(rel, back) };
  });

  // The visible window, as tangents of the half angles, less the margins. The target is set
  // so the window's middle lines up with the middle of the points.
  const tanV = Math.tan((verticalFovDegrees * Math.PI) / 360);
  const tanH = tanV * aspect;
  const spanH = 1 - margins.left - margins.right;
  const spanV = 1 - margins.top - margins.bottom;
  // Offset of the usable window's centre from the screen centre, as a fraction of the half-width.
  const offsetH = margins.left - margins.right;
  const offsetV = margins.bottom - margins.top;

  // In this frame the camera looks at (aim.x, aim.y, 0) from `distance` along `back`. A point's
  // screen position runs -1..1 across the view; the usable window is the view less margins.
  const nearest = Math.max(...projected.map((p) => p.z)) + 1;
  const screenOf = (p: Point3, aim: { x: number; y: number }, distance: number) => {
    const depth = distance - p.z;
    return { x: (p.x - aim.x) / (depth * tanH), y: (p.y - aim.y) / (depth * tanV) };
  };
  const fits = (aim: { x: number; y: number }, distance: number) => projected.every((p) => {
    if (distance - p.z <= 0) return false;
    const s = screenOf(p, aim, distance);
    return Math.abs(s.x - offsetH) <= spanH && Math.abs(s.y - offsetV) <= spanV;
  });
  // Closest distance that fits for a given aim: fitting only gets easier further back.
  const closest = (aim: { x: number; y: number }) => {
    let low = nearest;
    let high = Math.max(nearest * 2, 10);
    while (!fits(aim, high)) high *= 2;
    for (let i = 0; i < 40; i++) {
      const mid = (low + high) / 2;
      if (fits(aim, mid)) high = mid;
      else low = mid;
    }
    return high;
  };
  // Perspective makes near points look bigger, so centring on the points' flat middle leaves
  // slack on one side. Re-centre on what the screen actually shows, then fit again.
  const aim = {
    x: (Math.min(...projected.map((p) => p.x)) + Math.max(...projected.map((p) => p.x))) / 2,
    y: (Math.min(...projected.map((p) => p.y)) + Math.max(...projected.map((p) => p.y))) / 2
  };
  let distance = closest(aim);
  for (let round = 0; round < 6; round++) {
    const screen = projected.map((p) => screenOf(p, aim, distance));
    const midScreenX = (Math.min(...screen.map((s) => s.x)) + Math.max(...screen.map((s) => s.x))) / 2;
    const midScreenY = (Math.min(...screen.map((s) => s.y)) + Math.max(...screen.map((s) => s.y))) / 2;
    aim.x += (midScreenX - offsetH) * tanH * distance;
    aim.y += (midScreenY - offsetV) * tanV * distance;
    distance = closest(aim);
  }
  const { x: targetX, y: targetY } = aim;
  const target = {
    x: centre.x + right.x * targetX + up.x * targetY,
    y: centre.y + right.y * targetX + up.y * targetY,
    z: centre.z + right.z * targetX + up.z * targetY
  };
  return {
    target,
    position: { x: target.x + back.x * distance, y: target.y + back.y * distance, z: target.z + back.z * distance }
  };
}

// The closest a camera looking at `target` along -direction can be while every point stays
// inside the middle `span` (0..1) of the view on both axes. Points behind the target count:
// the camera must stay in front of them.
export function distanceToFrame(
  points: Point3[],
  target: Point3,
  direction: Point3,
  verticalFovDegrees: number,
  aspect: number,
  span = 0.8
): number {
  const back = normalize(direction) ?? { x: 0, y: 0, z: 1 };
  const worldUp = Math.abs(back.y) > 0.999 ? { x: 0, y: 0, z: -1 } : { x: 0, y: 1, z: 0 };
  const right = normalize(cross(worldUp, back))!;
  const up = cross(back, right);
  const tanV = Math.tan((verticalFovDegrees * Math.PI) / 360) * span;
  const tanH = tanV * aspect;
  let distance = 0;
  for (const p of points) {
    const rel = { x: p.x - target.x, y: p.y - target.y, z: p.z - target.z };
    // A point at height h off the axis and z towards the camera fits once (D - z) * tan >= h.
    const z = dot(rel, back);
    distance = Math.max(distance, z + Math.abs(dot(rel, right)) / tanH, z + Math.abs(dot(rel, up)) / tanV);
  }
  return distance;
}

function boundsCentre(points: Point3[]): Point3 {
  const axis = (key: keyof Point3) => {
    let min = Infinity;
    let max = -Infinity;
    for (const p of points) {
      min = Math.min(min, p[key]);
      max = Math.max(max, p[key]);
    }
    return (min + max) / 2;
  };
  return { x: axis("x"), y: axis("y"), z: axis("z") };
}

function dot(a: Point3, b: Point3): number {
  return a.x * b.x + a.y * b.y + a.z * b.z;
}

function cross(a: Point3, b: Point3): Point3 {
  return { x: a.y * b.z - a.z * b.y, y: a.z * b.x - a.x * b.z, z: a.x * b.y - a.y * b.x };
}

function normalize(v: Point3): Point3 | null {
  const length = Math.hypot(v.x, v.y, v.z);
  return length > 1e-9 ? { x: v.x / length, y: v.y / length, z: v.z / length } : null;
}

export interface LabelCandidate {
  key: string;
  // Higher first. Ties go to the earlier key, so the choice is stable between frames.
  priority: number;
  // Screen rectangle in CSS pixels, top-left origin.
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface Viewport {
  width: number;
  height: number;
}

// Greedy declutter: take labels in priority order and keep each one that is on screen and
// clear of every label already kept.
export function declutterLabels(candidates: LabelCandidate[], viewport: Viewport, gap = 4): Set<string> {
  const ordered = [...candidates].sort((a, b) => b.priority - a.priority || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  const kept: LabelCandidate[] = [];
  for (const label of ordered) {
    const onScreen = label.left < viewport.width && label.left + label.width > 0 && label.top < viewport.height && label.top + label.height > 0;
    if (!onScreen) continue;
    const clear = kept.every((other) =>
      label.left + label.width + gap <= other.left ||
      other.left + other.width + gap <= label.left ||
      label.top + label.height + gap <= other.top ||
      other.top + other.height + gap <= label.top
    );
    if (clear) kept.push(label);
  }
  return new Set(kept.map((label) => label.key));
}
