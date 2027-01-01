import assert from "node:assert/strict";
import test from "node:test";

import { fixtureSnapshot } from "../src/fixtures";
import { focusTargets } from "../src/focusEntry";
import { buildFocusTree, FOCUS_NO_STATUS_COLOR, layoutFocusTree, type FocusBranch, type FocusTreeNode } from "../src/focusTree";
import { createFlightDeckGraphStore, schemaFocusIsShown } from "../src/graphStore";
import { modelOfSchemaNode, SCHEMA_FOCUS_LABELS, schemaFocusResponse, schemaGraph, schemaNodeId } from "../src/schemaFocus";
import type { FlightDeckSnapshot, FocusRequest, SelectedGraphItem } from "../src/types";

// A schema with nothing in common with the fixture's: a chain, a cycle (Author and Book point
// at each other), a model that links to itself, one relationship model with two legal
// directions, and a direction that names a model the schema does not define.
const LIBRARY: FlightDeckSnapshot = {
  workspace: "library",
  nodeModels: ["Author", "Book", "Chapter", "Shelf", "Review"],
  edgeModels: ["WROTE", "CREDITS", "HAS_CHAPTER", "FOLLOWS", "HOLDS", "ABOUT"],
  schemaNodeModels: [
    { name: "Author", idField: "authorId", fields: [{ name: "name", valueType: "string", required: true }, { name: "born", valueType: "date", required: false }] },
    { name: "Book", idField: "bookId", fields: [{ name: "title", valueType: "string", required: true }] },
    { name: "Chapter", idField: "chapterId", fields: [] },
    { name: "Shelf", idField: "shelfId", fields: [] },
    { name: "Review", idField: "reviewId", fields: [] }
  ],
  schemaEdges: [
    { model: "WROTE", fromModel: "Author", toModel: "Book" },
    { model: "CREDITS", fromModel: "Book", toModel: "Author" },
    { model: "HAS_CHAPTER", fromModel: "Book", toModel: "Chapter" },
    { model: "FOLLOWS", fromModel: "Chapter", toModel: "Chapter" },
    { model: "HOLDS", fromModel: "Shelf", toModel: "Book" },
    { model: "ABOUT", fromModel: "Review", toModel: "Book" },
    { model: "ABOUT", fromModel: "Review", toModel: "Author" },
    { model: "CITES", fromModel: "Review", toModel: "Journal" }
  ],
  // Records are never read by a schema focus.
  nodes: [{ id: "1", model: "Book", label: "Book: One", props: { status: "done" } }],
  edges: [],
  modelLimit: 50,
  omittedEdges: 0,
  source: "fixture"
};

const request = (model: string, depth = 1, incoming = true): FocusRequest => ({ model, id: schemaNodeId(model), depth, incoming });
const treeOf = (snapshot: FlightDeckSnapshot, focus: FocusRequest) => buildFocusTree(schemaFocusResponse(snapshot, focus)!, undefined, { selfLinks: true })!;
const branchNames = (node: FocusTreeNode) => node.branches.map((branch) => `${branch.direction}:${branch.edgeModel}`);
const childModels = (branch: FocusBranch) => branch.children.map((child) => child.node.model);
const branchOf = (node: FocusTreeNode, name: string) => node.branches.find((branch) => `${branch.direction}:${branch.edgeModel}` === name)!;

test("the schema is presented as a graph of models and legal directions, with the Schema view's ids", () => {
  const graph = schemaGraph(LIBRARY);
  assert.deepEqual(graph.nodes.map((node) => node.id), ["Author", "Book", "Chapter", "Shelf", "Review"].map(schemaNodeId));
  assert.deepEqual(graph.nodes.map((node) => [node.model, node.label]), ["Author", "Book", "Chapter", "Shelf", "Review"].map((name) => [name, name]));
  assert.deepEqual(graph.nodes[0].props, { idField: "authorId", fields: ["name: string", "born?: date"] });
  // No record is carried over, and no model has a status.
  assert.equal(graph.nodes.some((node) => node.id === "1" || "status" in node.props), false);
  // Edge ids number the legal directions as the Schema view does; the direction to a model
  // the schema does not define is left out and counted.
  assert.deepEqual(graph.edges.map((edge) => edge.id), [
    "schema-edge:WROTE:0", "schema-edge:CREDITS:1", "schema-edge:HAS_CHAPTER:2", "schema-edge:FOLLOWS:3",
    "schema-edge:HOLDS:4", "schema-edge:ABOUT:5", "schema-edge:ABOUT:6"
  ]);
  assert.deepEqual(graph.edges[5], { id: "schema-edge:ABOUT:5", model: "ABOUT", from: schemaNodeId("Review"), to: schemaNodeId("Book"), props: {} });
  assert.equal(graph.omittedEdges, 1);
  assert.equal(modelOfSchemaNode(schemaNodeId("Book")), "Book");
  assert.equal(modelOfSchemaNode("42"), null);
});

