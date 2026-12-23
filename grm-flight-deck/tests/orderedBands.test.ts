import assert from "node:assert/strict";
import test from "node:test";

import { buildBandBoxPlan } from "../src/areaLens";
import { toGraph3DData } from "../src/graph3dModel";
import { boxesSeparated } from "../src/modelBoxes";
import {
  buildBandView,
  FIRST_BAND_KEY,
  LAST_BAND_KEY,
  layoutBands,
  MISSING_BAND_KEY,
  orderScale,
  OTHER_BAND_KEY,
  planBands,
  resolveBandSettings,
  statusBand,
  untangleBands,
  type BandSettings
} from "../src/orderedBands";
import { buildRenderModel } from "../src/renderModel";
import type { FlightDeckNode, FlightDeckSnapshot } from "../src/types";

const item = (id: string, status: string, rank?: number | string): FlightDeckNode => ({
  id, model: "RoadmapItem", label: `Item ${id}`, props: rank === undefined ? { status } : { status, rank }
});
const slice = (id: string): FlightDeckNode => ({ id, model: "WorkSlice", label: `Slice ${id}`, props: { status: "planned" } });

// A cut-down copy of the real roadmap's shape: done items with old ranks, a shared rank,
// a gap at 5, an item with no rank, and parked items whose rank must not place them.
const ROADMAP: FlightDeckNode[] = [
  item("332", "completed", 1), item("331", "completed", 3),
  item("613", "planned", 1), item("618", "planned", 2), item("619", "planned", 3),
  item("620", "planned", 4), item("337", "active", 4), item("347", "planned", 6),
  item("339", "strategic", 10), item("520", "active"),
  item("346", "deferred", 4), item("353", "idea")
];

function snapshotOf(nodes: FlightDeckNode[], edges: FlightDeckSnapshot["edges"] = []): FlightDeckSnapshot {
  return {
    workspace: "test",
    nodeModels: [...new Set(nodes.map((node) => node.model))].sort(),
    edgeModels: [...new Set(edges.map((edge) => edge.model))].sort(),
    schemaNodeModels: [
      { name: "RoadmapItem", idField: "roadmapItemId", fields: [
        { name: "title", valueType: "string", required: false },
        { name: "status", valueType: "string", required: false },
        { name: "rank", valueType: "int", required: false }
      ] },
      { name: "WorkSlice", idField: "workSliceId", fields: [{ name: "status", valueType: "string", required: false }] },
      { name: "Decision", idField: "decisionId", fields: [{ name: "status", valueType: "string", required: false }] }
    ],
    nodes,
    edges,
    modelLimit: 100,
    omittedEdges: 0,
    source: "fixture"
  };
}

const SETTINGS: BandSettings = { model: "RoadmapItem", field: "rank", statusField: "status", grouping: "show", others: "hide", orientation: "columns" };

test("roadmap bands read completed, then rank order, then no rank, then parked", () => {
  const plan = planBands(ROADMAP, SETTINGS, "int");
  assert.deepEqual(plan.bands.map((band) => band.label), ["Completed", "rank 1", "rank 2", "rank 3", "rank 4", "rank 6", "rank 10", "No rank", "Parked"]);
  assert.deepEqual(plan.bands[0].memberIds, ["332", "331"], "completed items keep their rank order");
  assert.deepEqual(plan.bands[4].memberIds, ["337", "620"], "a shared rank holds both items, by label");
  assert.deepEqual(plan.bands.at(-1)!.memberIds, ["346", "353"]);
  assert.equal(plan.bandOf.get("346"), LAST_BAND_KEY, "a parked item's rank does not place it");
  assert.equal(plan.bandOf.get("520"), MISSING_BAND_KEY);
  assert.equal(plan.bandOf.get("332"), FIRST_BAND_KEY);
});

