import assert from "node:assert/strict";
import test from "node:test";

import { fetchWorkspaceOverview } from "../src/api";
import { DRAWING_BUDGET_2D, DRAWING_BUDGET_3D } from "../src/drawingBudget";
import { fixtureSnapshot } from "../src/fixtures";
import { createFlightDeckGraphStore } from "../src/graphStore";
import type { FlightDeckWorkspaceOverview } from "../src/types";
import { fieldsLine, formatShare, overviewFromSnapshot, schemaOnlySnapshot, SENTENCE_NAME_CAP, summaryText, workspaceSummary } from "../src/workspaceSummary";
import { largeWorkspace } from "./largeFixture";

/** A small workspace with every case in it: a tie for largest, empty models, unused and self links, a model nothing links. */
function overview(): FlightDeckWorkspaceOverview {
  return {
    workspace: "delivery",
    backend: "in-memory",
    source: "service",
    fullWorkspace: {
      nodeCount: 4526,
      edgeCount: 7813,
      nodeModelCount: 6,
      edgeModelCount: 5,
      nodeCounts: { Ticket: 3000, Person: 1500, Team: 26, Release: 0, Archive: 0, Note: 0 },
      edgeCounts: { ASSIGNED_TO: 5000, MEMBER_OF: 2800, BLOCKS: 13, SHIPS_IN: 0, MANAGES: 0 }
    },
    nodeModels: ["Ticket", "Person", "Team", "Release", "Archive", "Note"],
    edgeModels: ["ASSIGNED_TO", "MEMBER_OF", "BLOCKS", "SHIPS_IN", "MANAGES"],
    schemaNodeModels: [
      { name: "Ticket", idField: "ticketId", fields: [
        { name: "title", valueType: "string", required: true },
        { name: "status", valueType: "string", required: false },
        { name: "ticketId", valueType: "integer", required: true },
        { name: "estimate", valueType: "integer", required: false },
        { name: "kind", valueType: "string", required: true }
      ] },
      { name: "Person", idField: "personId", fields: [{ name: "name", valueType: "string", required: true }] },
      { name: "Team", idField: "teamId", fields: [{ name: "name", valueType: "string", required: true }] },
      { name: "Release", idField: "releaseId", fields: [] },
      { name: "Archive", idField: "archiveId", fields: [] },
      { name: "Note", idField: "noteId", fields: [{ name: "text", valueType: "string", required: false }] }
    ],
    schemaEdgeModels: [
      { name: "ASSIGNED_TO", fromModel: "Ticket", toModel: "Person", idField: "id", fields: [] },
      { name: "MEMBER_OF", fromModel: "Person", toModel: "Team", idField: "id", fields: [] },
      { name: "BLOCKS", fromModel: "Ticket", toModel: "Ticket", idField: "id", fields: [] },
      { name: "SHIPS_IN", fromModel: "Ticket", toModel: "Release", idField: "id", fields: [] },
      { name: "MANAGES", fromModel: "Person", toModel: "Team", idField: "id", fields: [] }
    ],
    schemaEdges: [
      { model: "ASSIGNED_TO", fromModel: "Ticket", toModel: "Person" },
      { model: "MEMBER_OF", fromModel: "Person", toModel: "Team" },
      { model: "BLOCKS", fromModel: "Ticket", toModel: "Ticket" },
      { model: "SHIPS_IN", fromModel: "Ticket", toModel: "Release" },
      { model: "MANAGES", fromModel: "Person", toModel: "Team" }
    ]
  };
}

