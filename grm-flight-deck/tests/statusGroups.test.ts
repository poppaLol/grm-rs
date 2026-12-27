import assert from "node:assert/strict";
import test from "node:test";

import { buildBandBoxPlan, buildBoxPlan, STATUS_FLOORS } from "../src/areaLens";
import { fixtureFocusSnapshot, fixtureSnapshot } from "../src/fixtures";
import { buildFocusTree, focusFromSnapshot, FOCUS_STATUSES, layoutFocusTree } from "../src/focusTree";
import { toGraph3DData } from "../src/graph3dModel";
import {
  buildBandView,
  cellKey,
  dragBoundsOfRenderNode,
  layoutBands,
  STATUS_GUTTER,
  statusLanesDrawn,
  type BandSettingsOverlay
} from "../src/orderedBands";
import { buildRenderModel } from "../src/renderModel";
import {
  groupByStatus,
  normaliseStatus,
  orderByField,
  recordStatusGroup,
  STATUS_GROUPS,
  STATUS_WORDS,
  statusFloorSpec,
  statusGroup,
  statusGroupColor,
  statusGroupLabel,
  statusGroupRank,
  type StatusGroupKey
} from "../src/statusGroups";
import type { FlightDeckNode, FlightDeckSnapshot } from "../src/types";

test("the groups keep one order, one label and one colour each", () => {
  assert.deepEqual(STATUS_GROUPS.map((group) => group.key), ["done", "active", "planned", "other", "none", "parked"]);
  assert.deepEqual(STATUS_GROUPS.map((group) => group.label), ["done", "in progress", "planned", "other status", "no status", "parked"]);
  assert.deepEqual(STATUS_GROUPS.map((group) => statusGroupRank(group.key)), [0, 1, 2, 3, 4, 5]);
  assert.equal(statusGroupLabel("active"), "in progress");
  assert.equal(statusGroupColor("done"), "#2dbe8f");
  // Floors are the same groups bottom to top, so the first group is the top floor.
  assert.deepEqual(statusFloorSpec().keys, ["parked", "none", "other", "planned", "active", "done"]);
});

test("every word of the table lands in its group, whatever follows it", () => {
  for (const [key, words] of Object.entries(STATUS_WORDS) as [StatusGroupKey, readonly string[]][]) {
    for (const word of words) {
      // "ready" and "review" are also the start of longer entries; a tail that is not one of them.
      assert.equal(statusGroup(word), key, word);
      assert.equal(statusGroup(`${word.toUpperCase()} 2026-12-27 - and a note`), key, word);
    }
  }
  const all = Object.values(STATUS_WORDS).flat();
  assert.equal(new Set(all).size, all.length, "no word is in two groups");
});

test("the leading words of real free-text statuses decide the group", () => {
  const cases: [unknown, StatusGroupKey][] = [
    ["completed 2026-12-27 - PRs merged", "done"], ["completed - issue closed", "done"], ["merged", "done"], ["resolved", "done"],
    ["proven-2026-08-11", "done"], ["accepted - reviewed with the team", "done"], ["answered - recorded in the review notes", "done"],
    ["mitigated - scope fixed for this slice", "done"], ["Delivered", "done"], ["finished", "done"], ["shipped in 0.4.0", "done"],
    ["in progress - design", "active"], ["in progress 2026-12-26 - agents at work", "active"], ["in-progress", "active"],
    ["in_progress", "active"], ["InProgress", "active"], ["active", "active"], ["In review", "active"],
    ["in review - PR #172 open", "active"], ["reviewed-merge-ready", "active"], ["partial", "active"], ["partially done", "active"],
    ["implemented locally - unpushed branch", "active"], ["started", "active"], ["confirmed", "active"],
    ["planned - first in the sequence", "planned"], ["planned - next slice (accepted 2026-11-11)", "planned"], ["proposed - awaiting security review", "planned"],
    ["open - awaiting attention", "planned"], ["next", "planned"], ["ready", "planned"], ["approved", "planned"], ["strategic", "planned"],
    ["backlog", "planned"], ["draft", "planned"], ["to do", "planned"], ["not started", "planned"],
    ["parked", "parked"], ["on hold", "parked"], ["on-hold until the audit", "parked"], ["someday", "parked"], ["rejected", "parked"],
    ["abandoned", "parked"], ["withdrawn", "parked"], ["won't do", "parked"], ["wont fix", "parked"],
    ["something else entirely", "other"], ["incomplete", "other"], ["unknown", "other"],
    ["", "none"], ["   ", "none"], [undefined, "none"], [null, "none"], [3, "none"], [true, "none"]
  ];
  for (const [status, group] of cases) assert.equal(statusGroup(status), group, String(status));
});

