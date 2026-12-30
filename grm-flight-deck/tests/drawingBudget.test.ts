import assert from "node:assert/strict";
import test from "node:test";

import {
  DRAWING_BUDGET_2D,
  DRAWING_BUDGET_3D,
  drawingBudget,
  drawingDecision,
  FOCUS_SUGGESTION_CAP,
  focusRecordId,
  focusSuggestions,
  modelCounts,
  suggestedLimit
} from "../src/drawingBudget";
import {
  createFlightDeckGraphStore,
  DEFAULT_CONNECTION_SETTINGS,
  EMPTY_CONNECTION_SETTINGS,
  LEGACY_CONNECTION_STORAGE_KEY,
  STORE_STORAGE_KEY
} from "../src/graphStore";
import { fixtureSnapshot } from "../src/fixtures";
import { boundedModelCounts, boundedSnapshot, largeModelCounts, largeWorkspace } from "./largeFixture";

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); },
    values
  };
}

// The decision: counts in, decision out.

test("a snapshot at or under the budget is drawn, in either dimension", () => {
  for (const dimension of ["2d", "3d"] as const) {
    const budget = drawingBudget(dimension);
    for (const records of [0, 1, budget - 1, budget]) {
      assert.deepEqual(drawingDecision({ records, dimension, drawAnyway: false }), { draw: true, overBudget: false, budget });
    }
  }
});

test("a snapshot over the budget is not drawn until drawing anyway is asked for", () => {
  for (const dimension of ["2d", "3d"] as const) {
    const budget = drawingBudget(dimension);
    for (const records of [budget + 1, budget * 3, 25000 * 40]) {
      assert.deepEqual(drawingDecision({ records, dimension, drawAnyway: false }), { draw: false, overBudget: true, budget });
      assert.deepEqual(drawingDecision({ records, dimension, drawAnyway: true }), { draw: true, overBudget: true, budget });
    }
  }
});

test("drawing anyway changes nothing under the budget", () => {
  assert.deepEqual(
    drawingDecision({ records: 10, dimension: "2d", drawAnyway: true }),
    drawingDecision({ records: 10, dimension: "2d", drawAnyway: false })
  );
});

test("each dimension is held against its own budget", () => {
  assert.equal(drawingBudget("2d"), DRAWING_BUDGET_2D);
  assert.equal(drawingBudget("3d"), DRAWING_BUDGET_3D);
  assert.ok(DRAWING_BUDGET_2D > 0 && DRAWING_BUDGET_3D > 0);
});

test("the built-in fixture is far under both budgets, so it draws as it always has", () => {
  for (const dimension of ["2d", "3d"] as const) {
    assert.equal(drawingDecision({ records: fixtureSnapshot.nodes.length, dimension, drawAnyway: false }).draw, true);
  }
});

// The counts shown.

test("model counts are the largest first, then by name, and add up", () => {
  const nodes = [
    ...Array.from({ length: 3 }, () => ({ model: "Moon" })),
    ...Array.from({ length: 5 }, () => ({ model: "Planet" })),
    ...Array.from({ length: 3 }, () => ({ model: "Comet" }))
  ];
  assert.deepEqual(modelCounts(nodes), [
    { model: "Planet", count: 5 },
    { model: "Comet", count: 3 },
    { model: "Moon", count: 3 }
  ]);
  assert.deepEqual(modelCounts([]), []);
});

test("the generated workspace's counts are what the gateway stand-in loads", () => {
  const full = largeWorkspace(5000);
  assert.equal(full.nodes.length, 5000);
  assert.deepEqual(Object.fromEntries(modelCounts(full.nodes).map((entry) => [entry.model, entry.count])), largeModelCounts(5000));
  const bounded = boundedSnapshot(full, 300);
  assert.deepEqual(Object.fromEntries(modelCounts(bounded.nodes).map((entry) => [entry.model, entry.count])), boundedModelCounts(5000, 300));
  const ids = new Set(bounded.nodes.map((node) => node.id));
  assert.ok(bounded.edges.every((edge) => ids.has(edge.from) && ids.has(edge.to)));
  assert.equal(bounded.omittedEdges, full.edges.length - bounded.edges.length);
});

// The limit offered.

test("the suggested limit is the largest that would have loaded no more than the budget", () => {
  const counts = [{ model: "A", count: 1500 }, { model: "B", count: 1100 }, { model: "C", count: 100 }];
  const loaded = (limit: number) => counts.reduce((total, entry) => total + Math.min(entry.count, limit), 0);
  for (const budget of [150, 600, 1000, 2000, 2699]) {
    const limit = suggestedLimit(counts, budget, 5000);
    assert.ok(loaded(limit) <= budget, `limit ${limit} fits ${budget}`);
    assert.ok(loaded(limit + 1) > budget, `limit ${limit + 1} does not fit ${budget}`);
  }
  assert.equal(suggestedLimit(counts, 1000, 5000), 450);
});

test("the suggested limit is below the limit in use, and never under 1", () => {
  // Forty models of two records each cannot fit a budget of ten at any limit.
  const many = Array.from({ length: 40 }, (_, index) => ({ model: `M${index}`, count: 2 }));
  assert.equal(suggestedLimit(many, 10, 2), 1);
  assert.equal(suggestedLimit([{ model: "A", count: 900 }, { model: "B", count: 900 }], 1500, 900), 750);
  assert.equal(suggestedLimit([], 1500, 300), 1);
});

// The focus picker.

const RECORDS = [
  { id: "10", model: "Planet", label: "Tellus" },
  { id: "11", model: "Planet", label: "Mars" },
  { id: "110", model: "Planet", label: "Venus" },
  { id: "20", model: "Moon", label: "Luna" },
  { id: "21", model: "Moon", label: "Marsh moon" }
];

