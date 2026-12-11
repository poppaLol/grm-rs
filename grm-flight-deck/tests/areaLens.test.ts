import assert from "node:assert/strict";
import test from "node:test";

import { assignWorkstreams, buildBoxPlan, derivedSeverity, OUTSIDE_BOX_KEY, SHARED_BOX_KEY, STATUS_FLOORS, statusStage } from "../src/areaLens";
import { fixtureSnapshot, fixtureVisualProjection } from "../src/fixtures";
import { toGraph3DData } from "../src/graph3dModel";
import { buildVisualContainerMap } from "../src/containerMap";
import { BOX_GAP, boxesSeparated, FLOOR_HEIGHT } from "../src/modelBoxes";
import { buildRenderModel } from "../src/renderModel";

const node = (id: string, model: string) => ({ id, model });
const link = (source: string, target: string) => ({ source, target });

test("records join the nearest workstream within two links", () => {
  const nodes = [node("A", "RoadmapItem"), node("B", "RoadmapItem"), node("s1", "WorkSlice"), node("s2", "WorkSlice"),
    node("r1", "Risk"), node("r2", "Risk"), node("far", "Doc"), node("lone", "Threat")];
  const links = [link("A", "s1"), link("B", "s2"), link("s1", "r1"), link("r1", "far"),
    // r2 is two links from both workstreams.
    link("s1", "r2"), link("s2", "r2"),
    // Workstreams that depend on each other stay separate.
    link("A", "B")];
  const result = assignWorkstreams(nodes, links);
  assert.deepEqual(result.get("A"), { kind: "workstream", anchorId: "A" });
  assert.deepEqual(result.get("B"), { kind: "workstream", anchorId: "B" });
  assert.deepEqual(result.get("s1"), { kind: "workstream", anchorId: "A" });
  assert.deepEqual(result.get("r1"), { kind: "workstream", anchorId: "A" });
  assert.deepEqual(result.get("r2"), { kind: "shared", anchorIds: ["A", "B"] });
  assert.deepEqual(result.get("far"), { kind: "none" });
  assert.deepEqual(result.get("lone"), { kind: "none" });
});

test("a hub linked to many workstreams belongs to none and is not walked through", () => {
  const anchors = ["A", "B", "C", "D"].map((id) => node(id, "RoadmapItem"));
  const nodes = [...anchors, node("ctx", "ProductContext"), node("dir", "ProductDirection")];
  const links = [...anchors.map((anchor) => link("ctx", anchor.id)), link("ctx", "dir")];
  const result = assignWorkstreams(nodes, links);
  assert.deepEqual(result.get("ctx"), { kind: "none" });
  assert.deepEqual(result.get("dir"), { kind: "none" });
});

test("free-text statuses map onto lifecycle stages", () => {
  const cases: [unknown, string][] = [
    ["planned - next slice (accepted 2026-11-11)", "planned"], ["proposed", "planned"], ["open - awaiting attention", "planned"],
    ["active", "active"], ["in review - PR #172 open", "active"], ["reviewed-merge-ready", "active"], ["partial", "active"],
    ["implemented locally - unpushed branch", "active"], ["blocked", "active"],
    ["completed - issue closed", "done"], ["merged", "done"], ["resolved", "done"], ["proven-2026-08-11", "done"],
    ["", "unknown"], [undefined, "unknown"], [3, "unknown"]
  ];
  for (const [status, stage] of cases) assert.equal(statusStage(status), stage, String(status));
});

test("work inherits the highest severity of the risks it links to", () => {
  const nodes = [
    { id: "s1", props: {} }, { id: "s2", props: {} },
    { id: "r1", props: { severity: "medium" } }, { id: "r2", props: { severity: "Critical" } }, { id: "r3", props: { severity: "low" } }
  ];
  const severity = derivedSeverity(nodes, [link("s1", "r1"), link("s1", "r2"), link("r3", "r2"), link("s2", "s1")]);
  assert.equal(severity.get("s1"), "critical");
  assert.equal(severity.get("r3"), "low", "own severity wins over neighbours");
  assert.equal(severity.get("s2"), "none", "only direct links count");
});

