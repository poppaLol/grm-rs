import assert from "node:assert/strict";
import test from "node:test";

import { buildVisualContainerMap } from "../src/containerMap";
import { fixtureSnapshot, fixtureVisualProjection } from "../src/fixtures";
import { toGraph3DData } from "../src/graph3dModel";
import { buildRenderModel } from "../src/renderModel";
import type { FlightDeckSnapshot, FlightDeckVisualProjection } from "../src/types";

test("3D data keeps every rendered node and edge with stable ids", () => {
  const model = buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, null);
  const data = toGraph3DData(model);
  assert.deepEqual(data.nodes.map((node) => node.id), model.nodes.map((node) => node.id));
  assert.deepEqual(data.links.map((link) => link.id), model.edges.map((edge) => edge.id));
  assert.ok(data.links.every((link) => !link.membership && link.render !== null));
  assert.ok(data.nodes.every((node) => node.radius >= 3 && node.radius <= 16));
  assert.ok(data.nodes.every((node) => node.label === null));
  assert.equal(data.linkDistance, 30);
});

test("2D glyphs map to 3D geometry and role borders become halos", () => {
  const projection: FlightDeckVisualProjection = {
    ...fixtureVisualProjection,
    nodeModels: fixtureVisualProjection.nodeModels.map((hint, index) => ({
      ...hint,
      shape: ["hex", "diamond", "card", "circle"][index % 4],
      visualRole: index % 2 === 0 ? "risk" : "generated"
    }))
  };
  const model = buildRenderModel(fixtureSnapshot, "data", projection, null);
  const data = toGraph3DData(model);
  const expected = { hexagon: "hex-prism", diamond: "octahedron", "round-rectangle": "box", ellipse: "sphere" } as const;
  for (const node of data.nodes) {
    assert.equal(node.geometry, expected[node.render.shape]);
    assert.equal(node.halo !== null, node.render.border.width > 1.5);
    if (node.halo) assert.equal(node.halo.color, "#ff6a3d");
  }
  assert.ok(data.nodes.some((node) => node.halo));
  assert.ok(data.nodes.some((node) => !node.halo));
});

test("edge strokes become width, arrows, and particle flow", () => {
  const snapshot: FlightDeckSnapshot = {
    ...fixtureSnapshot,
    nodes: [{ id: "a", model: "Item", label: "a", props: {} }, { id: "b", model: "Item", label: "b", props: {} }],
    edges: [
      { id: "1", model: "SOLID", from: "a", to: "b", props: {} },
      { id: "2", model: "DEPENDS", from: "a", to: "b", props: {} },
      { id: "3", model: "EVIDENCE", from: "b", to: "a", props: {} },
      { id: "4", model: "SOLID", from: "a", to: "a", props: {} }
    ]
  };
  const projection: FlightDeckVisualProjection = {
    ...fixtureVisualProjection,
    nodeModels: [],
    edgeModels: [
      { ...fixtureVisualProjection.edgeModels[0], model: "DEPENDS", styleToken: "dependency", lineStyle: undefined, directionEmphasis: "strong" },
      { ...fixtureVisualProjection.edgeModels[0], model: "EVIDENCE", styleToken: "evidence", lineStyle: undefined, directionEmphasis: "muted" }
    ]
  };
  const links = toGraph3DData(buildRenderModel(snapshot, "data", projection, null)).links;
  const byId = new Map(links.map((link) => [link.id, link]));
  assert.equal(byId.get("e1")!.particles, 0);
  assert.equal(byId.get("e2")!.particles, 2);
  assert.equal(byId.get("e3")!.particles, 4);
  // Ordinary links are plain lines without arrowheads; emphasised links get tubes and arrows.
  assert.equal(byId.get("e1")!.width, 0);
  assert.equal(byId.get("e1")!.arrowLength, 0);
  assert.equal(byId.get("e2")!.width, 0.6);
  assert.equal(byId.get("e2")!.arrowLength, 3.15);
  assert.equal(byId.get("e3")!.width, 0.6);
  assert.equal(byId.get("e3")!.arrowLength, 1.58);
  // Parallel edges between a and b fan out; the self-loop gets a visible loop.
  assert.deepEqual(["e1", "e2", "e3"].map((id) => byId.get(id)!.curvature), [0, 0.18, 0.36]);
  assert.equal(byId.get("e4")!.curvature, 0.8);
});

test("container regions become translucent volumes tied to members by membership links", () => {
  const rule = { parentModel: "RoadmapItem", childModel: "WorkSlice", viaEdgeModel: "HAS_WORK_SLICE" };
  const map = buildVisualContainerMap(fixtureSnapshot, { work: rule });
  const data = toGraph3DData(buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, map));
  const regions = data.nodes.filter((node) => node.render.kind === "container");
  assert.equal(regions.length, map.regions.length);
  assert.ok(regions.every((region) => region.translucent && region.geometry === "sphere" && region.radius >= 10 && region.radius <= 30));
  assert.ok(regions.every((region) => region.label === region.render.displayLabel.replace("\n", " · ")));
  const membership = data.links.filter((link) => link.membership);
  assert.equal(membership.length, map.regions.reduce((total, region) => total + region.memberIds.length + 1, 0));
  assert.ok(membership.every((link) => link.render === null && link.arrowLength === 0 && link.particles === 0));

  const collapsed = buildVisualContainerMap(fixtureSnapshot, { work: { ...rule, collapse: "collapsed" } });
  const closed = toGraph3DData(buildRenderModel(fixtureSnapshot, "data", fixtureVisualProjection, collapsed));
  assert.ok(closed.nodes.filter((node) => node.render.kind === "container").every((region) => !region.translucent));
  assert.equal(closed.links.filter((link) => link.membership).length, 0);
});

test("schema view maps model cards to labelled boxes with room between them", () => {
  const data = toGraph3DData(buildRenderModel(fixtureSnapshot, "schema", fixtureVisualProjection, null));
  assert.ok(data.nodes.length > 0);
  assert.ok(data.nodes.every((node) => node.geometry === "box" && node.radius === 7 && node.label === node.render.label));
  assert.equal(data.linkDistance, 90);
  const ids = new Set(data.nodes.map((node) => node.id));
  assert.ok(data.links.every((link) => ids.has(link.source) && ids.has(link.target)));
});
