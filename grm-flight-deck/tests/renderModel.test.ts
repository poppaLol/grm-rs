import assert from "node:assert/strict";
import test from "node:test";

import { buildVisualContainerMap } from "../src/containerMap";
import { fixtureSnapshot, fixtureVisualProjection } from "../src/fixtures";
import { buildRenderModel, orderedGroups } from "../src/renderModel";
import type { FlightDeckSnapshot, FlightDeckVisualProjection } from "../src/types";

test("data render model keeps every snapshot node and every edge with loaded endpoints", () => {
  const model = buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, null);
  const ids = new Set(fixtureSnapshot.nodes.map((node) => node.id));
  assert.equal(model.view, "data");
  assert.deepEqual(model.nodes.map((node) => node.id), fixtureSnapshot.nodes.map((node) => node.id));
  assert.ok(model.nodes.every((node) => node.kind === "data-node" && node.parentId === undefined));
  const expectedEdges = fixtureSnapshot.edges.filter((edge) => ids.has(edge.from) && ids.has(edge.to));
  assert.deepEqual(model.edges.map((edge) => edge.sourceEntityId), expectedEdges.map((edge) => edge.id));
  assert.ok(model.edges.every((edge) => edge.id === `e${edge.sourceEntityId}`));
});

test("render model does not mutate the snapshot or projection", () => {
  const snapshot = JSON.stringify(fixtureSnapshot);
  const projection = JSON.stringify(fixtureVisualProjection);
  buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, null);
  buildRenderModel(fixtureSnapshot, "schema", fixtureVisualProjection, null);
  assert.equal(JSON.stringify(fixtureSnapshot), snapshot);
  assert.equal(JSON.stringify(fixtureVisualProjection), projection);
});

test("projection hints resolve to glyph, size, border, and stroke values", () => {
  const projection: FlightDeckVisualProjection = {
    ...fixtureVisualProjection,
    nodeModels: fixtureVisualProjection.nodeModels.map((hint) => hint.model === "RoadmapItem"
      ? { ...hint, shape: "hex", detailDensity: "rich", visualRole: "risk" }
      : hint),
    edgeModels: fixtureVisualProjection.edgeModels.map((hint) => hint.model === "HAS_WORK_SLICE"
      ? { ...hint, styleToken: "dependency", directionEmphasis: "strong", labelVisibility: "always" }
      : hint)
  };
  const model = buildRenderModel(fixtureSnapshot, "data", projection, null);
  const roadmap = model.nodes.find((node) => node.model === "RoadmapItem")!;
  assert.equal(roadmap.shape, "hexagon");
  assert.equal(roadmap.width, 24);
  assert.deepEqual(roadmap.border, { color: "#ff6a3d", opacity: 0.88, width: 2.2 });
  const workEdge = model.edges.find((edge) => edge.model === "HAS_WORK_SLICE")!;
  assert.equal(workEdge.lineStyle, "dashed");
  assert.equal(workEdge.color, "#ffd166");
  assert.equal(workEdge.width, 1.7);
  assert.equal(workEdge.opacity, 0.9);
  assert.equal(workEdge.arrowScale, 0.9);
  assert.equal(workEdge.displayLabel, workEdge.label);
});

test("edge labels default to self-loops only", () => {
  const snapshot: FlightDeckSnapshot = {
    ...fixtureSnapshot,
    nodes: [{ id: "a", model: "Item", label: "a", props: {} }, { id: "b", model: "Item", label: "b", props: {} }],
    edges: [
      { id: "1", model: "LINK", from: "a", to: "b", props: {} },
      { id: "2", model: "LINK", from: "a", to: "a", props: {} },
      { id: "3", model: "LINK", from: "a", to: "missing", props: {} }
    ]
  };
  const model = buildRenderModel(snapshot, "data", null, null);
  assert.deepEqual(model.edges.map((edge) => [edge.sourceEntityId, edge.selfLoop, edge.displayLabel]), [
    ["1", false, ""],
    ["2", true, "LINK"]
  ]);
  assert.deepEqual(model.nodes.map((node) => node.shape), ["ellipse", "ellipse"]);
});

