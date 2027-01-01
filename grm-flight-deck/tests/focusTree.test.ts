import assert from "node:assert/strict";
import test from "node:test";

import { fetchFocus } from "../src/api";
import { fixtureFocusSnapshot, fixtureSnapshot } from "../src/fixtures";
import {
  buildFocusTree,
  FOCUS_MAX_DEPTH,
  FOCUS_NO_STATUS_COLOR,
  FOCUS_PER_ROW,
  FOCUS_SIZES,
  FOCUS_STATUSES,
  focusFromSnapshot,
  focusStatus,
  layoutFocusTree,
  orderBranch,
  recordTitle,
  type FocusBox,
  type FocusBranch,
  type FocusTreeNode
} from "../src/focusTree";
import { createFlightDeckGraphStore } from "../src/graphStore";
import type { FlightDeckEdge, FlightDeckFocusResponse, FlightDeckNode, FlightDeckSnapshot, FocusRequest } from "../src/types";

const node = (id: string, model: string, props: FlightDeckNode["props"] = {}): FlightDeckNode => ({ id, model, label: `${model}: ${props.title ?? id}`, props });
const edge = (id: string, model: string, from: string, to: string): FlightDeckEdge => ({ id, model, from, to, props: {} });

const SCHEMA = [
  { model: "HAS_SLICE", fromModel: "Roadmap", toModel: "Slice" },
  { model: "HAS_CRITERION", fromModel: "Slice", toModel: "Criterion" },
  { model: "HAS_NOTE", fromModel: "Criterion", toModel: "Note" },
  { model: "HAS_DEEP", fromModel: "Note", toModel: "Deep" },
  { model: "DEPENDS_ON", fromModel: "Slice", toModel: "Slice" },
  { model: "INFORMS", fromModel: "Decision", toModel: "Slice" },
  { model: "INFORMS_ROADMAP", fromModel: "Decision", toModel: "Roadmap" },
  { model: "HAS_ROADMAP", fromModel: "Product", toModel: "Roadmap" }
];

function graphOf(nodes: FlightDeckNode[], edges: FlightDeckEdge[]): FlightDeckSnapshot {
  return {
    workspace: "focus-test",
    nodeModels: [...new Set(nodes.map((entry) => entry.model))],
    edgeModels: SCHEMA.map((entry) => entry.model),
    schemaEdges: SCHEMA,
    nodes,
    edges,
    modelLimit: 50,
    omittedEdges: 0,
    source: "fixture"
  };
}

// One roadmap, three slices of mixed status, criteria under two of them, a chain four links
// deep, a dependency between two slices, and a decision that informs the roadmap and a slice.
const GRAPH = graphOf(
  [
    node("1", "Roadmap", { title: "Roadmap", status: "in progress 2026-12-26 - agents at work" }),
    node("10", "Slice", { title: "Bravo", status: "open" }),
    node("11", "Slice", { title: "Alpha", status: "completed - merged as PR 12" }),
    node("12", "Slice", { title: "Charlie", status: "deferred until next quarter" }),
    node("20", "Criterion", { title: "Tests pass", status: "open" }),
    node("21", "Criterion", { title: "Docs written", status: "completed" }),
    node("22", "Criterion", { title: "Reviewed" }),
    node("30", "Note", { title: "A note" }),
    node("40", "Deep", { title: "Four links out" }),
    node("50", "Decision", { title: "Correctness first", status: "accepted" })
  ],
  [
    edge("e1", "HAS_SLICE", "1", "10"),
    edge("e2", "HAS_SLICE", "1", "11"),
    edge("e3", "HAS_SLICE", "1", "12"),
    edge("e4", "HAS_CRITERION", "10", "20"),
    edge("e5", "HAS_CRITERION", "10", "21"),
    edge("e6", "HAS_CRITERION", "11", "22"),
    edge("e7", "HAS_NOTE", "20", "30"),
    edge("e8", "HAS_DEEP", "30", "40"),
    edge("e9", "DEPENDS_ON", "10", "11"),
    edge("e10", "INFORMS", "50", "10"),
    edge("e11", "INFORMS_ROADMAP", "50", "1")
  ]
);