function fixtureData() {
  return toGraph3DData(buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, null));
}

test("workstream boxes hold every record and never overlap", () => {
  const data = fixtureData();
  const plan = buildBoxPlan(data, "workstream", "none");
  assert.equal(plan.boxOf.size, data.nodes.length);
  const roadmapItems = data.nodes.filter((entry) => entry.render.model === "RoadmapItem");
  for (const item of roadmapItems) {
    assert.equal(plan.boxOf.get(item.id), `workstream:${item.id}`);
  }
  const workstreamBoxes = plan.boxes.filter((box) => box.key.startsWith("workstream:"));
  assert.equal(workstreamBoxes.length, roadmapItems.length);
  for (let i = 0; i < plan.boxes.length; i += 1) {
    for (let j = i + 1; j < plan.boxes.length; j += 1) {
      assert.ok(boxesSeparated(plan.boxes[i], plan.boxes[j], BOX_GAP - 0.05), `${plan.boxes[i].key} overlaps ${plan.boxes[j].key}`);
    }
  }
  assert.ok(plan.boxes.every((box) => box.key === SHARED_BOX_KEY || box.key === OUTSIDE_BOX_KEY || box.key.startsWith("workstream:")));
  for (const item of roadmapItems) {
    const box = plan.boxes.find((entry) => entry.key === `workstream:${item.id}`)!;
    assert.equal(box.label, String(item.render.props.title ?? item.render.label), "named by the roadmap item's title");
  }
});

test("collapsed roadmap regions anchor their own workstream boxes", () => {
  // A collapsed region hides its roadmap item and takes over its links.
  const rule = { parentModel: "RoadmapItem", childModel: "WorkSlice", viaEdgeModel: "HAS_WORK_SLICE", collapse: "collapsed" };
  const map = buildVisualContainerMap(fixtureSnapshot, { work: rule });
  assert.ok(map.regions.length > 0);
  const data = toGraph3DData(buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, map));
  const plan = buildBoxPlan(data, "workstream", "none");
  const regions = data.nodes.filter((entry) => entry.render.kind === "container");
  assert.equal(regions.length, map.regions.length);
  for (const region of regions) {
    assert.equal(plan.boxOf.get(region.id), `workstream:${region.id}`);
  }
  assert.ok(plan.boxes.every((box) => !box.key.startsWith("model:")), "no per-model boxes under workstream grouping");
});

test("status floors stack planned, in progress and done, and seeds start on their own storey", () => {
  const data = fixtureData();
  const plan = buildBoxPlan(data, "workstream", "status");
  // Only the storeys in use, in bottom-to-top order.
  assert.deepEqual(plan.floors!.keys, STATUS_FLOORS.keys.filter((key) => plan.floors!.keys.includes(key)));
  assert.ok(plan.floors!.keys.indexOf("planned") < plan.floors!.keys.indexOf("done"));
  const stageOf = new Map(data.nodes.map((entry) => [entry.id, statusStage(entry.render.props.status)]));
  for (const entry of data.nodes) {
    const storey = plan.floors!.keys.indexOf(stageOf.get(entry.id)!);
    const seed = plan.seeds.get(entry.id)!;
    assert.ok(seed.y >= storey * FLOOR_HEIGHT && seed.y <= (storey + 1) * FLOOR_HEIGHT, `${entry.id} seeded off its storey`);
    const cell = plan.cellOf.get(entry.id)!;
    assert.equal(cell.size.y, FLOOR_HEIGHT);
  }
  const heights = new Set(plan.boxes.map((box) => box.size.y));
  assert.equal(heights.size, 1, "every box has the same storeys");
});
