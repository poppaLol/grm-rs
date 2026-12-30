import { expect, type Page, test } from "@playwright/test";
import type { Core } from "cytoscape";
import { CHEAP_LAYOUT_THRESHOLD, forceLayoutSeconds, layoutDecision, waitWords } from "../src/cheapLayout";
import { DRAWING_BUDGET_2D } from "../src/drawingBudget";
import { VISUAL_OVERLAY_STORAGE_KEY } from "../src/projectionOverlay";
import {
  collectUnexpectedBrowserErrors,
  connectToLargeWorkspace,
  DRAW_TIMEOUT_MS,
  drawn2d,
  focusAtRest,
  graph2d,
  laidOutAgain2d,
  LAYOUT_TIMEOUT_MS,
  longestTaskSince,
  markNow,
  pageErrors,
  TEST_3D_TIMEOUT_MS
} from "./flightDeckHelpers";
import { largeModelCounts } from "./largeFixture";

// A size met every day, at which the force layout holds the page for well over ten seconds.
const LARGE = 1000;
// Over the threshold, but small enough for the force layout to be run here in two seconds.
const MODEST = 400;
// The longest the page may be held while a large snapshot is opened. The cheap layout takes a
// quarter of a second at LARGE in the two-core container; the force layout takes over eleven
// there, and longer on a slower machine, so no machine passes this by running it.
const HELD_LIMIT_MS = 5000;
const NUMBER = new Intl.NumberFormat("en");

function layoutSelect(page: Page) {
  return page.getByRole("combobox", { name: "Layout", exact: true });
}

function layoutNote(page: Page) {
  return page.getByTestId("layout-note");
}

/** The layout style stored for the workspace, or null when none is. */
function storedStyle(page: Page) {
  return page.evaluate((key) => {
    const stored = JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, { layout?: { style?: string } }>;
    return Object.values(stored)[0]?.layout?.style ?? null;
  }, VISUAL_OVERLAY_STORAGE_KEY);
}

/** The line shown for a snapshot of `records` records that opened in the cheap layout. */
const openedLine = (records: number, stored = false) =>
  `Opened in By model because there are ${NUMBER.format(records)} records. Force layout${stored ? ", the stored choice," : ""} may take ${waitWords(forceLayoutSeconds(records))}.`;

/** Where the drawn records of each model are: one box for each model. */
function modelBoxes(page: Page) {
  return graph2d(page).evaluate((element) => {
    const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
    const boxes: Record<string, { x1: number; y1: number; x2: number; y2: number; count: number }> = {};
    cy.nodes().forEach((node) => {
      const { x, y } = node.position();
      const model = String(node.data("model"));
      const box = boxes[model] ?? (boxes[model] = { x1: x, y1: y, x2: x, y2: y, count: 0 });
      box.x1 = Math.min(box.x1, x);
      box.y1 = Math.min(box.y1, y);
      box.x2 = Math.max(box.x2, x);
      box.y2 = Math.max(box.y2, y);
      box.count += 1;
    });
    return boxes;
  });
}

/** The 2D graph has drawn `records` records in the cheap layout, and says so. */
async function openedCheap(page: Page, records: number, stored = false) {
  await drawn2d(page, records);
  await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "models");
  await expect(layoutSelect(page)).toHaveValue("models");
  await expect(layoutNote(page)).toHaveText(openedLine(records, stored));
  await expect(layoutNote(page)).toHaveAttribute("data-records", String(records));
  await expect(layoutNote(page)).toHaveAttribute("data-reason", "cheap");
}