test("a snapshot without field definitions still gives a schema graph", () => {
  const { schemaNodeModels: _models, schemaEdges, ...rest } = LIBRARY;
  const bare: FlightDeckSnapshot = {
    ...rest,
    schemaEdgeModels: schemaEdges!.slice(0, 2).map((edge) => ({ name: edge.model, fromModel: edge.fromModel, toModel: edge.toModel, idField: "id", fields: [] }))
  };
  const graph = schemaGraph(bare);
  assert.deepEqual(graph.nodes.map((node) => node.model), LIBRARY.nodeModels);
  assert.deepEqual(graph.edges.map((edge) => [edge.model, edge.from, edge.to]), [
    ["WROTE", schemaNodeId("Author"), schemaNodeId("Book")],
    ["CREDITS", schemaNodeId("Book"), schemaNodeId("Author")]
  ]);
  assert.deepEqual(schemaGraph({ ...rest }).edges, []);
});

test("one link out: a branch per relationship model and direction, the models at the other end under it", () => {
  const response = schemaFocusResponse(LIBRARY, request("Book"))!;
  assert.deepEqual(response.root, { id: schemaNodeId("Book"), model: "Book" });
  assert.equal(response.truncated, false);
  const tree = treeOf(LIBRARY, request("Book"));
  assert.deepEqual(branchNames(tree.root), ["out:CREDITS", "out:HAS_CHAPTER", "in:ABOUT", "in:HOLDS", "in:WROTE"]);
  assert.deepEqual(tree.root.branches.map(childModels), [["Author"], ["Chapter"], ["Review"], ["Shelf"], ["Author"]]);
  // Author is reached twice, out along CREDITS and in along WROTE: the second is a repeat.
  assert.equal(branchOf(tree.root, "out:CREDITS").children[0].repeat, false);
  assert.equal(branchOf(tree.root, "in:WROTE").children[0].repeat, true);
  assert.equal(tree.recordCount, 5);
  assert.equal(tree.repeatCount, 1);

  // Links out only: the models that point at Book go.
  const out = treeOf(LIBRARY, request("Book", 1, false));
  assert.deepEqual(branchNames(out.root), ["out:CREDITS", "out:HAS_CHAPTER"]);
  assert.equal(out.recordCount, 3);
});

test("a relationship model with two legal directions shows both models under one branch", () => {
  const tree = treeOf(LIBRARY, request("Review", 1, false));
  assert.deepEqual(branchNames(tree.root), ["out:ABOUT"]);
  assert.deepEqual(childModels(tree.root.branches[0]), ["Author", "Book"]);
  // CITES leads to a model the schema does not define, so it has no branch.
  assert.equal(tree.recordCount, 3);
});

test("a model that links to itself is shown under itself once, as a repeat", () => {
  const tree = treeOf(LIBRARY, request("Chapter"));
  assert.deepEqual(branchNames(tree.root), ["out:FOLLOWS", "in:HAS_CHAPTER"]);
  const self = branchOf(tree.root, "out:FOLLOWS").children;
  assert.deepEqual(self.map((child) => [child.node.model, child.repeat, child.walked]), [["Chapter", true, false]]);
  assert.equal(tree.recordCount, 2);
  // Record trees are unchanged: without the option a link from a node to itself is not drawn.
  const plain = buildFocusTree(schemaFocusResponse(LIBRARY, request("Chapter"))!)!;
  assert.deepEqual(branchNames(plain.root), ["in:HAS_CHAPTER"]);
});