const request = (patch: Partial<FocusRequest> = {}): FocusRequest => ({ model: "Roadmap", id: "1", depth: 2, incoming: false, ...patch });
const focus = (patch: Partial<FocusRequest> = {}, cap?: number): FlightDeckFocusResponse => {
  const response = focusFromSnapshot(GRAPH, request(patch), cap);
  assert.ok(response, "the focused record exists");
  return response;
};
const ids = (response: FlightDeckFocusResponse) => response.result.nodes.map((entry) => entry.id).sort();
const branch = (parent: FocusTreeNode, key: string) => {
  const found = parent.branches.find((entry) => `${entry.direction}:${entry.edgeModel}` === key);
  assert.ok(found, `branch ${key} under ${parent.node.id}`);
  return found;
};
const childIds = (parent: FocusTreeNode, key: string) => branch(parent, key).children.map((child) => child.node.id);

test("statuses are grouped by their leading words, not an exact vocabulary", () => {
  assert.equal(focusStatus("completed - merged as PR 12"), "done");
  assert.equal(focusStatus("in progress 2026-12-26 - agents at work"), "active");
  assert.equal(focusStatus("In review"), "active");
  assert.equal(focusStatus("open"), "planned");
  assert.equal(focusStatus("planned"), "planned");
  assert.equal(focusStatus("proposed - awaiting review"), "planned");
  assert.equal(focusStatus("deferred until next quarter"), "parked");
  assert.equal(focusStatus("superseded by 645"), "parked");
  assert.equal(focusStatus("something else entirely"), "other");
  // No status at all is different from a status nobody recognises.
  assert.equal(focusStatus(undefined), null);
  assert.equal(focusStatus("  "), null);
  assert.equal(focusStatus(3), null);
});

test("record titles drop the model prefix the gateway puts on labels", () => {
  assert.equal(recordTitle(node("1", "Slice", { title: " Alpha " })), "Alpha");
  assert.equal(recordTitle({ model: "Slice", label: "Slice: Alpha", props: {} }), "Alpha");
  assert.equal(recordTitle({ model: "Slice", label: "Slice #9", props: {} }), "Slice #9");
});

test("a fixture-mode focus walks outgoing links to the depth asked, like the gateway", () => {
  assert.deepEqual(ids(focus({ depth: 1 })), ["1", "10", "11", "12"]);
  const two = focus();
  assert.deepEqual(ids(two), ["1", "10", "11", "12", "20", "21", "22"]);
  assert.deepEqual(two.depths, { "1": 0, "10": 1, "11": 1, "12": 1, "20": 2, "21": 2, "22": 2 });
  assert.equal(two.truncated, false);
  assert.equal(two.incoming, false);
  // Links between records already reached are part of the result.
  assert.ok(two.result.edges.some((entry) => entry.id === "e9"));
  // Three links is the most: the record four links out never arrives.
  const deep = focus({ depth: 9 });
  assert.equal(deep.depth, FOCUS_MAX_DEPTH);
  assert.deepEqual(ids(deep), ["1", "10", "11", "12", "20", "21", "22", "30"]);
  assert.equal(focus({ depth: 0 }).depth, 1);

  assert.equal(focusFromSnapshot(GRAPH, request({ id: "404" })), null);
  assert.equal(focusFromSnapshot(GRAPH, request({ model: "Slice", id: "1" })), null);
});

test("incoming links are walked only when asked", () => {
  assert.ok(!ids(focus()).includes("50"));
  const both = focus({ incoming: true });
  assert.equal(both.depths["50"], 1);
  assert.ok(both.result.edges.some((entry) => entry.id === "e10"), "the decision's link to the slice is kept");
  const slice = focus({ model: "Slice", id: "10", depth: 1, incoming: true });
  assert.deepEqual(ids(slice), ["1", "10", "11", "20", "21", "50"]);
});

test("the record cap truncates the walk and says so", () => {
  const capped = focus({}, 3);
  assert.equal(capped.result.nodes.length, 3);
  assert.equal(capped.truncated, true);
  assert.equal(capped.truncatedAtDepth, 1);
  assert.match(capped.partialReason ?? "", /cap of 3 records/);
  assert.equal(capped.result.partialReason, capped.partialReason);
  assert.equal(capped.omittedEdges, 1);
  assert.ok(capped.result.edges.every((entry) => entry.from in capped.depths && entry.to in capped.depths));
  assert.equal(focus({}, 7).truncated, false);
  assert.equal(focus({}, 6).truncatedAtDepth, 2);
});