test.describe("flight-deck cheap layout", () => {
  test.describe.configure({ timeout: 120_000 });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    expect(MODEST).toBeGreaterThanOrEqual(CHEAP_LAYOUT_THRESHOLD);
    expect(LARGE).toBeGreaterThan(MODEST);
    expect(LARGE).toBeLessThanOrEqual(DRAWING_BUDGET_2D);
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  test(`a workspace of ${LARGE} records opens by model, at once, and the line says why`, async ({ page }) => {
    await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE });
    await openedCheap(page, LARGE);
    await expect(layoutNote(page)).toContainText(NUMBER.format(LARGE));
    // The estimate is the one for this many records, and it is a real wait.
    expect(forceLayoutSeconds(LARGE)).toBeGreaterThan(10);

    const held = await longestTaskSince(page);
    test.info().annotations.push({ type: "longest task after Connect", description: `${Math.round(held)} ms` });
    expect(held).toBeLessThan(HELD_LIMIT_MS);

    // Each model stands in a block of its own: no two blocks share any ground.
    const boxes = await modelBoxes(page);
    expect(Object.fromEntries(Object.entries(boxes).map(([model, box]) => [model, box.count]))).toEqual(largeModelCounts(LARGE));
    const models = Object.keys(boxes);
    for (const [index, a] of models.entries()) {
      for (const b of models.slice(index + 1)) {
        const apart = boxes[a].x2 < boxes[b].x1 || boxes[b].x2 < boxes[a].x1 || boxes[a].y2 < boxes[b].y1 || boxes[b].y2 < boxes[a].y1;
        expect(apart, `${a} and ${b}`).toBe(true);
      }
    }

    // Force is still there to be chosen, and nothing was stored by the page choosing for itself.
    await expect(layoutSelect(page)).toBeEnabled();
    await expect(layoutSelect(page).locator("option")).toHaveText(["Force", "By model", "Groups", "Hierarchy", "Circle", "Grid"]);
    expect(await storedStyle(page)).toBeNull();
  });

  test("choosing force on a large workspace runs it, says the wait, and is kept for the connection", async ({ page }) => {
    await connectToLargeWorkspace(page, { records: MODEST, limit: MODEST });
    await openedCheap(page, MODEST);

    await laidOutAgain2d(page, () => layoutSelect(page).selectOption("force"));
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
    await expect(layoutSelect(page)).toHaveValue("force");
    await expect(layoutNote(page)).toHaveText(`Force layout of ${MODEST} records. Each run may take ${waitWords(forceLayoutSeconds(MODEST))}.`);
    await expect(layoutNote(page)).toHaveAttribute("data-reason", "force-chosen");
    await drawn2d(page, MODEST);
    // It is the force layout: the models are no longer apart in blocks.
    const boxes = await modelBoxes(page);
    const [first, second] = Object.values(boxes).sort((a, b) => b.count - a.count);
    expect(first.x2 < second.x1 || second.x2 < first.x1 || first.y2 < second.y1 || second.y2 < first.y1).toBe(false);
    await expect.poll(() => storedStyle(page)).toBe("force");

    // A refresh of the same workspace keeps the choice.
    await laidOutAgain2d(page, () => page.getByRole("button", { name: "Refresh snapshot" }).click());
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
    await expect(layoutNote(page)).toHaveAttribute("data-reason", "force-chosen");

    // Choosing By model is a choice like any other: it is run, stored, and nothing more is said.
    await laidOutAgain2d(page, () => layoutSelect(page).selectOption("models"));
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "models");
    await expect(layoutNote(page)).toHaveCount(0);
    await expect.poll(() => storedStyle(page)).toBe("models");
  });

  for (const records of [CHEAP_LAYOUT_THRESHOLD - 1, CHEAP_LAYOUT_THRESHOLD]) {
    test(`a workspace of ${records} records opens in ${records < CHEAP_LAYOUT_THRESHOLD ? "the force layout, as it always did" : "the cheap layout"}`, async ({ page }) => {
      await connectToLargeWorkspace(page, { records, limit: records });
      if (records >= CHEAP_LAYOUT_THRESHOLD) {
        await openedCheap(page, records);
        return;
      }
      await drawn2d(page, records);
      await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
      await expect(layoutSelect(page)).toHaveValue("force");
      await expect(layoutNote(page)).toHaveCount(0);
      await expect(page.locator(".rendering-overlay")).toHaveCount(0);
      expect(await storedStyle(page)).toBeNull();
    });
  }

  test("a stored layout is the one used on a large workspace", async ({ page }) => {
    await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE, layout: "circle" });
    await drawn2d(page, LARGE);
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "circle");
    await expect(layoutSelect(page)).toHaveValue("circle");
    await expect(layoutNote(page)).toHaveCount(0);
    expect(await storedStyle(page)).toBe("circle");
  });

  test("a stored force choice does not hold the page: it opens by model, stays stored, and runs on a small result", async ({ page }) => {
    const { full } = await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE, layout: "force" });
    await openedCheap(page, LARGE, true);
    expect(await longestTaskSince(page)).toBeLessThan(HELD_LIMIT_MS);
    // The stored choice is not rewritten by the page choosing for itself.
    expect(await storedStyle(page)).toBe("force");

    // A filter that brings the records under the threshold is a small graph: force runs.
    const teams = full.nodes.filter((node) => node.model === "Team").length;
    expect(teams).toBeLessThan(CHEAP_LAYOUT_THRESHOLD);
    const queryBar = page.getByRole("region", { name: "Data query and filter" });
    await laidOutAgain2d(page, () => queryBar.getByRole("combobox", { name: "Model", exact: true }).selectOption("Team"));
    await drawn2d(page, teams);
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
    await expect(layoutSelect(page)).toHaveValue("force");
    await expect(layoutNote(page)).toHaveCount(0);

    // Clearing it is a large graph again.
    await markNow(page);
    await laidOutAgain2d(page, () => queryBar.getByRole("button", { name: "Clear", exact: true }).click());
    await openedCheap(page, LARGE, true);
    expect(await longestTaskSince(page)).toBeLessThan(HELD_LIMIT_MS);
    expect(await storedStyle(page)).toBe("force");
  });

  test("Refresh opens by model again", async ({ page }) => {
    await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE });
    await openedCheap(page, LARGE);

    await markNow(page);
    await laidOutAgain2d(page, () => page.getByRole("button", { name: "Refresh snapshot" }).click());
    await openedCheap(page, LARGE);
    expect(await longestTaskSince(page)).toBeLessThan(HELD_LIMIT_MS);
    expect(await storedStyle(page)).toBeNull();
  });

  test("the switch from 3D to 2D opens by model again", async ({ page }) => {
    // The 3D scene is drawn in software here, and holds the page for seconds at a time while
    // it settles, so this uses no more records than the threshold asks for, and has the 3D
    // tests' time limit.
    test.setTimeout(TEST_3D_TIMEOUT_MS + DRAW_TIMEOUT_MS);
    await connectToLargeWorkspace(page, { records: MODEST, limit: MODEST });
    await openedCheap(page, MODEST);

    // The 3D scene holding the records is all that is waited for: its own layout is not what
    // this is about.
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-node-count", String(MODEST), { timeout: DRAW_TIMEOUT_MS });
    await expect(graph2d(page)).toHaveCount(0);
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "2D" }).click({ timeout: DRAW_TIMEOUT_MS });
    await expect(graph2d(page)).toBeVisible({ timeout: DRAW_TIMEOUT_MS });
    await openedCheap(page, MODEST);
    expect(await storedStyle(page)).toBeNull();
  });

  test("Draw anyway, over the drawing budget, draws by model", async ({ page }) => {
    const records = DRAWING_BUDGET_2D + 40;
    await connectToLargeWorkspace(page, { records, limit: records });
    const panel = page.getByRole("region", { name: "Too many records to draw" });
    await expect(panel).toBeVisible();
    await markNow(page);
    await panel.getByRole("button", { name: "Draw anyway" }).click();
    await openedCheap(page, records);
    await expect(panel).toHaveCount(0);
    // Five times the records of the first test: several seconds at most, where the force
    // layout's estimate is in minutes.
    const held = await longestTaskSince(page);
    test.info().annotations.push({ type: "longest task after Draw anyway", description: `${Math.round(held)} ms` });
    expect(held).toBeLessThan(HELD_LIMIT_MS * 4);
    expect(layoutDecision({ records, preferred: "force", forceStored: false, forceChosenAt: null }).layout).toBe("models");
  });

  test("the Design preview opens by model too, and force chosen there is run and kept on the Data tab", async ({ page }) => {
    await connectToLargeWorkspace(page, { records: MODEST, limit: MODEST });
    await openedCheap(page, MODEST);

    await page.getByRole("tab", { name: "Design", exact: true }).click();
    const design = page.getByRole("region", { name: "Visual Design Space" });
    await expect(design).toBeVisible();
    await openedCheap(page, MODEST);

    // The Design tab's own Layout style control is a choice made now, like the toolbar's.
    const style = design.getByRole("region", { name: "Layout Mode" }).getByLabel("Layout style");
    await expect(style).toHaveValue("generated");
    await laidOutAgain2d(page, () => style.selectOption("force"));
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
    await expect(layoutNote(page)).toHaveAttribute("data-reason", "force-chosen");

    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await drawn2d(page, MODEST);
    await expect(graph2d(page)).toHaveAttribute("data-layout-mode", "force");
    await expect(layoutSelect(page)).toHaveValue("force");
    await expect(layoutNote(page)).toHaveAttribute("data-reason", "force-chosen");
  });

  test("leaving the focus view returns to the same layout, which is not run again", async ({ page }) => {
    const { full } = await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE });
    await openedCheap(page, LARGE);
    const generation = await graph2d(page).getAttribute("data-layout-generation");

    const team = full.nodes.find((node) => node.model === "Team")!;
    const entry = page.getByRole("form", { name: "Focus on a record" });
    await entry.getByLabel("Focus model").selectOption("Team");
    await entry.getByLabel("Record id").fill(team.id);
    await entry.getByRole("button", { name: "Focus" }).click();
    const focus = page.getByTestId("focus-3d");
    await expect(focus).toHaveAttribute("data-focus-root", `Team:${team.id}`, { timeout: LAYOUT_TIMEOUT_MS });
    await focusAtRest(page);
    await page.getByRole("button", { name: "Clear focus" }).first().click();
    await expect(focus).toHaveCount(0);

    await openedCheap(page, LARGE);
    await expect(graph2d(page)).toHaveAttribute("data-layout-generation", generation!);
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`the line fits by the Layout control at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE });
      await openedCheap(page, LARGE);

      const note = layoutNote(page);
      await note.scrollIntoViewIfNeeded();
      await expect(note).toBeVisible();
      const toolbar = (await page.locator(".graph-shell .graph-toolbar").boundingBox())!;
      const shell = (await page.locator(".graph-shell").boundingBox())!;
      const line = (await note.boundingBox())!;
      const select = (await layoutSelect(page).boundingBox())!;
      // Inside the toolbar, under its controls, and the toolbar inside the graph and the page.
      expect(line.x).toBeGreaterThanOrEqual(toolbar.x - 0.5);
      expect(line.x + line.width).toBeLessThanOrEqual(toolbar.x + toolbar.width + 0.5);
      expect(line.y).toBeGreaterThanOrEqual(select.y + select.height - 0.5);
      expect(line.y + line.height).toBeLessThanOrEqual(toolbar.y + toolbar.height + 0.5);
      expect(toolbar.x).toBeGreaterThanOrEqual(shell.x - 0.5);
      expect(toolbar.x + toolbar.width).toBeLessThanOrEqual(Math.min(shell.x + shell.width, viewport.width) + 0.5);
      // Nothing of the line is cut off: its text takes no more room than it has.
      expect(await note.evaluate((element) => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
      // The toolbar is no wider for carrying the line than its controls make it, on a wide page.
      if (viewport.width > 1000) expect(toolbar.width).toBeLessThan(420);

      // The "Connected" notice goes away by itself; the picture is taken without it.
      await expect(page.getByRole("status").filter({ hasText: "Connected" })).toHaveCount(0);
      await page.screenshot({ path: `test-results/cheap-layout-${viewport.width}.png`, fullPage: true });
    });
  }
});