test("numbers order numerically, not as text", () => {
  const plan = planBands([item("a", "open", "10"), item("b", "open", "9"), item("c", "open", 2)], { ...SETTINGS, statusField: "" });
  assert.equal(plan.scale, "number");
  assert.deepEqual(plan.bands.map((band) => band.label), ["rank 2", "rank 9", "rank 10"]);
});

test("dates order by time and text orders alphabetically with numbers inside", () => {
  assert.equal(orderScale(["2026-12-23", "2026-01-02T10:00:00Z"]), "time");
  assert.equal(orderScale(["phase 2", "phase 10"]), "text");
  assert.equal(orderScale(["a"], "datetime"), "time");
  const days = planBands([
    { id: "d2", model: "Day", label: "b", props: { date: "2026-12-23" } },
    { id: "d1", model: "Day", label: "a", props: { date: "2026-02-01" } }
  ], { ...SETTINGS, model: "Day", field: "date", statusField: "" });
  assert.deepEqual(days.bands.map((band) => band.label), ["2026-02-01", "2026-12-23"]);
  const phases = planBands([
    { id: "p10", model: "Phase", label: "x", props: { name: "phase 10" } },
    { id: "p2", model: "Phase", label: "y", props: { name: "Phase 2" } }
  ], { ...SETTINGS, model: "Phase", field: "name", statusField: "" });
  assert.deepEqual(phases.bands.map((band) => band.label), ["Phase 2", "phase 10"]);
});

test("completed and parked records can be hidden or left ungrouped", () => {
  const hidden = planBands(ROADMAP, { ...SETTINGS, grouping: "hide" }, "int");
  assert.equal(hidden.bands.some((band) => band.kind === "first" || band.kind === "last"), false);
  assert.equal(hidden.bandOf.has("332"), false);
  const off = planBands(ROADMAP, { ...SETTINGS, grouping: "off" }, "int");
  assert.deepEqual(off.bands[0].memberIds, ["332", "613"], "ungrouped, done items sit at their own rank");
  assert.deepEqual(off.bands.at(-1)!.memberIds, ["353", "520"], "records with no rank go last");
});

test("status bands match free-text statuses", () => {
  assert.equal(statusBand("completed - merged in PR 183"), "first");
  assert.equal(statusBand("Deferred"), "last");
  assert.equal(statusBand("idea"), "last");
  assert.equal(statusBand("planned"), null);
  assert.equal(statusBand("active"), null);
  assert.equal(statusBand(undefined), null);
});

test("settings resolve only to a model and field the snapshot knows", () => {
  const snapshot = snapshotOf(ROADMAP);
  assert.equal(resolveBandSettings({}, snapshot), null);
  assert.equal(resolveBandSettings({ model: "RoadmapItem" }, snapshot), null);
  assert.equal(resolveBandSettings({ model: "Nope", field: "rank" }, snapshot), null);
  assert.deepEqual(resolveBandSettings({ model: "RoadmapItem", field: "rank" }, snapshot), SETTINGS);
  assert.equal(resolveBandSettings({ model: "WorkSlice", field: "status", statusField: "missing" }, snapshot)?.statusField, "status");
  assert.equal(resolveBandSettings({ model: "RoadmapItem", field: "rank", grouping: "off" }, snapshot)?.statusField, "");
  assert.equal(resolveBandSettings({ model: "RoadmapItem", field: "rank", orientation: "rows" }, snapshot)?.orientation, "rows");
});