test("branches are grouped by relationship and direction, outgoing first", () => {
  const tree = buildFocusTree(focus({ incoming: true }));
  assert.ok(tree);
  assert.deepEqual(tree.root.branches.map((entry) => `${entry.direction}:${entry.edgeModel}`), ["out:HAS_SLICE", "in:INFORMS_ROADMAP"]);
  assert.equal(branch(tree.root, "out:HAS_SLICE").childModel, "Slice");
  const bravo = branch(tree.root, "out:HAS_SLICE").children.find((child) => child.node.id === "10")!;
  assert.deepEqual(bravo.branches.map((entry) => `${entry.direction}:${entry.edgeModel}`), ["out:DEPENDS_ON", "out:HAS_CRITERION", "in:INFORMS"]);
  // The link that led here is not walked back: the roadmap is not under its own slice.
  assert.ok(!bravo.branches.some((entry) => entry.edgeModel === "HAS_SLICE"));
});

test("a record linked from several places is drawn under each, and walked from once", () => {
  const tree = buildFocusTree(focus({ incoming: true }))!;
  const slices = branch(tree.root, "out:HAS_SLICE").children;
  const bravo = slices.find((child) => child.node.id === "10")!;
  const alpha = slices.find((child) => child.node.id === "11")!;
  // Alpha hangs off the roadmap; under Bravo's dependency it is a reference.
  assert.equal(alpha.repeat, false);
  const dependency = branch(bravo, "out:DEPENDS_ON").children[0];
  assert.equal(dependency.node.id, "11");
  assert.equal(dependency.repeat, true);
  assert.deepEqual(dependency.branches, []);
  // The decision informs the roadmap and the slice: it shows under both.
  assert.equal(branch(tree.root, "in:INFORMS_ROADMAP").children[0].repeat, false);
  assert.deepEqual(childIds(bravo, "in:INFORMS"), ["50"]);
  assert.equal(branch(bravo, "in:INFORMS").children[0].repeat, true);
  // Alpha sees Bravo depending on it only because incoming links were walked.
  assert.deepEqual(childIds(alpha, "in:DEPENDS_ON"), ["10"]);
  assert.equal(tree.recordCount, 8);
  // Alpha under Bravo, Bravo under Alpha, and the decision again under Bravo. Nothing hangs
  // off the decision: it points at the roadmap, so it is shown and not walked from.
  assert.deepEqual(branch(tree.root, "in:INFORMS_ROADMAP").children[0].branches, []);
  assert.equal(tree.repeatCount, 3);

  const outOnly = buildFocusTree(focus())!;
  const alphaOut = branch(outOnly.root, "out:HAS_SLICE").children.find((child) => child.node.id === "11")!;
  assert.ok(!alphaOut.branches.some((entry) => entry.direction === "in"));
  assert.equal(outOnly.root.branches.length, 1);
});

