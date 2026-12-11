import assert from "node:assert/strict";
import test from "node:test";

import { coreOfCloud, declutterLabels, distanceToFrame, fitCamera, type FitMargins, type Point3 } from "../src/view3d";

// Deterministic points spread through a ball of the given radius.
function ball(count: number, radius: number): Point3[] {
  return Array.from({ length: count }, (_, i) => {
    const y = 1 - (2 * (i + 0.5)) / count;
    const ring = Math.sqrt(1 - y * y);
    const angle = i * 2.399963;
    const r = radius * Math.cbrt((i % 7 + 1) / 7);
    return { x: Math.cos(angle) * ring * r, y: y * r, z: Math.sin(angle) * ring * r };
  });
}

test("the core of a cloud drops isolated far-off records and keeps the body", () => {
  const body = ball(200, 100);
  const outliers = [{ x: 2000, y: 0, z: 0 }, { x: 0, y: -1500, z: 300 }];
  const core = coreOfCloud([...body, ...outliers]);
  assert.equal(core.length, body.length);
  for (const outlier of outliers) assert.ok(!core.includes(outlier));
});

test("a compact cloud, or a small one, keeps every point", () => {
  assert.equal(coreOfCloud(ball(200, 100)).length, 200);
  const few = [{ x: 0, y: 0, z: 0 }, { x: 5000, y: 0, z: 0 }];
  assert.equal(coreOfCloud(few).length, 2);
});

// Screen position in [-1, 1] for a camera at `position` looking at `target`, world up = +y.
function project(point: Point3, position: Point3, target: Point3, fov: number, aspect: number) {
  const back = normalise({ x: position.x - target.x, y: position.y - target.y, z: position.z - target.z });
  const right = normalise(crossP({ x: 0, y: 1, z: 0 }, back));
  const up = crossP(back, right);
  const rel = { x: point.x - position.x, y: point.y - position.y, z: point.z - position.z };
  const depth = -dotP(rel, back);
  const tanV = Math.tan((fov * Math.PI) / 360);
  return { x: dotP(rel, right) / (depth * tanV * aspect), y: dotP(rel, up) / (depth * tanV), depth };
}

const dotP = (a: Point3, b: Point3) => a.x * b.x + a.y * b.y + a.z * b.z;
const crossP = (a: Point3, b: Point3) => ({ x: a.y * b.z - a.z * b.y, y: a.z * b.x - a.x * b.z, z: a.x * b.y - a.y * b.x });
const normalise = (v: Point3) => {
  const l = Math.hypot(v.x, v.y, v.z);
  return { x: v.x / l, y: v.y / l, z: v.z / l };
};

test("fitting a flat floor plan from above fills the window inside its margins", () => {
  // A wide, shallow plan like the box layout: 900 across, 500 deep, 60 tall.
  const corners: Point3[] = [];
  for (const x of [-450, 450]) for (const y of [0, 60]) for (const z of [-250, 250]) corners.push({ x, y, z });
  const margins: FitMargins = { top: 0.1, right: 0.05, bottom: 0.05, left: 0.05 };
  const fov = 50;
  const aspect = 2.6;
  const fit = fitCamera(corners, { x: 0.18, y: 0.62, z: 1 }, fov, aspect, margins);
  assert.ok(fit);
  const screen = corners.map((corner) => project(corner, fit.position, fit.target, fov, aspect));
  const eps = 1e-6;
  for (const p of screen) {
    assert.ok(p.depth > 0, "every corner is in front of the camera");
    assert.ok(p.x >= -1 + 2 * margins.left - eps && p.x <= 1 - 2 * margins.right + eps, `x ${p.x} inside the window`);
    assert.ok(p.y >= -1 + 2 * margins.bottom - eps && p.y <= 1 - 2 * margins.top + eps, `y ${p.y} inside the window`);
  }
  // Tight: the plan touches the window on at least one axis.
  const spanX = Math.max(...screen.map((p) => p.x)) - Math.min(...screen.map((p) => p.x));
  const spanY = Math.max(...screen.map((p) => p.y)) - Math.min(...screen.map((p) => p.y));
  assert.ok(spanX > 2 * (1 - margins.left - margins.right) - 0.01 || spanY > 2 * (1 - margins.top - margins.bottom) - 0.01,
    `plan fills the window (spans ${spanX.toFixed(3)} x ${spanY.toFixed(3)})`);
});

test("fitting keeps the requested viewing direction", () => {
  const fit = fitCamera(ball(50, 80), { x: 1, y: 0, z: 0 }, 50, 1.5);
  assert.ok(fit);
  const back = normalise({ x: fit.position.x - fit.target.x, y: fit.position.y - fit.target.y, z: fit.position.z - fit.target.z });
  assert.ok(back.x > 0.999);
  assert.equal(fitCamera([], { x: 0, y: 0, z: 1 }, 50, 1), null);
});

test("framing a node and its neighbours keeps them all within the chosen span, just", () => {
  const target = { x: 10, y: 5, z: -20 };
  const neighbours = [{ x: 90, y: 5, z: -20 }, { x: 10, y: -40, z: 30 }, { x: -30, y: 60, z: -80 }];
  const direction = { x: 0.3, y: 0.5, z: 1 };
  const fov = 50;
  const aspect = 1.8;
  const span = 0.7;
  const distance = distanceToFrame([target, ...neighbours], target, direction, fov, aspect, span);
  const back = normalise(direction);
  const position = { x: target.x + back.x * distance, y: target.y + back.y * distance, z: target.z + back.z * distance };
  const screen = neighbours.map((p) => project(p, position, target, fov, aspect));
  const eps = 1e-6;
  for (const p of screen) {
    assert.ok(p.depth > 0);
    assert.ok(Math.abs(p.x) <= span + eps && Math.abs(p.y) <= span + eps, `(${p.x}, ${p.y}) within ${span}`);
  }
  assert.ok(screen.some((p) => Math.abs(p.x) > span - 0.01 || Math.abs(p.y) > span - 0.01), "one neighbour sits on the edge");
  assert.equal(distanceToFrame([target], target, direction, fov, aspect), 0);
});

test("declutter keeps higher-priority labels and drops the ones that would overlap them", () => {
  const viewport = { width: 800, height: 600 };
  const kept = declutterLabels([
    { key: "small", priority: 3, left: 110, top: 100, width: 120, height: 20 },
    { key: "big", priority: 40, left: 100, top: 105, width: 160, height: 20 },
    { key: "apart", priority: 1, left: 400, top: 300, width: 100, height: 20 },
    { key: "offscreen", priority: 99, left: 900, top: 100, width: 100, height: 20 }
  ], viewport);
  assert.deepEqual([...kept].sort(), ["apart", "big"]);
});

test("declutter breaks ties by key, so the same labels show from frame to frame", () => {
  const viewport = { width: 800, height: 600 };
  const labels = [
    { key: "b", priority: 5, left: 100, top: 100, width: 100, height: 20 },
    { key: "a", priority: 5, left: 120, top: 104, width: 100, height: 20 }
  ];
  assert.deepEqual([...declutterLabels(labels, viewport)], ["a"]);
  assert.deepEqual([...declutterLabels([...labels].reverse(), viewport)], ["a"]);
});