test("the band view keeps banded records, their children through a container rule, and links among them", () => {
  const nodes = [...ROADMAP, slice("621"), slice("622"), { id: "617", model: "Decision", label: "Decision 617", props: {} }];
  const edges = [
    { id: "d1", model: "ROADMAP_DEPENDS_ON", from: "618", to: "613", props: {} },
    { id: "w1", model: "HAS_WORK_SLICE", from: "613", to: "621", props: {} },
    { id: "w2", model: "HAS_WORK_SLICE", from: "347", to: "622", props: {} },
    { id: "i1", model: "INFORMS_ROADMAP_ITEM", from: "617", to: "613", props: {} },
    { id: "r1", model: "ROADMAP_DEPENDS_ON", from: "613", to: "613", props: {} }
  ];
  const rules = {
    slices: { parentModel: "RoadmapItem", viaEdgeModel: "HAS_WORK_SLICE", childModel: "WorkSlice" },
    selfRule: { parentModel: "RoadmapItem", viaEdgeModel: "ROADMAP_DEPENDS_ON", childModel: "RoadmapItem" }
  };
  const view = buildBandView(snapshotOf(nodes, edges), { model: "RoadmapItem", field: "rank" }, rules)!;
  assert.ok(view);
  const kept = new Set(view.snapshot.nodes.map((node) => node.id));
  assert.ok(kept.has("621") && kept.has("622"), "children come with their records");
  assert.equal(kept.has("617"), false, "other records are hidden by default");
  assert.deepEqual(view.containerMap!.regions.map((region) => [region.anchorId, region.memberIds]), [["347", ["622"]], ["613", ["621"]]]);
  assert.ok(view.snapshot.edges.some((edge) => edge.id === "d1"));
  assert.equal(view.snapshot.edges.some((edge) => edge.id === "i1"), false);

  const shown = buildBandView(snapshotOf(nodes, edges), { model: "RoadmapItem", field: "rank", others: "show" }, rules)!;
  assert.equal(shown.plan.bands.at(-1)!.key, OTHER_BAND_KEY);
  assert.deepEqual(shown.plan.bands.at(-1)!.memberIds, ["617"]);
});

test("columns run left to right and rows top to bottom, with every record inside its lane", () => {
  const nodes = [...ROADMAP, slice("621")];
  const edges = [{ id: "w1", model: "HAS_WORK_SLICE", from: "613", to: "621", props: {} }];
  const rules = { slices: { parentModel: "RoadmapItem", viaEdgeModel: "HAS_WORK_SLICE", childModel: "WorkSlice" } };
  for (const orientation of ["columns", "rows"] as const) {
    const view = buildBandView(snapshotOf(nodes, edges), { model: "RoadmapItem", field: "rank", orientation }, rules)!;
    const layout = layoutBands(view);
    assert.equal(layout.lanes.length, view.plan.bands.length);
    for (let i = 1; i < layout.lanes.length; i += 1) {
      const [before, after] = [layout.lanes[i - 1], layout.lanes[i]];
      if (orientation === "columns") {
        assert.ok(after.x - after.width / 2 > before.x + before.width / 2, "lanes do not overlap, left to right");
        assert.equal(after.height, before.height, "lanes share one length");
      } else {
        assert.ok(after.y - after.height / 2 > before.y + before.height / 2, "lanes do not overlap, top to bottom");
        assert.equal(after.width, before.width);
      }
    }
    for (const band of view.plan.bands) {
      const lane = layout.lanes.find((entry) => entry.key === band.key)!;
      for (const id of band.memberIds) {
        const at = layout.positions[id];
        assert.ok(at, `${id} has a position`);
        assert.ok(Math.abs(at.x - lane.x) < lane.width / 2 && Math.abs(at.y - lane.y) < lane.height / 2, `${id} sits inside ${band.label}`);
      }
    }
    const anchor = layout.positions["613"];
    const child = layout.positions["621"];
    assert.ok(child.y > anchor.y, "children sit below their record's card");
  }
});

test("a crowded band wraps onto another line inside its lane", () => {
  const many = Array.from({ length: 23 }, (_, i) => item(`p${i}`, "idea"));
  const view = buildBandView(snapshotOf([...many, item("a", "planned", 1)]), { model: "RoadmapItem", field: "rank" }, {})!;
  const layout = layoutBands(view);
  const parked = layout.lanes.find((lane) => lane.kind === "last")!;
  const first = layout.lanes.find((lane) => lane.kind === "value")!;
  assert.ok(parked.width > first.width * 2, "23 records make three lines");
  const xs = new Set(many.map((node) => layout.positions[node.id].x));
  assert.equal(xs.size, 3);
});

