import assert from "node:assert/strict";
import test from "node:test";

import {
  DEFAULT_FOCUS_BOUNDS,
  directionLabel,
  FOCUS_BOUNDS_STORAGE_KEY,
  focusTargets,
  readFocusBounds,
  sanitizeFocusBounds,
  writeFocusBounds
} from "../src/focusEntry";
import { FOCUS_MAX_DEPTH } from "../src/focusTree";
import { createFlightDeckGraphStore, focusIsShown } from "../src/graphStore";
import type { FlightDeckEdge, FlightDeckNode, SelectedGraphItem } from "../src/types";

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => { values.set(key, value); },
    values
  };
}

// Two unrelated pairs of models, so nothing here can depend on what a model is called.
const NODES: FlightDeckNode[] = [
  { id: "1", model: "Planet", label: "Planet: Tellus", props: {} },
  { id: "2", model: "Moon", label: "Moon: Luna", props: {} },
  { id: "7", model: "Recipe", label: "Recipe: Flatbread", props: {} },
  { id: "8", model: "Ingredient", label: "Ingredient: Flour", props: {} }
];
const EDGES: FlightDeckEdge[] = [
  { id: "orbit:1", model: "HAS_MOON", from: "1", to: "2", props: {} },
  { id: "uses:1", model: "USES", from: "7", to: "8", props: {} },
  { id: "self:1", model: "VARIANT_OF", from: "7", to: "7", props: {} },
  { id: "dangling:1", model: "USES", from: "7", to: "99", props: {} }
];
const GRAPH = { nodes: NODES, edges: EDGES };
const selectedNode = (node: FlightDeckNode): SelectedGraphItem => ({ kind: "node", ...node });
const selectedEdge = (edge: FlightDeckEdge): SelectedGraphItem => ({ kind: "edge", id: edge.id, label: edge.model, model: edge.model, props: {} });

test("the bounds last used are read back, and default to two links out and in", () => {
  assert.deepEqual(readFocusBounds(memoryStorage()), DEFAULT_FOCUS_BOUNDS);
  assert.deepEqual(DEFAULT_FOCUS_BOUNDS, { depth: 2, incoming: true });

  const storage = memoryStorage();
  writeFocusBounds(storage, { depth: 3, incoming: false });
  assert.deepEqual(JSON.parse(storage.values.get(FOCUS_BOUNDS_STORAGE_KEY)!), { depth: 3, incoming: false });
  assert.deepEqual(readFocusBounds(storage), { depth: 3, incoming: false });
});

test("stored bounds that make no sense fall back, field by field", () => {
  assert.deepEqual(readFocusBounds(memoryStorage({ [FOCUS_BOUNDS_STORAGE_KEY]: "not json" })), DEFAULT_FOCUS_BOUNDS);
  assert.deepEqual(readFocusBounds(memoryStorage({ [FOCUS_BOUNDS_STORAGE_KEY]: "[]" })), DEFAULT_FOCUS_BOUNDS);
  assert.deepEqual(sanitizeFocusBounds({ depth: 99, incoming: false }), { depth: FOCUS_MAX_DEPTH, incoming: false });
  assert.deepEqual(sanitizeFocusBounds({ depth: 0, incoming: "yes" }), { depth: 1, incoming: true });
  assert.deepEqual(sanitizeFocusBounds({ depth: "3" }), DEFAULT_FOCUS_BOUNDS);
  assert.deepEqual(sanitizeFocusBounds({ depth: 2.9, incoming: false }), { depth: 2, incoming: false });
  // A whole focus request can be handed over: only its bounds are kept.
  assert.deepEqual(sanitizeFocusBounds({ model: "Planet", id: "1", depth: 1, incoming: false }), { depth: 1, incoming: false });
});

test("storage that cannot be used leaves the defaults, and never throws", () => {
  const broken = {
    getItem: () => { throw new Error("denied"); },
    setItem: () => { throw new Error("denied"); }
  };
  assert.deepEqual(readFocusBounds(broken), DEFAULT_FOCUS_BOUNDS);
  assert.doesNotThrow(() => writeFocusBounds(broken, { depth: 1, incoming: false }));
  assert.deepEqual(readFocusBounds(null), DEFAULT_FOCUS_BOUNDS);
  assert.doesNotThrow(() => writeFocusBounds(undefined, DEFAULT_FOCUS_BOUNDS));
});

test("the direction is worded as the focus view's own switch words it", () => {
  assert.equal(directionLabel(true), "Out + in");
  assert.equal(directionLabel(false), "Out");
});

test("a selected record offers itself, whatever its model", () => {
  assert.deepEqual(focusTargets(selectedNode(NODES[0]), GRAPH), [{ role: "self", model: "Planet", id: "1", label: "Planet: Tellus" }]);
  assert.deepEqual(focusTargets(selectedNode(NODES[2]), GRAPH), [{ role: "self", model: "Recipe", id: "7", label: "Recipe: Flatbread" }]);
  // A record is its own target even when the records on screen are not to hand.
  assert.deepEqual(focusTargets(selectedNode(NODES[0]), null).map((target) => target.id), ["1"]);
  assert.deepEqual(focusTargets(null, GRAPH), []);
});

test("a selected link offers the record at each end, the one it leaves first", () => {
  assert.deepEqual(focusTargets(selectedEdge(EDGES[0]), GRAPH), [
    { role: "from", model: "Planet", id: "1", label: "Planet: Tellus" },
    { role: "to", model: "Moon", id: "2", label: "Moon: Luna" }
  ]);
  assert.deepEqual(focusTargets(selectedEdge(EDGES[1]), GRAPH), [
    { role: "from", model: "Recipe", id: "7", label: "Recipe: Flatbread" },
    { role: "to", model: "Ingredient", id: "8", label: "Ingredient: Flour" }
  ]);
});

test("a link from a record to itself offers it once, and an end that is not loaded is left out", () => {
  assert.deepEqual(focusTargets(selectedEdge(EDGES[2]), GRAPH), [{ role: "from", model: "Recipe", id: "7", label: "Recipe: Flatbread" }]);
  assert.deepEqual(focusTargets(selectedEdge(EDGES[3]), GRAPH), [{ role: "from", model: "Recipe", id: "7", label: "Recipe: Flatbread" }]);
  assert.deepEqual(focusTargets(selectedEdge({ ...EDGES[0], id: "unknown" }), GRAPH), []);
  assert.deepEqual(focusTargets(selectedEdge(EDGES[0]), null), []);
});

test("a focus is shown over the Data view and the Design preview, and not over Schema or Audit", () => {
  const store = createFlightDeckGraphStore();
  assert.equal(focusIsShown(store.getState()), false);
  store.openFocus({ model: "Planet", id: "1", depth: 2, incoming: true });
  // The store opens on the Summary page, which draws no records and so shows no focus.
  assert.equal(focusIsShown(store.getState()), false);
  store.selectWorkspacePanel("query");
  assert.equal(focusIsShown(store.getState()), true);
  store.selectWorkspacePanel("design");
  assert.equal(focusIsShown(store.getState()), true);
  store.selectWorkspacePanel("audit");
  assert.equal(focusIsShown(store.getState()), false);
  store.selectWorkspacePanel("query");
  store.setGraphView("schema");
  assert.equal(focusIsShown(store.getState()), false);
  store.setGraphView("data");
  assert.equal(focusIsShown(store.getState()), true);
});