test("the words the three old rules disagreed about each have one group", () => {
  // The 3D floors called these planned, the bands and the focus view parked.
  assert.equal(statusGroup("deferred 2026-12-26 - waiting on the security review"), "parked");
  assert.equal(statusGroup("idea, largely overtaken"), "parked");
  // The 3D floors called this done, the bands and the focus view parked.
  assert.equal(statusGroup("superseded by 645"), "parked");
  // The 3D floors had no word for these and put them with "no status".
  assert.equal(statusGroup("cancelled"), "parked");
  assert.equal(statusGroup("canceled - no longer needed"), "parked");
  // In hand though stuck: in progress in the 3D floors and the focus view, as before.
  assert.equal(statusGroup("blocked"), "active");
  assert.equal(statusGroup("Blocked until the team agrees the roles"), "active");
  // Waiting for a reviewer is work in hand; "ready" alone is still to come.
  assert.equal(statusGroup("in review"), "active");
  assert.equal(statusGroup("ready for review"), "active");
  assert.equal(statusGroup("ready-for-review - PR 231"), "active");
  assert.equal(statusGroup("ready"), "planned");
  // "partial" was in progress; "partly" fell through to no status.
  assert.equal(statusGroup("partly done - two of five slices merged"), "active");
  assert.equal(statusGroup("partly"), "active");
});

test("a status is read without its case, hyphens, underscores or leading punctuation", () => {
  assert.equal(normaliseStatus("  In-Progress_now"), "in progress now");
  assert.equal(normaliseStatus("[Done] - merged"), "done] merged");
  assert.equal(normaliseStatus("Won\u2019t fix"), "wont fix");
  assert.equal(statusGroup("[done]"), "done");
  assert.equal(statusGroup("OnHold"), "parked");
});

const record = (id: string, props: FlightDeckNode["props"], model = "Ticket"): FlightDeckNode => ({ id, model, label: `${model} ${id}`, props });

test("a record's group is read from the field named for it", () => {
  assert.equal(recordStatusGroup({ status: "done" }), "done");
  assert.equal(recordStatusGroup({ state: "blocked", status: "done" }, "state"), "active");
  assert.equal(recordStatusGroup({ status: "done" }, ""), "none");
  assert.equal(recordStatusGroup({}), "none");
});

test("records are ordered by a field inside their group, and empty groups are left out", () => {
  const tickets = [
    record("a", { state: "open", due: "2026-03-01" }), record("b", { state: "closed", due: "2026-02-01" }),
    record("c", { state: "open", due: "2026-01-15" }), record("d", { state: "closed", due: "2026-01-01" }),
    record("e", { state: "open" }), record("f", { state: "triage", due: "2026-01-10" })
  ];
  const { ordered, scale } = orderByField(tickets, "due");
  assert.equal(scale, "time");
  assert.deepEqual(ordered.map((entry) => entry.id), ["d", "f", "c", "b", "a", "e"], "by date, a missing value last");
  const grouping = groupByStatus(ordered, "state");
  assert.deepEqual(grouping.groups.map((group) => [group.key, group.memberIds]), [["done", ["d", "b"]], ["planned", ["c", "a", "e"]], ["other", ["f"]]]);
  assert.deepEqual(grouping.groups.map((group) => group.label), ["done", "planned", "other status"]);
  assert.equal(grouping.groupOf.get("f"), "other");
  assert.equal(grouping.hasStatus, true);

  const ranked = orderByField([record("x", { rank: "10" }), record("y", { rank: 9 }), record("z", { rank: 2 })], "rank");
  assert.deepEqual(ranked.ordered.map((entry) => entry.id), ["z", "y", "x"], "numbers ascending, not as text");
});