test("3D band boxes stand in band order along the ground", () => {
  const nodes = [...ROADMAP, slice("621")];
  const edges = [{ id: "w1", model: "HAS_WORK_SLICE", from: "613", to: "621", props: {} }];
  const rules = { slices: { parentModel: "RoadmapItem", viaEdgeModel: "HAS_WORK_SLICE", childModel: "WorkSlice" } };
  for (const [orientation, axis] of [["columns", "x"], ["rows", "z"]] as const) {
    const view = buildBandView(snapshotOf(nodes, edges), { model: "RoadmapItem", field: "rank", orientation }, rules)!;
    const data = toGraph3DData(buildRenderModel(view.snapshot, "data", null, view.containerMap));
    for (const floors of ["none", "status"] as const) {
      const plan = buildBandBoxPlan(data, view, floors);
      assert.deepEqual(plan.boxes.map((box) => box.key), view.plan.bands.map((band) => band.key));
      assert.deepEqual(plan.boxes.map((box) => box.label), view.plan.bands.map((band) => band.label));
      for (let i = 1; i < plan.boxes.length; i += 1) {
        // Left to right along x; along z the first band is nearest the camera, which looks from +z.
        const step = plan.boxes[i].center[axis] - plan.boxes[i - 1].center[axis];
        assert.ok(axis === "x" ? step > 0 : step < 0, `box ${i} follows box ${i - 1} along ${axis}`);
        assert.ok(boxesSeparated(plan.boxes[i], plan.boxes[i - 1], 1));
      }
      // The child and the open region both sit in their record's band.
      const band613 = view.plan.bandOf.get("613");
      assert.equal(plan.boxOf.get("621"), band613);
      assert.equal(plan.boxOf.get("visual-container:613"), band613);
    }
  }
});

test("untangling puts linked records level with each other and leaves unlinked order alone", () => {
  const nodes = [item("a1", "open", 1), item("a2", "open", 1), item("a3", "open", 1), item("b1", "open", 2), item("b2", "open", 2), item("b3", "open", 2)];
  const plan = planBands(nodes, { ...SETTINGS, statusField: "" }, "int");
  // b1 links to a3 and b3 to a1: crossed in label order.
  untangleBands(plan, [{ from: "b1", to: "a3" }, { from: "b3", to: "a1" }]);
  const [a, b] = plan.bands.map((band) => band.memberIds);
  assert.equal(a.indexOf("a3"), b.indexOf("b1"));
  assert.equal(a.indexOf("a1"), b.indexOf("b3"));

  const plain = planBands(nodes, { ...SETTINGS, statusField: "" }, "int");
  untangleBands(plain, []);
  assert.deepEqual(plain.bands.map((band) => band.memberIds), [["a1", "a2", "a3"], ["b1", "b2", "b3"]]);
});

test("3D band records hold fixed places inside their cells, in band order", () => {
  const view = buildBandView(snapshotOf(ROADMAP), { model: "RoadmapItem", field: "rank" }, {})!;
  const data = toGraph3DData(buildRenderModel(view.snapshot, "data", null, view.containerMap));
  for (const floors of ["none", "status"] as const) {
    const plan = buildBandBoxPlan(data, view, floors);
    assert.ok(plan.pins);
    for (const band of view.plan.bands) {
      const placed = band.memberIds.map((id) => plan.pins!.get(id)!);
      placed.forEach((pin, i) => {
        const cell = plan.cellOf.get(band.memberIds[i])!;
        for (const axis of ["x", "y", "z"] as const) {
          assert.ok(Math.abs(pin[axis] - cell.center[axis]) <= cell.size[axis] / 2, `${band.memberIds[i]} inside its cell on ${axis}`);
        }
      });
    }
    const completed = view.plan.bands[0].memberIds.map((id) => plan.pins!.get(id)!);
    if (floors === "none") assert.ok(completed[0].y > completed[1].y || completed[0].x < completed[1].x, "read top to bottom, then left to right");
  }
});
