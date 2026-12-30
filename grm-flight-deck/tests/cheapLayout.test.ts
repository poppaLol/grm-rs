import assert from "node:assert/strict";
import test from "node:test";

import {
  BLOCK_CELL_HEIGHT,
  BLOCK_CELL_WIDTH,
  BLOCK_GAP,
  CHEAP_LAYOUT,
  CHEAP_LAYOUT_THRESHOLD,
  FORCE_CHOICE_GROWTH,
  FORCE_SLOW_ABOVE,
  forceLayoutSeconds,
  isLayoutName,
  LAYOUT_LABELS,
  layoutDecision,
  modelBlockLayout,
  waitWords,
  type LayoutName
} from "../src/cheapLayout";
import { DRAWING_BUDGET_2D } from "../src/drawingBudget";
import { largeWorkspace } from "./largeFixture";

const decide = (records: number, preferred: LayoutName = "force", forceChosenAt: number | null = null, forceStored = false) =>
  layoutDecision({ records, preferred, forceStored, forceChosenAt });

test("a small snapshot is laid out by force, as it always was, and nothing is said", () => {
  for (const records of [0, 1, 40, CHEAP_LAYOUT_THRESHOLD - 1]) {
    for (const forceStored of [false, true]) {
      for (const forceChosenAt of [null, 10, 5000]) {
        assert.deepEqual(decide(records, "force", forceChosenAt, forceStored), { layout: "force", reason: "as-preferred", message: null, waitMessage: null });
      }
    }
  }
});

test("from the threshold a snapshot that would open in force opens in the cheap layout and says why", () => {
  assert.equal(CHEAP_LAYOUT, "models");
  const at = decide(CHEAP_LAYOUT_THRESHOLD);
  assert.equal(at.layout, "models");
  assert.equal(at.reason, "cheap");
  assert.equal(at.message, "Opened in By model because there are 300 records. Force layout may take about a second.");
  assert.equal(at.waitMessage, null);

  const thousand = decide(1000);
  assert.equal(thousand.layout, "models");
  assert.equal(thousand.message, "Opened in By model because there are 1,000 records. Force layout may take over a minute.");
  assert.equal(decide(700).message, "Opened in By model because there are 700 records. Force layout may take about 6 seconds.");
  assert.equal(decide(4486).message, "Opened in By model because there are 4,486 records. Force layout may take about 26 minutes.");
});

test("a layout other than force is used as it is at any size", () => {
  for (const preferred of ["models", "groups", "hierarchy", "circle", "grid"] as const) {
    for (const records of [10, CHEAP_LAYOUT_THRESHOLD, 1000, DRAWING_BUDGET_2D, 50_000]) {
      assert.deepEqual(decide(records, preferred, null, false), { layout: preferred, reason: "as-preferred", message: null, waitMessage: null });
      // Having chosen force earlier in the connection changes nothing once another layout is chosen.
      assert.equal(decide(records, preferred, records).layout, preferred);
    }
  }
});

test("a stored force choice does not run on a large snapshot: it opens in the cheap layout and names the stored choice", () => {
  const stored = decide(1000, "force", null, true);
  assert.equal(stored.layout, "models");
  assert.equal(stored.reason, "cheap");
  assert.equal(stored.message, "Opened in By model because there are 1,000 records. Force layout, the stored choice, may take over a minute.");
  // Under the threshold the stored choice is simply used.
  assert.equal(decide(CHEAP_LAYOUT_THRESHOLD - 1, "force", null, true).layout, "force");
});

test("force chosen during this connection runs on a large snapshot, and the wait is said", () => {
  const chosen = decide(1000, "force", 1000, true);
  assert.equal(chosen.layout, "force");
  assert.equal(chosen.reason, "force-chosen");
  assert.equal(chosen.message, "Force layout of 1,000 records. Each run may take over a minute.");
  assert.equal(chosen.waitMessage, "Running the force layout on 1,000 records. This may take over a minute.");
  assert.equal(decide(400, "force", 400).message, "Force layout of 400 records. Each run may take about 2 seconds.");
  // The same snapshot again (a refresh, the 2D/3D switch) and a smaller one keep it.
  assert.equal(decide(990, "force", 1000).layout, "force");
  assert.equal(decide(CHEAP_LAYOUT_THRESHOLD, "force", 1000).layout, "force");
});

test("a force choice covers a snapshot up to half as large again, and no larger", () => {
  assert.equal(FORCE_CHOICE_GROWTH, 1.5);
  assert.equal(decide(600, "force", 400).layout, "force");
  const grown = decide(601, "force", 400);
  assert.equal(grown.layout, "models");
  assert.equal(grown.reason, "cheap");
  // Chosen on a small snapshot, force is not carried to a large one: a cleared filter, say.
  assert.equal(decide(5000, "force", 40).layout, "models");
  assert.equal(decide(5000, "force", 0).layout, "models");
});

test("the estimate follows the two measured rates", () => {
  // Measured: 1.1 s at 300, 2.8 s at 500, 4.1 s at 600, 8.9 s at 900.
  for (const [records, seconds] of [[300, 1.1], [500, 2.8], [600, 4.1], [900, 8.9]]) {
    assert.ok(Math.abs(forceLayoutSeconds(records) - seconds) / seconds < 0.07, `${records}: ${forceLayoutSeconds(records)}`);
  }
  // Measured after another layout: 69 s at 950, 78 s at 1,000, 178 s at 1,500.
  for (const [records, seconds] of [[950, 69], [1000, 78], [1500, 178]]) {
    assert.ok(Math.abs(forceLayoutSeconds(records) - seconds) / seconds < 0.07, `${records}: ${forceLayoutSeconds(records)}`);
  }
  assert.ok(forceLayoutSeconds(FORCE_SLOW_ABOVE + 1) > 6 * forceLayoutSeconds(FORCE_SLOW_ABOVE));
  assert.equal(forceLayoutSeconds(0), 0);
  assert.equal(forceLayoutSeconds(-5), 0);
});