/** The same facts with every list reversed and every object's keys inserted in reverse. */
function reordered(input: FlightDeckWorkspaceOverview): FlightDeckWorkspaceOverview {
  const reverseKeys = <T,>(record: Record<string, T>) => Object.fromEntries(Object.entries(record).reverse());
  return {
    schemaEdges: [...input.schemaEdges].reverse(),
    schemaEdgeModels: [...input.schemaEdgeModels].reverse().map((model) => ({ ...model, fields: [...model.fields].reverse() })),
    schemaNodeModels: [...input.schemaNodeModels].reverse().map((model) => ({ ...model, fields: [...model.fields].reverse() })),
    edgeModels: [...input.edgeModels].reverse(),
    nodeModels: [...input.nodeModels].reverse(),
    fullWorkspace: {
      edgeCounts: reverseKeys(input.fullWorkspace.edgeCounts),
      nodeCounts: reverseKeys(input.fullWorkspace.nodeCounts),
      edgeModelCount: input.fullWorkspace.edgeModelCount,
      nodeModelCount: input.fullWorkspace.nodeModelCount,
      edgeCount: input.fullWorkspace.edgeCount,
      nodeCount: input.fullWorkspace.nodeCount
    },
    source: input.source,
    backend: input.backend,
    workspace: input.workspace
  };
}

/** A seeded shuffle, so each run tries the same orders. */
function shuffled(input: FlightDeckWorkspaceOverview, seed: number): FlightDeckWorkspaceOverview {
  let state = seed;
  const random = () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 0x100000000;
  };
  const shuffle = <T,>(items: T[]) => {
    const copy = [...items];
    for (let index = copy.length - 1; index > 0; index -= 1) {
      const other = Math.floor(random() * (index + 1));
      [copy[index], copy[other]] = [copy[other], copy[index]];
    }
    return copy;
  };
  const shuffleKeys = <T,>(record: Record<string, T>) => Object.fromEntries(shuffle(Object.entries(record)));
  return {
    ...input,
    nodeModels: shuffle(input.nodeModels),
    edgeModels: shuffle(input.edgeModels),
    schemaNodeModels: shuffle(input.schemaNodeModels).map((model) => ({ ...model, fields: shuffle(model.fields) })),
    schemaEdgeModels: shuffle(input.schemaEdgeModels).map((model) => ({ ...model, fields: shuffle(model.fields) })),
    schemaEdges: shuffle(input.schemaEdges),
    fullWorkspace: { ...input.fullWorkspace, nodeCounts: shuffleKeys(input.fullWorkspace.nodeCounts), edgeCounts: shuffleKeys(input.fullWorkspace.edgeCounts) }
  };
}

test("the same schema and counts always give the same summary", () => {
  const first = workspaceSummary(overview(), 300);
  const second = workspaceSummary(overview(), 300);
  assert.deepEqual(second, first);
  assert.equal(summaryText(second), summaryText(first));
  assert.equal(JSON.stringify(second), JSON.stringify(first));
});

test("the summary does not depend on the order the gateway lists anything in", () => {
  const expected = workspaceSummary(overview(), 300);
  const orders = [reordered(overview()), ...[1, 2, 3, 4, 5, 6, 7, 8].map((seed) => shuffled(overview(), seed))];
  for (const input of orders) {
    const summary = workspaceSummary(input, 300);
    // JSON keeps the order of every list and of every key, which deepEqual on its own would not.
    assert.equal(JSON.stringify(summary), JSON.stringify(expected));
    assert.equal(summaryText(summary), summaryText(expected));
  }
  // The generated large workspace too, whose models and links are many.
  const large = overviewFromSnapshot(largeWorkspace(8000));
  assert.equal(summaryText(workspaceSummary(shuffled(large, 9), 300)), summaryText(workspaceSummary(large, 300)));
});

test("the written description says the same facts in a fixed order", () => {
  const summary = workspaceSummary(overview(), 300);
  assert.deepEqual(summary.description, [
    "This workspace holds 4,526 records in 6 models and 7,813 links in 5 link models.",
    "The largest model is Ticket with 3,000 records, 66.3% of all records.",
    "Three models are empty: Archive, Note and Release.",
    "The most used link model is ASSIGNED_TO, from Ticket to Person, with 5,000 links.",
    "Two link models have no links: MANAGES and SHIPS_IN.",
    "Two models have no link model to or from them: Archive and Note."
  ]);
});