test("a model with no status has one group and nothing to group by", () => {
  const notes = [record("n1", { title: "b" }, "Note"), record("n2", { title: "a" }, "Note")];
  const grouping = groupByStatus(notes);
  assert.deepEqual(grouping.groups.map((group) => group.key), ["none"]);
  assert.equal(grouping.hasStatus, false);
});

// Views.

function snapshotOf(nodes: FlightDeckNode[], edges: FlightDeckSnapshot["edges"] = []): FlightDeckSnapshot {
  return {
    workspace: "test", nodeModels: [...new Set(nodes.map((node) => node.model))].sort(), edgeModels: [...new Set(edges.map((edge) => edge.model))].sort(),
    nodes, edges, modelLimit: 100, omittedEdges: 0, source: "fixture"
  };
}

// Not a roadmap: support tickets with a status field called "state" and a due date.
const TICKETS: FlightDeckNode[] = [
  record("t1", { state: "closed - fixed in 2.1", due: "2026-01-05" }), record("t2", { state: "in progress", due: "2026-01-05" }),
  record("t3", { state: "open", due: "2026-01-12" }), record("t4", { state: "blocked on the vendor", due: "2026-01-12" }),
  record("t5", { state: "deferred 2026-12-26 - next quarter", due: "2026-01-19" }), record("t6", { state: "triage", due: "2026-01-19" }),
  record("t7", { due: "2026-01-19" }), record("t8", { state: "open" }), record("t9", { state: "open", due: "2026-01-05" }),
  record("t10", { state: "open", due: "2026-01-05" }), record("t11", { state: "open", due: "2026-01-05" }),
  record("t12", { state: "open", due: "2026-01-05" }), record("t13", { state: "open", due: "2026-01-05" })
];
const TICKET_BANDS: BandSettingsOverlay = { model: "Ticket", field: "due", statusField: "state", grouping: "off" };

test("2D status lanes: one strip per group in use, in group order, records where band and lane cross", () => {
  for (const orientation of ["columns", "rows"] as const) {
    const view = buildBandView(snapshotOf(TICKETS), { ...TICKET_BANDS, orientation }, {})!;
    assert.equal(view.hasStatus, true);
    const layout = layoutBands(view, true);
    assert.deepEqual(layout.statusLanes.map((lane) => lane.key), ["done", "active", "planned", "other", "none", "parked"]);
    assert.deepEqual(layout.statusLanes.map((lane) => lane.label), ["done", "in progress", "planned", "other status", "no status", "parked"]);
    assert.deepEqual(layout.statusLanes.map((lane) => lane.color), layout.statusLanes.map((lane) => statusGroupColor(lane.key)));
    assert.deepEqual(layout.statusLanes.map((lane) => lane.count), [1, 2, 7, 1, 1, 1]);
    // Along the bands the lanes follow one another without overlapping; across, they span every band.
    const along = orientation === "columns" ? "y" : "x";
    const size = orientation === "columns" ? "height" : "width";
    const across = orientation === "columns" ? "x" : "y";
    const acrossSize = orientation === "columns" ? "width" : "height";
    for (let i = 1; i < layout.statusLanes.length; i += 1) {
      const before = layout.statusLanes[i - 1];
      const lane = layout.statusLanes[i];
      assert.ok(lane[along] - lane[size] / 2 > before[along] + before[size] / 2, `${lane.key} follows ${before.key}`);
    }
    for (const lane of layout.statusLanes) {
      for (const band of layout.lanes) {
        assert.ok(band[across] - band[acrossSize] / 2 >= lane[across] - lane[acrossSize] / 2 - 1e-6);
        assert.ok(band[across] + band[acrossSize] / 2 <= lane[across] + lane[acrossSize] / 2 + 1e-6);
      }
      // The label sits in the gutter, before the first band and clear of the band headers.
      const header = orientation === "columns" ? lane.headerX : lane.headerY;
      assert.equal(header, -STATUS_GUTTER[orientation] / 2);
      assert.ok(lane.labelWidth > 100);
    }
    // Every record is inside the cell of its own band and its own status lane, and no other.
    for (const node of TICKETS) {
      const group = view.statusOf.get(node.id)!;
      assert.equal(group, recordStatusGroup(node.props, "state"));
      const cell = layout.cells.get(cellKey(view.plan.bandOf.get(node.id)!, group))!;
      const position = layout.positions[node.id];
      assert.ok(Math.abs(position.x - cell.x) < cell.width / 2 && Math.abs(position.y - cell.y) < cell.height / 2, `${node.id} in its cell`);
      assert.deepEqual(dragBoundsOfRenderNode(view, layout, node.id), cell, "a drag is held to that cell");
      const lane = layout.statusLanes.find((entry) => entry.key === group)!;
      assert.ok(Math.abs(position[along] - lane[along]) < lane[size] / 2, `${node.id} in the ${group} lane`);
    }
    // Inside a lane the records still run in band order, i.e. by the chosen field.
    for (const group of view.statusGroups) {
      const places = group.memberIds.map((id) => layout.lanes.findIndex((lane) => lane.key === view.plan.bandOf.get(id)));
      assert.deepEqual(places, [...places].sort((a, b) => a - b), `${group.key} in band order`);
    }
    assert.deepEqual(view.statusGroups.find((group) => group.key === "planned")!.memberIds.slice(-2), ["t3", "t8"], "by due date, no date last");
    // No two cards overlap, wrapped cells included (six open tickets share one date).
    const cards = TICKETS.map((node) => layout.positions[node.id]);
    for (let i = 0; i < cards.length; i += 1) for (let j = i + 1; j < cards.length; j += 1) {
      assert.ok(Math.abs(cards[i].x - cards[j].x) >= 210 || Math.abs(cards[i].y - cards[j].y) >= 56, `cards ${i} and ${j} overlap`);
    }
  }
});