test("a record that points at the focus is shown but never walked from", () => {
  // A product owns three roadmaps; the second has a slice of its own.
  const owned = graphOf(
    [
      node("p", "Product", { title: "Product" }),
      node("1", "Roadmap", { title: "Focused" }),
      node("2", "Roadmap", { title: "Sibling" }),
      node("3", "Roadmap", { title: "Other sibling" }),
      node("10", "Slice", { title: "Slice" }),
      node("19", "Slice", { title: "Sibling's slice" }),
      node("50", "Decision", { title: "Decision" }),
      node("59", "Slice", { title: "Another slice the decision informs" })
    ],
    [
      edge("o1", "HAS_ROADMAP", "p", "1"),
      edge("o2", "HAS_ROADMAP", "p", "2"),
      edge("o3", "HAS_ROADMAP", "p", "3"),
      edge("s1", "HAS_SLICE", "1", "10"),
      edge("s2", "HAS_SLICE", "2", "19"),
      edge("d1", "INFORMS", "50", "10"),
      edge("d2", "INFORMS", "50", "59")
    ]
  );
  const response = focusFromSnapshot(owned, request({ depth: 3, incoming: true }))!;
  // The product and the decision are there; the siblings, and what hangs off them, are not.
  assert.deepEqual(ids(response), ["1", "10", "50", "p"]);
  assert.deepEqual(response.depths, { "1": 0, p: 1, "10": 1, "50": 2 });
  assert.deepEqual(response.result.edges.map((entry) => entry.id).sort(), ["d1", "o1", "s1"]);
  const tree = buildFocusTree(response)!;
  const product = branch(tree.root, "in:HAS_ROADMAP").children[0];
  assert.equal(product.node.id, "p");
  assert.equal(product.walked, false);
  assert.deepEqual(product.branches, []);
  const slice = branch(tree.root, "out:HAS_SLICE").children[0];
  assert.equal(slice.walked, true);
  const decision = branch(slice, "in:INFORMS").children[0];
  assert.equal(decision.node.id, "50");
  assert.deepEqual(decision.branches, []);
  assert.equal(tree.recordCount, 4);

  // The tree draws nothing under an arriving record even when the result holds its links,
  // as a result from an older gateway would.
  const everything: FlightDeckFocusResponse = {
    ...response,
    depths: Object.fromEntries(owned.nodes.map((entry) => [entry.id, 1])),
    result: { ...response.result, nodes: owned.nodes, edges: owned.edges }
  };
  const guarded = buildFocusTree(everything)!;
  assert.deepEqual(branch(guarded.root, "in:HAS_ROADMAP").children[0].branches, []);
  assert.equal(guarded.recordCount, 4);

  // Walking down is unaffected: from the product, every roadmap and its slices.
  const down = focusFromSnapshot(owned, request({ model: "Product", id: "p", depth: 2, incoming: true }))!;
  assert.deepEqual(ids(down), ["1", "10", "19", "2", "3", "p"]);
});

test("records at the depth limit are leaves", () => {
  const tree = buildFocusTree(focus({ depth: 1 }))!;
  for (const child of branch(tree.root, "out:HAS_SLICE").children) assert.deepEqual(child.branches, []);
});

test("children are ordered by status by default: finished first, parked last", () => {
  const tree = buildFocusTree(focus())!;
  const slices = branch(tree.root, "out:HAS_SLICE");
  assert.equal(slices.orderedBy, "status");
  assert.deepEqual(slices.children.map((child) => child.node.id), ["11", "10", "12"]);
  const bravo = slices.children.find((child) => child.node.id === "10")!;
  assert.deepEqual(childIds(bravo, "out:HAS_CRITERION"), ["21", "20"]);
});

test("a numeric rank orders children when the records have one", () => {
  const ranked = [
    node("a", "Slice", { title: "Zulu", rank: 3, status: "open" }),
    node("b", "Slice", { title: "Yankee", rank: 1, status: "open" }),
    node("c", "Slice", { title: "Xray", rank: "2", status: "in progress" }),
    node("d", "Slice", { title: "Whiskey", rank: 9, status: "completed" }),
    node("e", "Slice", { title: "Victor", status: "open" }),
    node("f", "Slice", { title: "Uniform", rank: 0, status: "deferred" })
  ];
  const order = orderBranch(ranked, "Slice", graphOf(ranked, []), undefined);
  assert.equal(order.by, "rank");
  // Finished first and parked last, as the ordered bands do; the rest by rank, missing rank after.
  assert.deepEqual(order.ids, ["d", "b", "c", "a", "e", "f"]);
});

test("records with neither rank nor status are ordered by name", () => {
  const plain = [node("a", "Note", { title: "item 10" }), node("b", "Note", { title: "Item 9" }), node("c", "Note", { title: "item 2" })];
  const order = orderBranch(plain, "Note", graphOf(plain, []), undefined);
  assert.equal(order.by, "name");
  assert.deepEqual(order.ids, ["c", "b", "a"]);
});