test("models are ordered by records then name, links by count then link model, and fields id first", () => {
  const summary = workspaceSummary(overview(), 300);
  assert.deepEqual(summary.models.map((model) => [model.name, model.records, model.empty]), [
    ["Ticket", 3000, false], ["Person", 1500, false], ["Team", 26, false], ["Archive", 0, true], ["Note", 0, true], ["Release", 0, true]
  ]);
  assert.deepEqual(summary.links.map((link) => [link.from, link.to, link.linkModel, link.links, link.self]), [
    ["Ticket", "Person", "ASSIGNED_TO", 5000, false],
    ["Person", "Team", "MEMBER_OF", 2800, false],
    ["Ticket", "Ticket", "BLOCKS", 13, true],
    ["Person", "Team", "MANAGES", 0, false],
    ["Ticket", "Release", "SHIPS_IN", 0, false]
  ]);
  const ticket = summary.models[0];
  // The id field, then the required fields by name, then the optional ones by name.
  assert.equal(fieldsLine(ticket.fields), "ticketId (id), kind: string, title: string, estimate?: integer, status?: string");
  assert.equal(ticket.idField, "ticketId");
  assert.deepEqual([ticket.linkModelsOut, ticket.linkModelsIn], [3, 1]);
  // An id field the schema does not list among the fields is still shown.
  assert.equal(fieldsLine(summary.models[1].fields), "personId (id), name: string");
  assert.deepEqual(summary.totals, { records: 4526, links: 7813, models: 6, linkModels: 5 });
});

test("every figure comes from the counts and the schema", () => {
  const input = overview();
  const summary = workspaceSummary(input, 300);
  for (const model of summary.models) assert.equal(model.records, input.fullWorkspace.nodeCounts[model.name]);
  for (const link of summary.links) {
    assert.equal(link.links, input.fullWorkspace.edgeCounts[link.linkModel]);
    const schema = input.schemaEdgeModels.find((model) => model.name === link.linkModel);
    assert.deepEqual([link.from, link.to], [schema?.fromModel, schema?.toModel]);
  }
  assert.equal(summary.models.reduce((total, model) => total + model.records, 0), summary.totals.records);
});

test("ties, single models and empty workspaces are worded for what they are", () => {
  const tie = overview();
  tie.fullWorkspace.nodeCounts.Person = 3000;
  tie.fullWorkspace.edgeCounts.MEMBER_OF = 5000;
  const tied = workspaceSummary(tie, 300).description;
  assert.equal(tied[1], "The largest models are Person and Ticket with 3,000 records each.");
  assert.equal(tied[3], "The most used link models are ASSIGNED_TO and MEMBER_OF with 5,000 links each.");

  const empty = overview();
  empty.fullWorkspace = { ...empty.fullWorkspace, nodeCount: 0, edgeCount: 0, nodeCounts: {}, edgeCounts: {} };
  assert.deepEqual(workspaceSummary(empty, 300).description, [
    "This workspace holds 0 records in 6 models and 0 links in 5 link models.",
    "All 6 models are empty.",
    "None of the 5 link models has any links.",
    "Two models have no link model to or from them: Archive and Note."
  ]);

  const one: FlightDeckWorkspaceOverview = {
    workspace: "one", backend: "in-memory", source: "service",
    fullWorkspace: { nodeCount: 1, edgeCount: 0, nodeModelCount: 1, edgeModelCount: 0, nodeCounts: { Thing: 1 }, edgeCounts: {} },
    nodeModels: ["Thing"], edgeModels: [], schemaNodeModels: [{ name: "Thing", idField: "thingId", fields: [] }], schemaEdgeModels: [], schemaEdges: []
  };
  assert.deepEqual(workspaceSummary(one, 300).description, [
    "This workspace holds 1 record in 1 model and 0 links in 0 link models.",
    "The largest model is Thing with 1 record, 100.0% of all records.",
    "No model is empty."
  ]);

  const nothing: FlightDeckWorkspaceOverview = { ...one, fullWorkspace: { nodeCount: 0, edgeCount: 0, nodeModelCount: 0, edgeModelCount: 0, nodeCounts: {}, edgeCounts: {} }, nodeModels: [], schemaNodeModels: [] };
  assert.deepEqual(workspaceSummary(nothing, 300).description, ["This workspace holds 0 records in 0 models and 0 links in 0 link models."]);
});