test("more links out walk further through the schema, through a cycle without looping", () => {
  const two = treeOf(LIBRARY, request("Author", 2, false));
  assert.deepEqual(branchNames(two.root), ["out:WROTE"]);
  const book = two.root.branches[0].children[0];
  assert.equal(book.walked, true);
  // Book credits Author, but the walk never goes back along the path that led to it.
  assert.deepEqual(branchNames(book), ["out:HAS_CHAPTER"]);
  assert.equal(book.branches[0].children[0].walked, false);
  assert.equal(two.recordCount, 3);

  const three = treeOf(LIBRARY, request("Author", 3, false));
  const chapter = three.root.branches[0].children[0].branches[0].children[0];
  assert.deepEqual(branchNames(chapter), ["out:FOLLOWS"]);
  assert.equal(chapter.branches[0].children[0].repeat, true);
  assert.equal(schemaFocusResponse(LIBRARY, request("Author", 9, false))!.depth, 3);

  // With links in, the models that point at a walked model are leaves: shown, never walked from.
  const both = treeOf(LIBRARY, request("Author", 2, true));
  assert.deepEqual(branchNames(both.root), ["out:WROTE", "in:ABOUT", "in:CREDITS"]);
  const review = branchOf(both.root, "in:ABOUT").children[0];
  assert.deepEqual([review.node.model, review.walked, review.branches.length], ["Review", false, 0]);
  const walkedBook = branchOf(both.root, "out:WROTE").children[0];
  assert.deepEqual(branchNames(walkedBook), ["out:HAS_CHAPTER", "in:ABOUT", "in:HOLDS"]);
  // Review was drawn under Author already, so under Book it is a repeat.
  assert.equal(branchOf(walkedBook, "in:ABOUT").children[0].repeat, true);
});

test("a model the schema does not have gives no focus", () => {
  assert.equal(schemaFocusResponse(LIBRARY, request("Journal")), null);
  assert.equal(schemaFocusResponse(LIBRARY, request("")), null);
});

test("model boxes carry the model's name and fields, a neutral face and the model's own stripe", () => {
  const tree = treeOf(LIBRARY, request("Book"));
  const layout = layoutFocusTree(tree, (model) => `colour-of-${model}`, SCHEMA_FOCUS_LABELS);
  const root = layout.boxes.find((box) => box.kind === "root")!;
  assert.deepEqual([root.tag, root.title, root.recordId], ["Book", "model · 1 field", schemaNodeId("Book")]);
  const records = layout.boxes.filter((box) => box.kind !== "branch");
  assert.equal(records.every((box) => box.status === null && box.statusText === "" && box.color === FOCUS_NO_STATUS_COLOR), true);
  assert.deepEqual(records.map((box) => box.modelColor), records.map((box) => `colour-of-${box.model}`));
  const author = layout.boxes.find((box) => box.kind === "record" && box.model === "Author" && !box.repeat)!;
  assert.deepEqual([author.tag, author.title], ["Author", "model · 2 fields"]);
  assert.equal(layout.boxes.find((box) => box.kind === "record" && box.model === "Chapter")!.title, "model");
  const branch = layout.boxes.find((box) => box.kind === "branch" && box.tag === "CREDITS")!;
  assert.deepEqual([branch.title, branch.orderedBy, branch.direction], ["1 model", undefined, "out"]);
  assert.equal(layoutFocusTree(treeOf(LIBRARY, request("Review", 1, false)), undefined, SCHEMA_FOCUS_LABELS).boxes.find((box) => box.kind === "branch")!.title, "2 models");
  // One arrowhead in front of each branch and each record (or row of records), as for records.
  assert.equal(layout.arrows.filter((arrow) => arrow.direction === "in").every((arrow) => arrow.toward === -1), true);
  assert.equal(layout.arrows.filter((arrow) => arrow.direction === "out").every((arrow) => arrow.toward === 1), true);
});

test("the fixture's schema focuses too, on another set of models", () => {
  const first = fixtureSnapshot.schemaEdges![0];
  const tree = treeOf(fixtureSnapshot, request(first.toModel, 3, true));
  assert.equal(tree.root.node.model, first.toModel);
  assert.deepEqual(branchOf(tree.root, `in:${first.model}`).children.map((child) => child.node.model), [first.fromModel]);
  // Three links out reach every model the fixture's schema links together.
  assert.equal(tree.recordCount, fixtureSnapshot.nodeModels.length);
});

