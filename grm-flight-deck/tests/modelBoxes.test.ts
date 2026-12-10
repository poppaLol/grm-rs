import assert from "node:assert/strict";
import test from "node:test";

import { fixtureSnapshot, fixtureVisualProjection } from "../src/fixtures";
import { BOX_GAP, boxSize, boxesSeparated, planModelBoxes, type BoxPlanLink, type BoxPlanNode } from "../src/modelBoxes";
import { buildRenderModel } from "../src/renderModel";

function fixtureInputs(): { nodes: BoxPlanNode[]; links: BoxPlanLink[] } {
  const model = buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, null);
  return {
    nodes: model.nodes.map((node) => ({ id: node.id, model: node.model, color: node.color })),
    links: model.edges.map((edge) => ({ source: edge.source, target: edge.target }))
  };
}

test("one box per model holds every node, with matching counts", () => {
  const { nodes, links } = fixtureInputs();
  const plan = planModelBoxes(nodes, links);
  const models = new Set(nodes.map((node) => node.model));
  assert.deepEqual(new Set(plan.boxes.map((box) => box.key)), models);
  assert.equal(plan.boxOf.size, nodes.length);
  for (const node of nodes) {
    assert.equal(plan.boxOf.get(node.id), node.model);
  }
  for (const box of plan.boxes) {
    assert.equal(box.count, nodes.filter((node) => node.model === box.key).length);
  }
});

test("boxes never overlap and keep clear floor between them", () => {
  const { nodes, links } = fixtureInputs();
  const { boxes } = planModelBoxes(nodes, links);
  for (let i = 0; i < boxes.length; i += 1) {
    for (let j = i + 1; j < boxes.length; j += 1) {
      assert.ok(boxesSeparated(boxes[i], boxes[j], BOX_GAP - 0.05), `${boxes[i].key} overlaps ${boxes[j].key}`);
    }
  }
});

test("seeds start inside their own box", () => {
  const { nodes, links } = fixtureInputs();
  const plan = planModelBoxes(nodes, links);
  const boxes = new Map(plan.boxes.map((box) => [box.key, box]));
  for (const node of nodes) {
    const box = boxes.get(plan.boxOf.get(node.id)!)!;
    const seed = plan.seeds.get(node.id)!;
    for (const axis of ["x", "y", "z"] as const) {
      assert.ok(Math.abs(seed[axis] - box.center[axis]) <= box.size[axis] / 2, `${node.id} seed outside ${box.key} on ${axis}`);
    }
  }
});

test("the plan is deterministic and ignores input order", () => {
  const { nodes, links } = fixtureInputs();
  const first = planModelBoxes(nodes, links);
  const second = planModelBoxes([...nodes].reverse(), [...links].reverse());
  assert.deepEqual(second.boxes, first.boxes);
  assert.deepEqual([...second.seeds].sort(), [...first.seeds].sort());
});

test("boxes stand on the ground plane", () => {
  const { nodes, links } = fixtureInputs();
  for (const box of planModelBoxes(nodes, links).boxes) {
    assert.ok(Math.abs(box.center.y - box.size.y / 2) < 0.01, `${box.key} floats or sinks`);
  }
});

test("box size grows with the number of records and keeps schema-card proportions", () => {
  const small = boxSize(1);
  const large = boxSize(177);
  assert.ok(large.x > small.x && large.y > small.y && large.z > small.z);
  assert.ok(Math.abs(large.x / large.y - 1.7 / 1.1) < 0.01);
  assert.ok(Math.abs(small.y - small.z) < 0.01);
});

test("linked models sit closer than unlinked ones", () => {
  const nodes: BoxPlanNode[] = [];
  for (const model of ["A", "B", "C", "D"]) {
    for (let i = 0; i < 6; i += 1) nodes.push({ id: `${model}${i}`, model, color: "#fff" });
  }
  const links: BoxPlanLink[] = [];
  for (let i = 0; i < 6; i += 1) links.push({ source: `A${i}`, target: `D${i}` });
  const { boxes } = planModelBoxes(nodes, links);
  const at = new Map(boxes.map((box) => [box.key, box.center]));
  const distance = (a: string, b: string) => Math.hypot(at.get(a)!.x - at.get(b)!.x, at.get(a)!.z - at.get(b)!.z);
  assert.ok(distance("A", "D") <= Math.min(distance("A", "B"), distance("A", "C")) + 1e-6);
});