test("a field chosen under Ordered Bands orders the branches of that model", () => {
  const dated = [
    node("a", "Slice", { title: "A", due: "2026-12-30", status: "open" }),
    node("b", "Slice", { title: "B", due: "2026-12-01", status: "open" }),
    node("c", "Slice", { title: "C", status: "open" }),
    node("d", "Slice", { title: "D", due: "2027-01-05", status: "completed" })
  ];
  const graph = graphOf(dated, []);
  const byDue = orderBranch(dated, "Slice", graph, { model: "Slice", field: "due" });
  assert.equal(byDue.by, "due");
  assert.deepEqual(byDue.ids, ["d", "b", "a", "c"]);
  // Not grouped: plain field order. Hidden groups still keep every record in the tree.
  assert.deepEqual(orderBranch(dated, "Slice", graph, { model: "Slice", field: "due", grouping: "off" }).ids, ["b", "a", "d", "c"]);
  assert.deepEqual(orderBranch(dated, "Slice", graph, { model: "Slice", field: "due", grouping: "hide" }).ids.slice().sort(), ["a", "b", "c", "d"]);
  // Settings for another model, or a field the model lacks, leave the default.
  assert.equal(orderBranch(dated, "Slice", graph, { model: "Roadmap", field: "due" }).by, "status");
  assert.equal(orderBranch(dated, "Slice", graph, { model: "Slice", field: "nope" }).by, "status");

  const tree = buildFocusTree(focus(), { model: "Slice", field: "title" })!;
  assert.equal(branch(tree.root, "out:HAS_SLICE").orderedBy, "title");
  // Alpha is finished so it leads; Charlie is parked so it trails, whatever its title.
  assert.deepEqual(childIds(tree.root, "out:HAS_SLICE"), ["11", "10", "12"]);
});

function overlaps(a: FocusBox, b: FocusBox): boolean {
  return Math.abs(a.x - b.x) < (a.w + b.w) / 2 - 0.01 && Math.abs(a.z - b.z) < (a.d + b.d) / 2 - 0.01;
}

test("the layout is a tree running away from the root, with the first record nearest the camera", () => {
  const tree = buildFocusTree(focus({ incoming: true }))!;
  const layout = layoutFocusTree(tree, () => "#123456");
  const byKey = new Map(layout.boxes.map((box) => [box.key, box]));
  const root = layout.boxes.find((box) => box.kind === "root")!;
  assert.equal(root.recordId, "1");
  assert.deepEqual([root.w, root.h, root.d], [FOCUS_SIZES.root.w, FOCUS_SIZES.root.h, FOCUS_SIZES.root.d]);
  assert.equal(layout.boxes.filter((box) => box.kind === "root").length, 1);

  // Every box of the tree is drawn exactly once, and nothing overlaps.
  assert.equal(new Set(layout.boxes.map((box) => box.key)).size, layout.boxes.length);
  for (const a of layout.boxes) for (const b of layout.boxes) if (a.key < b.key) assert.ok(!overlaps(a, b), `${a.key} overlaps ${b.key}`);
  for (const box of layout.boxes) assert.equal(box.y, box.h / 2, "boxes stand on the ground");

  // Branch headers sit between a record and its children, further from the root each step.
  const slices = branch(tree.root, "out:HAS_SLICE");
  const header = byKey.get(slices.key)!;
  assert.equal(header.kind, "branch");
  assert.equal(header.tag, "HAS_SLICE");
  assert.equal(header.count, 3);
  assert.equal(header.orderedBy, "status");
  assert.ok(root.x < header.x);
  const sliceBoxes = slices.children.map((child) => byKey.get(child.key)!);
  for (const box of sliceBoxes) assert.ok(header.x < box.x);
  // In order, the first nearest the camera: larger z, as the 3D ordered bands place rows.
  assert.deepEqual(sliceBoxes.map((box) => box.recordId), ["11", "10", "12"]);
  assert.ok(sliceBoxes[0].z > sliceBoxes[1].z && sliceBoxes[1].z > sliceBoxes[2].z);
  // A branch is titled with its relationship model alone; its connectors carry the direction.
  assert.equal(byKey.get(branch(tree.root, "in:INFORMS_ROADMAP").key)!.tag, "INFORMS_ROADMAP");
  assert.equal(byKey.get(branch(tree.root, "in:INFORMS_ROADMAP").key)!.direction, "in");

  // Status colours the face; a record without one is neutral, never its model's colour, which
  // could be mistaken for a status. The model colour is kept apart, for the stripe.
  const alpha = sliceBoxes[0];
  assert.equal(alpha.status, "done");
  assert.equal(alpha.statusText, "completed - merged as PR 12");
  assert.notEqual(alpha.color, "#123456");
  assert.equal(alpha.modelColor, "#123456");
  const reviewed = layout.boxes.find((box) => box.recordId === "22")!;
  assert.equal(reviewed.status, null);
  assert.equal(reviewed.color, FOCUS_NO_STATUS_COLOR);
  assert.equal(reviewed.modelColor, "#123456");
  assert.ok(FOCUS_STATUSES.every((entry) => entry.color !== FOCUS_NO_STATUS_COLOR));
  assert.equal(layout.boxes.filter((box) => box.repeat).length, tree.repeatCount);

  // The plan is centred on the ground and its bounds hold every box.
  assert.ok(Math.abs(layout.bounds.minX + layout.bounds.maxX) < 0.02);
  assert.ok(Math.abs(layout.bounds.minZ + layout.bounds.maxZ) < 0.02);
  for (const box of layout.boxes) {
    assert.ok(box.x - box.w / 2 >= layout.bounds.minX - 0.01 && box.x + box.w / 2 <= layout.bounds.maxX + 0.01);
    assert.ok(box.z - box.d / 2 >= layout.bounds.minZ - 0.01 && box.z + box.d / 2 <= layout.bounds.maxZ + 0.01);
  }
});