test("without status lanes, or without a status, the 2D layout is the plain band layout", () => {
  const view = buildBandView(snapshotOf(TICKETS), TICKET_BANDS, {})!;
  const plain = layoutBands(view);
  assert.deepEqual(plain.statusLanes, []);
  assert.equal(plain.cells.size, 0);
  assert.equal(dragBoundsOfRenderNode(view, plain, "t3"), plain.lanes.find((lane) => lane.key === view.plan.bandOf.get("t3")));

  // A model whose records carry no status: asking for lanes changes nothing at all.
  const notes = Array.from({ length: 5 }, (_, i) => record(`n${i}`, { page: i % 2, title: `Note ${i}` }, "Note"));
  const noteView = buildBandView(snapshotOf(notes), { model: "Note", field: "page" }, {})!;
  assert.equal(noteView.hasStatus, false);
  assert.equal(statusLanesDrawn(noteView, true), false);
  assert.deepEqual(layoutBands(noteView, true), layoutBands(noteView, false));
  // A status on some other model's records does not make lanes for this one.
  const mixed = buildBandView(snapshotOf([...notes, record("x", { status: "done" }, "Other")]), { model: "Note", field: "page", others: "show" }, {})!;
  assert.equal(statusLanesDrawn(mixed, true), false);
});

// One snapshot, three views: each must put every record in the same status group.
function groupsInEveryView(snapshot: FlightDeckSnapshot, bands: BandSettingsOverlay, focusOn: { model: string; id: string }) {
  const view = buildBandView(snapshot, bands, {})!;
  const layout = layoutBands(view, true);
  const laneOf = (id: string): StatusGroupKey | undefined => {
    const position = layout.positions[id];
    return layout.statusLanes.find((lane) => Math.abs(position.x - lane.x) <= lane.width / 2 && Math.abs(position.y - lane.y) <= lane.height / 2)?.key;
  };
  const data = toGraph3DData(buildRenderModel(view.snapshot, "data", null, view.containerMap));
  const plan = buildBandBoxPlan(data, view, "status");
  const focus = focusFromSnapshot(snapshot, { ...focusOn, depth: 3, incoming: true })!;
  const focusBoxes = layoutFocusTree(buildFocusTree(focus, bands)!).boxes;
  const banded = view.plan.bands.flatMap((band) => band.memberIds);
  return { view, layout, plan, banded, laneOf, focusBoxes };
}