test("focus suggestions are the loaded records of the model that match what was typed", () => {
  assert.deepEqual(focusSuggestions(RECORDS, "Planet", "").map((record) => record.id), ["10", "11", "110"]);
  assert.deepEqual(focusSuggestions(RECORDS, "Planet", "11").map((record) => record.id), ["11", "110"]);
  assert.deepEqual(focusSuggestions(RECORDS, "Planet", " mar ").map((record) => record.id), ["11"]);
  assert.deepEqual(focusSuggestions(RECORDS, "Moon", "mar").map((record) => record.id), ["21"]);
  assert.deepEqual(focusSuggestions(RECORDS, "Comet", ""), []);
});

test("focus suggestions stop at the cap", () => {
  const full = largeWorkspace(5000);
  assert.equal(focusSuggestions(full.nodes, "Ticket", "").length, FOCUS_SUGGESTION_CAP);
  assert.equal(focusSuggestions(full.nodes, "Ticket", "", 7).length, 7);
});

test("what was typed resolves to a loaded id, a loaded name, or itself", () => {
  assert.equal(focusRecordId(RECORDS, "Planet", " 11 "), "11");
  assert.equal(focusRecordId(RECORDS, "Planet", "mars"), "11");
  // A name is looked up in the chosen model only.
  assert.equal(focusRecordId(RECORDS, "Moon", "Mars"), "Mars");
  // An id that was not loaded is passed on: the focus view fetches by id.
  assert.equal(focusRecordId(RECORDS, "Planet", "999"), "999");
  assert.equal(focusRecordId(RECORDS, "Planet", "   "), null);
});

// The default limit, and the stored limits it must leave alone.

test("a profile with no limit of its own starts at the lower default", () => {
  assert.equal(DEFAULT_CONNECTION_SETTINGS.limit, 300);
  assert.equal(EMPTY_CONNECTION_SETTINGS.limit, 300);
  const store = createFlightDeckGraphStore(memoryStorage());
  assert.equal(store.getState().settings.limit, 300);
  store.createProfile();
  assert.equal(store.getState().settings.limit, 300);
});

test("a stored profile keeps its own limit, whatever the default", () => {
  const stored = {
    version: 1,
    selectedProfileId: "big",
    profiles: [
      { id: "big", name: "Big", settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace: "one", limit: 5000, useFixtureData: false } },
      { id: "small", name: "Small", settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace: "two", limit: 150, useFixtureData: false } },
      { id: "huge", name: "Huge", settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace: "three", limit: 25000, useFixtureData: false } }
    ]
  };
  const storage = memoryStorage({ [STORE_STORAGE_KEY]: JSON.stringify(stored) });
  const store = createFlightDeckGraphStore(storage);
  assert.equal(store.getState().settings.limit, 5000);
  // Reading the store writes nothing.
  assert.equal(storage.values.get(STORE_STORAGE_KEY), JSON.stringify(stored));

  // Anything that makes the store write keeps every stored limit as it was.
  store.selectProfile("small");
  assert.equal(store.getState().settings.limit, 150);
  store.selectProfile("huge");
  assert.equal(store.getState().settings.limit, 25000);
  store.createProfile();
  const written = JSON.parse(storage.values.get(STORE_STORAGE_KEY) ?? "{}") as typeof stored;
  assert.deepEqual(written.profiles.map((profile) => profile.settings.limit), [5000, 150, 25000, 300]);
});

test("a limit changed for one connection is not written to the stored profile until it is saved", () => {
  const stored = {
    version: 1,
    selectedProfileId: "big",
    profiles: [{ id: "big", name: "Big", settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace: "one", limit: 5000, useFixtureData: false } }]
  };
  const storage = memoryStorage({ [STORE_STORAGE_KEY]: JSON.stringify(stored) });
  const store = createFlightDeckGraphStore(storage);
  const storedLimit = () => (JSON.parse(storage.values.get(STORE_STORAGE_KEY) ?? "{}") as typeof stored).profiles[0].settings.limit;

  store.updateSettings({ limit: 200 });
  assert.equal(store.getState().settings.limit, 200);
  assert.equal(storedLimit(), 5000);
  // A new page starts from the stored profile again.
  assert.equal(createFlightDeckGraphStore(storage).getState().settings.limit, 5000);

  store.saveCurrentProfile();
  assert.equal(storedLimit(), 200);
});

test("a stored profile whose limit is missing takes the default, and a legacy stored limit is kept", () => {
  const stored = {
    version: 1,
    selectedProfileId: "bare",
    profiles: [{ id: "bare", name: "Bare", settings: { serviceBaseUrl: "", mode: "local-anonymous-dev", workspace: "one", useFixtureData: false } }]
  };
  assert.equal(createFlightDeckGraphStore(memoryStorage({ [STORE_STORAGE_KEY]: JSON.stringify(stored) })).getState().settings.limit, 300);

  const legacy = memoryStorage({ [LEGACY_CONNECTION_STORAGE_KEY]: JSON.stringify({ workspace: "old", limit: 5000, useFixtureData: false }) });
  assert.equal(createFlightDeckGraphStore(legacy).getState().settings.limit, 5000);
  const legacyWithout = memoryStorage({ [LEGACY_CONNECTION_STORAGE_KEY]: JSON.stringify({ workspace: "old", useFixtureData: false }) });
  assert.equal(createFlightDeckGraphStore(legacyWithout).getState().settings.limit, 300);
});