test("connectors are straight, axis-aligned lines that join every box to the tree", () => {
  const layout = layoutFocusTree(buildFocusTree(focus({ incoming: true }))!);
  assert.ok(layout.lines.length > 0);
  for (const [x1, z1, x2, z2] of layout.lines) {
    assert.ok(x1 === x2 || z1 === z2, "each connector runs along one axis");
    assert.ok(x1 !== x2 || z1 !== z2, "no zero-length connectors");
  }
  // Every box has a connector ending on, or passing under, its centre line.
  const touches = (box: FocusBox) => layout.lines.some(([x1, z1, x2, z2]) =>
    z1 === z2 && Math.abs(z1 - box.z) < 0.01 && Math.min(x1, x2) <= box.x + 0.01 && Math.max(x1, x2) >= box.x - 0.01);
  for (const box of layout.boxes) assert.ok(touches(box), `${box.key} is connected`);
});

test("arrowheads on the connectors carry each link's direction, and no title does", () => {
  const tree = buildFocusTree(focus({ incoming: true }))!;
  const layout = layoutFocusTree(tree);
  const byKey = new Map(layout.boxes.map((box) => [box.key, box]));
  const headsAt = (key: string) => layout.arrows.filter((entry) => entry.key === key);
  const branches: FocusBranch[] = [];
  const collect = (node: FocusTreeNode) => node.branches.forEach((entry) => {
    branches.push(entry);
    entry.children.forEach(collect);
  });
  collect(tree.root);
  assert.ok(branches.some((entry) => entry.direction === "out") && branches.some((entry) => entry.direction === "in"));

  // Outgoing links run away from the focused record, so their heads point along +x at the
  // linked records; incoming links arrive at the record nearer the root, so theirs point back.
  const out = branch(tree.root, "out:HAS_SLICE");
  const into = branch(tree.root, "in:INFORMS_ROADMAP");
  assert.deepEqual(headsAt(out.key).map((entry) => [entry.direction, entry.toward]), [["out", 1]]);
  assert.deepEqual(headsAt(into.key).map((entry) => [entry.direction, entry.toward]), [["in", -1]]);

  for (const entry of branches) {
    const header = byKey.get(entry.key)!;
    const toward = entry.direction === "out" ? 1 : -1;
    // One head in front of the branch, in the clear ground between its parent and it.
    const [head, ...extra] = headsAt(entry.key);
    assert.equal(extra.length, 0);
    assert.equal(head.toward, toward);
    assert.equal(head.z, header.z);
    assert.ok(head.x < header.x - header.w / 2);
    // And one in front of each record of the branch, or of each row of them, pointing the same way.
    const records = entry.children.map((child) => byKey.get(child.key)!);
    const rows = new Set(records.map((box) => box.z));
    const heads = entry.children.flatMap((child) => headsAt(child.key));
    assert.equal(heads.length, rows.size, `${entry.key} has a head per row`);
    assert.deepEqual([...new Set(heads.map((item) => item.z))].sort(), [...rows].sort());
    for (const item of heads) {
      assert.equal(item.toward, toward);
      assert.equal(item.direction, entry.direction);
      assert.ok(item.x > header.x + header.w / 2 && item.x < Math.min(...records.map((box) => box.x - box.w / 2)));
    }
  }
  assert.equal(layout.arrows.length, branches.length + branches.reduce((sum, entry) => sum + new Set(entry.children.map((child) => byKey.get(child.key)!.z)).size, 0));

  // Every head lies on a connector that runs along x, clear of every box.
  for (const head of layout.arrows) {
    assert.ok(layout.lines.some(([x1, z1, x2, z2]) => z1 === z2 && Math.abs(z1 - head.z) < 0.01 && Math.min(x1, x2) < head.x && Math.max(x1, x2) > head.x), `${head.key} lies on a connector`);
    for (const box of layout.boxes) assert.ok(Math.abs(head.x - box.x) > box.w / 2 + 1 || Math.abs(head.z - box.z) > box.d / 2, `${head.key} is clear of ${box.key}`);
  }

  // Direction is not written on any box.
  for (const box of layout.boxes) assert.doesNotMatch(`${box.tag} ${box.title}`, /[←→⟵⟶⇐⇒]|<-|->/);
  for (const entry of branches) assert.equal(byKey.get(entry.key)!.tag, entry.edgeModel);

  // Links out only: every head points away from the focused record.
  const outOnly = layoutFocusTree(buildFocusTree(focus())!);
  assert.ok(outOnly.arrows.length > 0);
  assert.ok(outOnly.arrows.every((entry) => entry.toward === 1 && entry.direction === "out"));
});