test("a wait is worded no more exactly than it is known", () => {
  const words: [number, string][] = [
    [0, "about a second"], [0.4, "about a second"], [1.4, "about a second"],
    [1.5, "about 2 seconds"], [2.8, "about 3 seconds"], [9.4, "about 9 seconds"],
    [9.6, "about 10 seconds"], [11.6, "about 10 seconds"], [12.6, "about 15 seconds"], [26.7, "about 25 seconds"],
    [45, "about 45 seconds"], [52, "about 50 seconds"],
    [53, "about a minute"], [60, "about a minute"], [74, "about a minute"],
    [75, "over a minute"], [79, "over a minute"], [104, "over a minute"],
    [105, "about 2 minutes"], [178, "about 3 minutes"], [281, "about 5 minutes"], [1975, "about 33 minutes"]
  ];
  for (const [seconds, expected] of words) assert.equal(waitWords(seconds), expected, String(seconds));
  // No em dash, and nothing claims to be exact.
  for (const [seconds] of words) {
    assert.doesNotMatch(waitWords(seconds), /\u2014/);
    assert.match(waitWords(seconds), /^(about|over) /);
  }
});

test("every layout has a name in the control, and stored styles are told apart from other text", () => {
  assert.deepEqual(Object.keys(LAYOUT_LABELS).sort(), ["circle", "force", "grid", "groups", "hierarchy", "models"]);
  assert.equal(LAYOUT_LABELS.models, "By model");
  for (const name of Object.keys(LAYOUT_LABELS)) assert.ok(isLayoutName(name));
  for (const other of [undefined, "", "generated", "bands", "toString", "constructor"]) assert.equal(isLayoutName(other), false);
});

test("By model puts each group in a block of its own, the largest first, without overlap", () => {
  const snapshot = largeWorkspace(1000);
  const layout = modelBlockLayout(snapshot.nodes.map((node) => ({ id: node.id, group: node.model })), 1.6);
  assert.equal(Object.keys(layout.positions).length, 1000);
  assert.deepEqual(layout.blocks.map((block) => block.group), ["Ticket", "Commit", "Review", "Build", "Person", "Service", "Release", "Team"]);
  assert.equal(layout.blocks.reduce((total, block) => total + block.count, 0), 1000);

  // Every record is inside its own group's block, and no two records share a place.
  const blockOf = new Map(layout.blocks.map((block) => [block.group, block]));
  const places = new Set<string>();
  for (const node of snapshot.nodes) {
    const position = layout.positions[node.id];
    const block = blockOf.get(node.model)!;
    assert.ok(position.x > block.x && position.x < block.x + block.width, node.id);
    assert.ok(position.y > block.y && position.y < block.y + block.height, node.id);
    places.add(`${position.x},${position.y}`);
  }
  assert.equal(places.size, 1000);

  // Blocks keep the gap between them, whichever way they are neighbours.
  for (const [index, a] of layout.blocks.entries()) {
    assert.ok(a.columns * a.rows >= a.count);
    assert.equal(a.width, a.columns * BLOCK_CELL_WIDTH);
    assert.equal(a.height, a.rows * BLOCK_CELL_HEIGHT);
    for (const b of layout.blocks.slice(index + 1)) {
      const apartX = Math.max(a.x - (b.x + b.width), b.x - (a.x + a.width));
      const apartY = Math.max(a.y - (b.y + b.height), b.y - (a.y + a.height));
      assert.ok(Math.max(apartX, apartY) >= BLOCK_GAP, `${a.group} and ${b.group}`);
    }
  }
  // More than one row of blocks on a canvas of ordinary proportions.
  assert.ok(new Set(layout.blocks.map((block) => block.y)).size > 1);
});

test("By model keeps the loaded order inside a block, orders ties by name, and is the same every time", () => {
  const records = [
    { id: "b2", group: "B" }, { id: "a1", group: "A" }, { id: "b1", group: "B" }, { id: "a2", group: "A" }, { id: "c1", group: "C" }
  ];
  const layout = modelBlockLayout(records, 1);
  assert.deepEqual(layout.blocks.map((block) => block.group), ["A", "B", "C"]);
  // b2 was loaded before b1, so it comes first in its block.
  const b = layout.blocks[1];
  assert.deepEqual(layout.positions.b2, { x: b.x + BLOCK_CELL_WIDTH / 2, y: b.y + BLOCK_CELL_HEIGHT / 2 });
  assert.ok(layout.positions.b1.x > layout.positions.b2.x || layout.positions.b1.y > layout.positions.b2.y);
  assert.deepEqual(modelBlockLayout(records, 1), layout);
  // A canvas of no size, or none at all, still gives every record a finite place.
  for (const aspect of [0, Number.NaN, Number.POSITIVE_INFINITY, -2]) {
    const fallback = modelBlockLayout(records, aspect);
    for (const record of records) assert.ok(Number.isFinite(fallback.positions[record.id].x) && Number.isFinite(fallback.positions[record.id].y));
  }
  assert.deepEqual(modelBlockLayout([], 1.5), { positions: {}, blocks: [] });
});

test("By model places 5,000 records in a few milliseconds, whatever their links", () => {
  const snapshot = largeWorkspace(5000);
  const records = snapshot.nodes.map((node) => ({ id: node.id, group: node.model }));
  const started = performance.now();
  const layout = modelBlockLayout(records, 1.5);
  const elapsed = performance.now() - started;
  assert.equal(Object.keys(layout.positions).length, 5000);
  assert.ok(elapsed < 250, `${elapsed} ms`);
});