test("container regions parent their members, and collapsed regions reroute external links", () => {
  const rule = { parentModel: "RoadmapItem", childModel: "WorkSlice", viaEdgeModel: "HAS_WORK_SLICE" };
  const expanded = buildVisualContainerMap(fixtureSnapshot, { work: { ...rule, renderAs: "lane" } });
  const open = buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, expanded);
  const regions = open.nodes.filter((node) => node.kind === "container");
  assert.equal(regions.length, expanded.regions.length);
  assert.ok(regions.length > 0);
  for (const region of expanded.regions) {
    const rendered = open.nodes.find((node) => node.id === region.id)!;
    assert.equal(rendered.anchorId, region.anchorId);
    assert.equal(rendered.container?.renderAs, "lane");
    assert.equal(rendered.container?.memberCount, region.memberIds.length);
    for (const member of region.memberIds) {
      assert.equal(open.nodes.find((node) => node.id === member)?.parentId, region.id);
    }
  }

  const collapsed = buildVisualContainerMap(fixtureSnapshot, { work: { ...rule, collapse: "collapsed" } });
  const closed = buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, collapsed);
  const hidden = new Set(collapsed.regions.flatMap((region) => region.memberIds));
  assert.ok(closed.nodes.every((node) => !hidden.has(node.id)));
  const nodeIds = new Set(closed.nodes.map((node) => node.id));
  assert.ok(closed.edges.every((edge) => nodeIds.has(edge.source) && nodeIds.has(edge.target)));
  // Links between a collapsed region and its own members disappear; external links keep their edge identity.
  assert.ok(closed.edges.every((edge) => edge.source !== edge.target || edge.selfLoop));
  assert.ok(closed.edges.some((edge) => collapsed.regions.some((region) => region.id === edge.source || region.id === edge.target)));
});

test("schema render model draws one card per node model and one link per edge model direction", () => {
  const model = buildRenderModel(fixtureSnapshot, "schema", fixtureVisualProjection, null);
  assert.equal(model.view, "schema");
  assert.equal(model.nodes.length, (fixtureSnapshot.schemaNodeModels ?? fixtureSnapshot.nodeModels).length);
  for (const node of model.nodes) {
    assert.equal(node.kind, "schema-model");
    assert.equal(node.shape, "round-rectangle");
    assert.ok(node.width >= 140 && node.width <= 260);
    assert.ok(node.height >= 64 && node.height <= 180);
    assert.equal(node.textWidth, Math.max(120, node.width - 24));
    assert.match(node.displayLabel, /\n----------\n/);
  }
  const ids = new Set(model.nodes.map((node) => node.id));
  assert.ok(model.edges.every((edge) => ids.has(edge.source) && ids.has(edge.target) && edge.sourceEntityId === undefined));
});

test("schema render model infers fields and links when the snapshot has no schema catalogue", () => {
  const snapshot: FlightDeckSnapshot = {
    ...fixtureSnapshot,
    nodeModels: ["Item"],
    schemaNodeModels: undefined,
    schemaEdges: undefined,
    nodes: [{ id: "a", model: "Item", label: "a", props: { title: "A", count: 2 } }, { id: "b", model: "Item", label: "b", props: {} }],
    edges: [{ id: "1", model: "LINK", from: "a", to: "b", props: {} }]
  };
  const model = buildRenderModel(snapshot, "schema", null, null);
  assert.equal(model.nodes[0].displayLabel, "Item\n----------\ncount?: number\ntitle?: string");
  assert.deepEqual(model.edges.map((edge) => [edge.source, edge.target, edge.selfLoop]), [["schema-node:Item", "schema-node:Item", true]]);
});

test("grouped layouts order projection groups, falling back to model names", () => {
  assert.deepEqual(orderedGroups(fixtureSnapshot, null, "data"), [...fixtureSnapshot.nodeModels].sort());
  const groups = orderedGroups(fixtureSnapshot, fixtureVisualProjection, "data");
  assert.deepEqual(groups, [...new Set(groups)].sort());
});