test("records with nothing under them wrap into rows, one lane per status", () => {
  const many = [
    node("1", "Roadmap", { title: "Roadmap" }),
    ...Array.from({ length: 11 }, (_, i) => node(String(100 + i), "Slice", { title: `Slice ${i}`, status: i < 6 ? "completed" : i < 9 ? "in progress" : "open" }))
  ];
  const graph = graphOf(many, many.slice(1).map((entry, i) => edge(`e${i}`, "HAS_SLICE", "1", entry.id)));
  const response = focusFromSnapshot(graph, request({ depth: 1 }))!;
  const tree = buildFocusTree(response)!;
  const layout = layoutFocusTree(tree);
  const records = layout.boxes.filter((box) => box.kind === "record");
  const rows = new Map<number, FocusBox[]>();
  for (const box of records) rows.set(box.z, [...(rows.get(box.z) ?? []), box]);
  // 6 done (4 + 2), 3 in progress, 2 open: four rows, none mixing statuses, none over the row length.
  assert.equal(rows.size, 4);
  for (const row of rows.values()) {
    assert.ok(row.length <= FOCUS_PER_ROW);
    assert.equal(new Set(row.map((box) => box.status)).size, 1);
  }
  const nearestFirst = [...rows.keys()].sort((a, b) => b - a).map((z) => rows.get(z)![0].status);
  assert.deepEqual(nearestFirst, ["done", "done", "active", "planned"]);
});

test("the fixture gives a roadmap item slices of mixed status, subordinate records and an incoming decision", async () => {
  const graph = fixtureFocusSnapshot;
  // The focus fixture adds to the snapshot fixture without changing it.
  assert.equal(fixtureSnapshot.nodes.length, 40);
  assert.equal(new Set(graph.nodes.map((entry) => entry.id)).size, graph.nodes.length);
  assert.equal(new Set(graph.edges.map((entry) => entry.id)).size, graph.edges.length);
  const models = new Map(graph.nodes.map((entry) => [entry.id, entry.model]));
  for (const link of graph.edges) {
    const schema = graph.schemaEdges!.find((entry) => entry.model === link.model);
    assert.ok(schema, `${link.model} is in the schema`);
    assert.equal(models.get(link.from), schema.fromModel, link.id);
    assert.equal(models.get(link.to), schema.toModel, link.id);
  }

  const settings = { ...createFlightDeckGraphStore().getState().settings, useFixtureData: true, workspace: "renamed-memory" };
  const response = await fetchFocus(settings, { model: "RoadmapItem", id: "13", depth: 2, incoming: true });
  assert.equal(response.workspace, "renamed-memory");
  assert.equal(response.truncated, false);
  const tree = buildFocusTree(response)!;
  const slices = branch(tree.root, "out:HAS_WORK_SLICE");
  assert.equal(slices.children.length, 4);
  assert.ok(new Set(slices.children.map((child) => focusStatus(child.node.props.status))).size >= 3, "mixed statuses");
  for (const slice of slices.children) {
    assert.ok(slice.branches.length >= 3, `slice ${slice.node.id} has subordinate branches`);
    assert.ok(slice.branches.some((entry) => entry.edgeModel === "HAS_ACCEPTANCE_CRITERION"));
    assert.ok(slice.branches.some((entry) => entry.edgeModel === "HAS_EFFORT_ESTIMATE"));
  }
  assert.deepEqual(childIds(tree.root, "in:INFORMS_ROADMAP_ITEM"), ["950"]);
  const designed = slices.children.find((child) => child.node.id === "568")!;
  assert.deepEqual(childIds(designed, "in:INFORMS_WORK_SLICE").sort(), ["950", "951"]);
  // Records the bounded snapshot does not hold are still reached by the focus.
  assert.ok(response.result.nodes.some((entry) => !fixtureSnapshot.nodes.some((known) => known.id === entry.id)));

  await assert.rejects(fetchFocus(settings, { model: "RoadmapItem", id: "999", depth: 2, incoming: true }), /no RoadmapItem record with id 999/);
});