test("a long list of names in a sentence is cut at the cap and says how many more", () => {
  const many = overview();
  const names = Array.from({ length: SENTENCE_NAME_CAP + 5 }, (_, index) => `Empty${String(index).padStart(2, "0")}`);
  many.nodeModels = ["Ticket", ...names];
  many.schemaNodeModels = [many.schemaNodeModels[0], ...names.map((name) => ({ name, idField: "id", fields: [] }))];
  many.fullWorkspace.nodeCounts = { Ticket: 10 };
  const sentence = workspaceSummary(many, 300).description[2];
  assert.equal(sentence, "Eleven models are empty: Empty00, Empty01, Empty02, Empty03, Empty04, Empty05 and 5 more.");
});

test("shares are written to one decimal place", () => {
  assert.equal(formatShare(0), "0%");
  assert.equal(formatShare(0.00001), "<0.1%");
  assert.equal(formatShare(0.0574), "5.7%");
  assert.equal(formatShare(1 / 3), "33.3%");
  assert.equal(formatShare(1), "100.0%");
});

test("the budget note holds what Data would load against the drawing budgets", () => {
  // Under both budgets: everything is loaded.
  const small = workspaceSummary(overviewFromSnapshot(fixtureSnapshot), 300);
  assert.equal(small.budget.dataRecords, fixtureSnapshot.nodes.length);
  assert.deepEqual([small.budget.over2d, small.budget.over3d, small.budget.boundedModels], [false, false, 0]);
  assert.equal(small.budgetNote, "Data loads all 40 records, within the drawing budget of 5,000 records in 2D and 1,500 in 3D.");

  // The limit bounds what is loaded: each model gives the smaller of its count and the limit.
  const bounded = workspaceSummary(overview(), 300);
  assert.equal(bounded.budget.dataRecords, 300 + 300 + 26);
  assert.equal(bounded.budget.boundedModels, 2);
  assert.equal(bounded.budgetNote, "Data loads up to 300 records of each model, 626 records of the 4,526 here, within the drawing budget of 5,000 records in 2D and 1,500 in 3D.");

  // Over the 3D budget only.
  const over3d = workspaceSummary(overview(), 1500);
  assert.equal(over3d.budget.dataRecords, 1500 + 1500 + 26);
  assert.deepEqual([over3d.budget.over2d, over3d.budget.over3d], [false, true]);
  assert.match(over3d.budgetNote, /within the 2D drawing budget of 5,000 records and over the 3D budget of 1,500, so the 3D view will ask/);

  // Over both.
  const records = DRAWING_BUDGET_2D + 3000;
  const large = workspaceSummary(overviewFromSnapshot(largeWorkspace(records)), 25000);
  assert.equal(large.budget.dataRecords, records);
  assert.deepEqual([large.budget.over2d, large.budget.over3d, large.budget.budget2d, large.budget.budget3d], [true, true, DRAWING_BUDGET_2D, DRAWING_BUDGET_3D]);
  assert.equal(large.budgetNote, "Data loads all 8,000 records. That is over the drawing budget of 5,000 records in 2D and 1,500 in 3D, so Data will show what it loaded and ask before it draws anything. Focusing on one record draws that record and what is linked to it, and loads nothing else.");
});