test("a record is in the same status group in the 2D lanes, the 3D floors and the focus view", () => {
  const product = fixtureSnapshot.nodes.find((node) => fixtureSnapshot.edges.some((edge) => edge.from === node.id && edge.model === "HAS_ROADMAP_ITEM"))!;
  const hub = record("hub", { state: "open" }, "Queue");
  const ticketSnapshot: FlightDeckSnapshot = {
    ...snapshotOf([hub, ...TICKETS], TICKETS.map((ticket) => ({ id: `q:${ticket.id}`, model: "HOLDS", from: "hub", to: ticket.id, props: {} }))),
    schemaEdges: [{ model: "HOLDS", fromModel: "Queue", toModel: "Ticket" }]
  };
  const cases: [string, FlightDeckSnapshot, BandSettingsOverlay, { model: string; id: string }][] = [
    ["fixture roadmap", fixtureFocusSnapshot, { model: "RoadmapItem", field: "rank" }, { model: product.model, id: product.id }],
    ["fixture slices", fixtureFocusSnapshot, { model: "WorkSlice", field: "readiness", grouping: "off" }, { model: product.model, id: product.id }],
    ["fixture security requirements", fixtureSnapshot, { model: "SecurityRequirement", field: "priority" }, { model: "WorkSlice", id: "566" }],
    ["tickets with their own status field", ticketSnapshot, TICKET_BANDS, { model: "Queue", id: "hub" }]
  ];
  for (const [name, snapshot, bands, focusOn] of cases) {
    const { view, plan, banded, laneOf, focusBoxes } = groupsInEveryView(snapshot, bands, focusOn);
    assert.ok(banded.length > 0, name);
    let inFocus = 0;
    for (const id of banded) {
      const node = snapshot.nodes.find((entry) => entry.id === id)!;
      const expected = recordStatusGroup(node.props, view.settings.statusField);
      assert.equal(laneOf(id), expected, `${name}: ${id} 2D lane`);
      assert.equal(plan.floorOf.get(id), expected, `${name}: ${id} 3D floor`);
      for (const box of focusBoxes.filter((entry) => entry.recordId === id && entry.kind !== "branch")) {
        inFocus += 1;
        assert.equal(box.status ?? "none", expected, `${name}: ${id} focus view`);
        if (box.status) assert.equal(box.color, statusGroupColor(expected), `${name}: ${id} focus colour`);
      }
    }
    assert.ok(inFocus > 0, `${name}: the focus tree draws banded records`);
    // The lanes read top to bottom as the floors read from the top floor down, with the same labels.
    const used = STATUS_GROUPS.filter((group) => banded.some((id) => view.statusOf.get(id) === group.key));
    const { layout } = groupsInEveryView(snapshot, bands, focusOn);
    assert.deepEqual(layout.statusLanes.map((lane) => lane.key), used.map((group) => group.key), name);
    const floorsFromTop = [...plan.floors!.keys].reverse();
    assert.deepEqual(floorsFromTop.filter((key) => used.some((group) => group.key === key)), used.map((group) => group.key), name);
    for (const lane of layout.statusLanes) {
      const floor = plan.floors!.keys.indexOf(lane.key);
      assert.equal(plan.floors!.labels[floor], lane.label, name);
      assert.equal(plan.floors!.colors[floor], lane.color, name);
    }
  }
});

test("the model boxes and the focus legend use the same groups as the lanes", () => {
  const data = toGraph3DData(buildRenderModel(fixtureSnapshot, "data", null, null));
  const plan = buildBoxPlan(data, "model", "status");
  for (const node of data.nodes) assert.equal(plan.floorOf.get(node.id), recordStatusGroup(node.render.props));
  assert.deepEqual(STATUS_FLOORS, statusFloorSpec());
  assert.deepEqual(FOCUS_STATUSES, STATUS_GROUPS.filter((group) => group.key !== "none"));
});