test("the store keeps a trail while drilling down and returns to the earlier selection", () => {
  const store = createFlightDeckGraphStore();
  // The Data view: the store opens on the Summary page.
  store.selectWorkspacePanel("query");
  store.loadSnapshot({ ...GRAPH, nodes: GRAPH.nodes.filter((entry) => entry.model !== "Criterion"), edges: [] });
  store.selectGraphItem({ kind: "node", id: "10" });

  store.openFocus(request());
  assert.equal(store.getState().focus?.status, "loading");
  assert.deepEqual(store.getState().focus?.trail, []);
  store.loadFocusResult(focus());
  // A new focus starts with its own record selected, whatever was selected in the graph.
  assert.equal(store.getState().selectedItem?.id, "1");
  // Records the snapshot does not hold can be selected from the focus result.
  store.selectGraphItem({ kind: "node", id: "20" });
  assert.equal(store.getState().selectedItem?.model, "Criterion");
  // Fetching the same focus again keeps that selection while it is still part of the result.
  store.openFocus(request());
  store.loadFocusResult(focus());
  assert.equal(store.getState().selectedItem?.id, "20");
  store.openFocus(request({ depth: 1 }));
  store.loadFocusResult(focus({ depth: 1 }));
  assert.equal(store.getState().selectedItem?.id, "1", "a selection the new bounds leave out falls back to the focused record");

  // Drill down: the trail remembers the roadmap, and the new root is selected once loaded.
  store.openFocus(request({ model: "Slice", id: "10" }));
  assert.equal(store.getState().focus?.result, null);
  assert.deepEqual(store.getState().focus?.trail.map((crumb) => crumb.label), ["Roadmap: Roadmap"]);
  // An answer for a focus that is no longer wanted is ignored.
  store.loadFocusResult(focus());
  assert.equal(store.getState().focus?.status, "loading");
  store.loadFocusResult(focus({ model: "Slice", id: "10" }));
  assert.equal(store.getState().focus?.status, "ready");
  assert.equal(store.getState().selectedItem?.id, "10", "the new focused record is selected");
  store.selectGraphItem(null);

  // A refresh keeps what is on screen until the answer, and the trail with it.
  store.openFocus(request({ model: "Slice", id: "10" }));
  assert.equal(store.getState().focus?.status, "loading");
  assert.ok(store.getState().focus?.result);
  assert.equal(store.getState().focus?.trail.length, 1);
  store.failFocus("gateway down");
  assert.equal(store.getState().focus?.status, "failed");
  assert.equal(store.getState().focus?.error, "gateway down");
  assert.ok(store.getState().focus?.result, "a failed refresh keeps the last result");
  store.loadFocusResult(focus({ model: "Slice", id: "10" }));
  assert.equal(store.getState().selectedItem?.id, "10", "with nothing selected, the focused record is");

  // Schema view selects against the snapshot again; the focus is still there on return.
  store.setGraphView("schema");
  assert.equal(store.getState().selectedItem, null);
  store.setGraphView("data");
  assert.ok(store.getState().focus);

  // Back along the trail shortens it.
  store.openFocus(request());
  assert.deepEqual(store.getState().focus?.trail, []);
  store.loadFocusResult(focus());

  store.clearFocus();
  assert.equal(store.getState().focus, null);
  assert.equal(store.getState().selectedItem?.id, "10", "the selection from before the focus is back");

  store.openFocus(request());
  store.disconnect();
  assert.equal(store.getState().focus, null);
});