test("the fixture's overview comes from its totals, and carries no records", async () => {
  const settings = createFlightDeckGraphStore().getState().settings;
  const read = await fetchWorkspaceOverview({ ...settings, useFixtureData: true, workspace: "renamed-memory" });
  assert.equal(read.workspace, "renamed-memory");
  assert.equal(read.source, "fixture");
  assert.deepEqual(read.fullWorkspace, fixtureSnapshot.summary?.fullWorkspace);
  assert.equal("nodes" in read, false);
  assert.equal("edges" in read, false);
  const asSchema = schemaOnlySnapshot(read);
  assert.deepEqual([asSchema.nodes, asSchema.edges], [[], []]);
  assert.deepEqual(asSchema.nodeModels, fixtureSnapshot.nodeModels);
  assert.deepEqual(asSchema.schemaEdges, fixtureSnapshot.schemaEdges);
});

// The store: connecting loads the overview and opens the Summary page; records come later.

test("connecting opens the Summary page with the overview and no records", () => {
  const store = createFlightDeckGraphStore();
  assert.equal(store.getState().activeWorkspacePanel, "summary");
  store.selectWorkspacePanel("audit");
  store.beginSnapshotLoad(false);
  store.loadOverview(overview());
  const state = store.getState();
  assert.equal(state.connectionStatus, "connected");
  assert.equal(state.activeWorkspacePanel, "summary");
  assert.equal(state.snapshot, null);
  assert.equal(state.recordsStatus, "none");
  assert.equal(state.status, "service summary:");
  assert.equal(state.statusDetail, "4,526 records / 7,813 links / 6 models");
  // The schema is there for the Schema view, with no records in it.
  assert.deepEqual(state.schemaSnapshot?.nodeModels, overview().nodeModels);
  assert.deepEqual(state.schemaSnapshot?.nodes, []);
});

test("the Schema view selects and focuses models before any records are loaded", () => {
  const store = createFlightDeckGraphStore();
  store.loadOverview(overview());
  store.selectWorkspacePanel("query");
  store.setGraphView("schema");
  store.selectGraphItem({ kind: "node", id: "schema-node:Ticket" });
  assert.equal(store.getState().selectedItem?.model, "Ticket");
  store.openSchemaFocus({ model: "Ticket", id: "schema-node:Ticket", depth: 1, incoming: true });
  assert.equal(store.getState().schemaFocus?.request.model, "Ticket");
  assert.equal(store.getState().snapshot, null);
});

test("records load after the overview, and a new connection drops them", () => {
  const store = createFlightDeckGraphStore();
  store.loadOverview(overviewFromSnapshot(fixtureSnapshot));
  store.beginRecordsLoad();
  assert.equal(store.getState().recordsStatus, "loading");
  store.failRecordsLoad("snapshot request failed: HTTP 503");
  assert.deepEqual([store.getState().recordsStatus, store.getState().recordsError, store.getState().connectionStatus], ["failed", "snapshot request failed: HTTP 503", "connected"]);
  store.beginRecordsLoad();
  store.loadSnapshot(fixtureSnapshot);
  assert.deepEqual([store.getState().recordsStatus, store.getState().recordsError], ["ready", ""]);
  assert.equal(store.getState().status, "fixture snapshot:");
  assert.equal(store.getState().schemaSnapshot, store.getState().snapshot);
  // A refreshed overview keeps the records and the snapshot's status line.
  store.refreshOverview(overviewFromSnapshot(fixtureSnapshot));
  assert.equal(store.getState().status, "fixture snapshot:");
  assert.notEqual(store.getState().snapshot, null);

  store.loadOverview(overview());
  assert.deepEqual([store.getState().snapshot, store.getState().recordsStatus, store.getState().activeWorkspacePanel], [null, "none", "summary"]);
  store.disconnect();
  assert.deepEqual([store.getState().overview, store.getState().schemaSnapshot, store.getState().connectionStatus], [null, null, "idle"]);
});