test("a selected model offers itself, and a selected relationship model the model at each end", () => {
  const model: SelectedGraphItem = { kind: "node", id: schemaNodeId("Book"), label: "Book", model: "Book", props: { kind: "node_model" } };
  assert.deepEqual(focusTargets(model, null), [{ role: "self", model: "Book", id: schemaNodeId("Book"), label: "Book" }]);
  const direction: SelectedGraphItem = { kind: "edge", id: "schema-edge:WROTE:0", label: "wrote", model: "WROTE", props: { kind: "edge_model", fromModel: "Author", toModel: "Book" } };
  assert.deepEqual(focusTargets(direction, null), [
    { role: "from", model: "Author", id: schemaNodeId("Author"), label: "Author" },
    { role: "to", model: "Book", id: schemaNodeId("Book"), label: "Book" }
  ]);
  const loop: SelectedGraphItem = { kind: "edge", id: "schema-edge:FOLLOWS:3", label: "follows", model: "FOLLOWS", props: { kind: "edge_model", fromModel: "Chapter", toModel: "Chapter" } };
  assert.deepEqual(focusTargets(loop, null), [{ role: "from", model: "Chapter", id: schemaNodeId("Chapter"), label: "Chapter" }]);
});

test("the store keeps one schema focus, with a trail, and gives the selection back", () => {
  const store = createFlightDeckGraphStore();
  store.loadSnapshot(LIBRARY);
  // The Schema view: the store opens on the Summary page.
  store.selectWorkspacePanel("query");
  store.setGraphView("schema");
  store.selectGraphItem({ kind: "edge", id: "schema-edge:WROTE:0" });
  assert.equal(schemaFocusIsShown(store.getState()), false);

  store.openSchemaFocus(request("Author", 2, true));
  let state = store.getState();
  assert.equal(schemaFocusIsShown(state), true);
  assert.deepEqual(state.schemaFocus, { request: request("Author", 2, true), trail: [], returnSelection: { kind: "edge", id: "schema-edge:WROTE:0" } });
  // The focused model is selected, so its definition is in the selection panel.
  assert.deepEqual(state.selection, { kind: "node", id: schemaNodeId("Author") });
  assert.equal(state.selectedItem?.model, "Author");
  assert.deepEqual(state.selectedItem?.props.fields, ["name: string", "born?: date"]);

  // Other bounds for the same model keep the trail and whatever is selected.
  store.selectGraphItem({ kind: "node", id: schemaNodeId("Book") });
  store.openSchemaFocus(request("Author", 1, false));
  state = store.getState();
  assert.deepEqual(state.schemaFocus?.request, request("Author", 1, false));
  assert.deepEqual(state.schemaFocus?.trail, []);
  assert.deepEqual(state.selection, { kind: "node", id: schemaNodeId("Book") });

  // Re-rooting drills down; stepping back to a model on the trail shortens it.
  store.openSchemaFocus(request("Book", 1, false));
  store.openSchemaFocus(request("Chapter", 1, false));
  state = store.getState();
  assert.deepEqual(state.schemaFocus?.trail.map((crumb) => crumb.label), ["Author", "Book"]);
  assert.deepEqual(state.selection, { kind: "node", id: schemaNodeId("Chapter") });
  store.openSchemaFocus(request("Author", 1, false));
  assert.deepEqual(store.getState().schemaFocus?.trail, []);

  // A model the schema does not have is not focused on.
  store.openSchemaFocus(request("Journal"));
  assert.equal(store.getState().schemaFocus?.request.model, "Author");

  // It is the Schema view's own: the Data view does not show it, and a record focus is apart.
  store.setGraphView("data");
  assert.equal(schemaFocusIsShown(store.getState()), false);
  assert.equal(store.getState().focus, null);
  store.setGraphView("schema");
  assert.equal(schemaFocusIsShown(store.getState()), true);

  store.selectGraphItem({ kind: "edge", id: "schema-edge:HOLDS:4" });
  store.clearSchemaFocus();
  state = store.getState();
  assert.equal(state.schemaFocus, null);
  assert.deepEqual(state.selection, { kind: "edge", id: "schema-edge:WROTE:0" });

  store.openSchemaFocus(request("Book"));
  store.disconnect();
  assert.equal(store.getState().schemaFocus, null);
});
