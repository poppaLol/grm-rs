import { expect, type Page, test } from "@playwright/test";
import type { Core } from "cytoscape";
import { RENDER_DIMENSION_STORAGE_KEY } from "../src/DimensionToggle";
import { DRAWING_BUDGET_2D, DRAWING_BUDGET_3D, drawingBudget, modelCounts, suggestedLimit } from "../src/drawingBudget";
import { emptyVisualProjectionOverlay, VISUAL_OVERLAY_STORAGE_KEY, visualProjectionOverlayKey } from "../src/projectionOverlay";
import { fixtureSnapshot } from "../src/fixtures";
import {
  collectUnexpectedBrowserErrors,
  focusAtRest,
  graphCanvas,
  LAYOUT_TIMEOUT_MS,
  pageErrors,
  renderedGraph,
  STORE_STORAGE_KEY,
  TEST_3D_TIMEOUT_MS
} from "./flightDeckHelpers";
import { boundedModelCounts, boundedSnapshot, largeModelCounts, largeWorkspace, serveLargeWorkspace, storedServiceProfile } from "./largeFixture";

// A workspace far over either budget: about the size that locked the tab before there was one.
const BIG = 5000;
// The force layout holds the page for about twelve seconds at the 2D budget in the two-core
// container, and longer on a slower runner. Tests that draw that many records and are not
// about the force layout start from a stored grid layout instead, which takes a second or
// two; the limit is still a generous one, because the wait is on the graph and not on a clock.
const DRAW_TIMEOUT_MS = 90_000;
// Hundreds of records in 3D, drawn in software, settle in several seconds where the usual 3D
// tests' forty settle in four, so they get longer than LAYOUT_TIMEOUT_MS.
const DRAW_3D_TIMEOUT_MS = 90_000;
const NUMBER = new Intl.NumberFormat("en");

type Dimension = "2d" | "3d";

/**
 * Opens the app on a stored profile for a generated workspace of `records` records, served as
 * the gateway would serve it, and connects. Returns the workspace and the limits the snapshot
 * endpoint was asked for, which grows as the app asks again.
 *
 * `layout: "grid"` stores the Design tab's layout style for the workspace before the app
 * starts, as choosing it there would, so the 2D view lays the records out in a grid.
 */
async function connectTo(page: Page, options: { records: number; limit: number; dimension?: Dimension; layout?: "grid" }) {
  const full = largeWorkspace(options.records);
  const limits = await serveLargeWorkspace(page, full);
  const profile = storedServiceProfile(full.workspace, options.limit);
  const overlay = options.layout
    ? JSON.stringify({
        [visualProjectionOverlayKey(profile.selectedProfileId, full.workspace)]:
          { ...emptyVisualProjectionOverlay(profile.selectedProfileId, full.workspace), layout: { style: options.layout } }
      })
    : null;
  await page.addInitScript(([storeKey, store, dimensionKey, dimension, overlayKey, storedOverlay]) => {
    // Only the first load is seeded: what the app stores afterwards is what a reload finds.
    if (localStorage.getItem(storeKey) === null) {
      localStorage.setItem(storeKey, store);
      localStorage.setItem(dimensionKey, dimension);
      if (storedOverlay !== null) localStorage.setItem(overlayKey, storedOverlay);
    }
    const tasks: { start: number; duration: number }[] = [];
    (window as unknown as { __longTasks: typeof tasks }).__longTasks = tasks;
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) tasks.push({ start: entry.startTime, duration: entry.duration });
    }).observe({ type: "longtask", buffered: true });
  }, [STORE_STORAGE_KEY, JSON.stringify(profile), RENDER_DIMENSION_STORAGE_KEY, options.dimension ?? "2d", VISUAL_OVERLAY_STORAGE_KEY, overlay] as const);
  await page.goto("/");
  await connect(page);
  return { full, limits };
}

async function connect(page: Page) {
  // Long tasks are reported late, so those of loading the page are told apart by when they began.
  await page.evaluate(() => { (window as unknown as { __connectAt: number }).__connectAt = performance.now(); });
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByText(/service snapshot:/i)).toBeVisible({ timeout: 15_000 });
}

/** What stands in place of the graph when a snapshot is over the budget. */
function budgetPanel(page: Page) {
  return page.getByRole("region", { name: "Too many records to draw" });
}

/** Any graph canvas at all: the 2D graph, the 3D graph or the focus view. */
function anyCanvas(page: Page) {
  return page.locator(".graph-canvas");
}

/** Waits until the 2D graph has laid out and drawn exactly `records` records. */
async function drawn2d(page: Page, records: number) {
  await page.waitForFunction((expected) => {
    const element = document.querySelector(".graph-canvas") as (HTMLElement & { _cyreg?: { cy?: Core } }) | null;
    const cy = element?._cyreg?.cy;
    return Boolean(cy) && !cy!.destroyed() && !document.querySelector(".rendering-overlay") && cy!.nodes().length === expected;
  }, records, { timeout: DRAW_TIMEOUT_MS });
}

/** Waits until the 3D graph holds exactly `records` records and its layout has settled. */
async function drawn3d(page: Page, records: number) {
  // The scene says "settled" while it is still empty, so the records are waited for first.
  const canvas = page.getByTestId("graph-3d");
  await expect(canvas).toHaveAttribute("data-node-count", String(records), { timeout: DRAW_3D_TIMEOUT_MS });
  await expect(canvas).toHaveAttribute("data-layout", "settled", { timeout: DRAW_3D_TIMEOUT_MS });
  await expect(page.locator(".rendering-overlay")).toHaveCount(0);
}

function storedLimits(page: Page) {
  return page.evaluate((key) => {
    const store = JSON.parse(localStorage.getItem(key) ?? "{}") as { profiles?: { settings: { limit: number } }[] };
    return (store.profiles ?? []).map((profile) => profile.settings.limit);
  }, STORE_STORAGE_KEY);
}

const loadedAt = (records: number, limit: number) => Object.values(boundedModelCounts(records, limit)).reduce((total, count) => total + count, 0);

test.describe("flight-deck drawing budget", () => {
  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS + DRAW_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    expect(BIG).toBeGreaterThan(Math.max(DRAWING_BUDGET_2D, DRAWING_BUDGET_3D));
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  for (const dimension of ["2d", "3d"] as const) {
    test(`a workspace of ${BIG} records is not drawn in ${dimension.toUpperCase()}: the page stays responsive and shows the choice`, async ({ page }) => {
      const { full, limits } = await connectTo(page, { records: BIG, limit: BIG, dimension });
      const panel = budgetPanel(page);
      await expect(panel).toBeVisible();
      await expect(panel.getByRole("heading", { name: "Too many records to draw", level: 2 })).toBeVisible();
      await expect(anyCanvas(page)).toHaveCount(0);

      // The total, and what the budget is.
      await expect(panel).toHaveAttribute("data-records", String(BIG));
      await expect(panel).toHaveAttribute("data-links", String(full.edges.length));
      await expect(panel).toHaveAttribute("data-budget", String(drawingBudget(dimension)));
      await expect(panel.locator(".drawing-budget-summary")).toHaveText(
        `There are ${NUMBER.format(BIG)} records and ${NUMBER.format(full.edges.length)} links to draw. ` +
        `The ${dimension.toUpperCase()} view draws up to ${NUMBER.format(drawingBudget(dimension))} records without asking, so nothing is drawn yet.`
      );

      // Each model's count, the largest first.
      const expected = Object.entries(largeModelCounts(BIG)).sort((a, b) => b[1] - a[1]);
      const rows = panel.getByRole("region", { name: "Records by model" }).getByRole("listitem");
      await expect(rows).toHaveCount(expected.length);
      await expect(rows).toHaveText(expected.map(([model, count]) => `${model}${NUMBER.format(count)}`));
      expect(expected.reduce((total, [, count]) => total + count, 0)).toBe(BIG);

      // The three ways on are real controls.
      await expect(panel.getByRole("form", { name: "Focus on one record" }).getByRole("button", { name: "Focus" })).toBeVisible();
      await expect(panel.getByRole("form", { name: "Load fewer records" }).getByRole("button", { name: "Reload" })).toBeEnabled();
      await expect(panel.getByRole("group", { name: "Draw everything" }).getByRole("button", { name: "Draw anyway" })).toBeEnabled();

      // The stored limit was the one asked for, and nothing held the page for as long as a second.
      expect(limits).toEqual([BIG]);
      // Long tasks are reported a little after they end: two frames on, those of connecting are in.
      const longestTask = await page.evaluate(() => new Promise<number>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => {
        const state = window as unknown as { __longTasks: { start: number; duration: number }[]; __connectAt: number };
        resolve(Math.max(0, ...state.__longTasks.filter((task) => task.start >= state.__connectAt).map((task) => task.duration)));
      }))));
      test.info().annotations.push({ type: "longest task after Connect", description: `${Math.round(longestTask)} ms` });
      expect(longestTask).toBeLessThan(1000);
      // The page answers at once: the Schema view, which draws models and not records, opens.
      await page.getByRole("tab", { name: "Schema", exact: true }).click();
      await expect(graphCanvas(page)).toBeVisible();
      await expect(budgetPanel(page)).toHaveCount(0);
      await page.getByRole("tab", { name: "Data", exact: true }).click();
      await expect(panel).toBeVisible();
      await expect(anyCanvas(page)).toHaveCount(0);
    });
  }

  test("every way on can be reached and used from the keyboard", async ({ page }) => {
    const { full } = await connectTo(page, { records: BIG, limit: BIG });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    const focusForm = panel.getByRole("form", { name: "Focus on one record" });
    const limitForm = panel.getByRole("form", { name: "Load fewer records" });

    await panel.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "2D" }).focus();
    for (const next of [
      panel.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }),
      panel.getByRole("button", { name: "Refresh snapshot" }),
      focusForm.getByLabel("Model"),
      focusForm.getByLabel("Record name or id"),
      // Focus is disabled until a record is named, so it is passed over here.
      limitForm.getByLabel("Records per model"),
      limitForm.getByRole("button", { name: "Reload" }),
      panel.getByRole("button", { name: "Draw anyway" })
    ]) {
      await page.keyboard.press("Tab");
      await expect(next).toBeFocused();
    }

    // Naming a record by its name and pressing Enter opens the focus view on it.
    const ticket = full.nodes.find((node) => node.label === "Ticket 3")!;
    await focusForm.getByLabel("Record name or id").focus();
    await page.keyboard.type("ticket 3");
    await page.keyboard.press("Tab");
    await expect(focusForm.getByRole("button", { name: "Focus" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("focus-3d")).toHaveAttribute("data-focus-root", `Ticket:${ticket.id}`, { timeout: LAYOUT_TIMEOUT_MS });
  });

  test("Draw anyway draws, and is remembered for the connection only", async ({ page }) => {
    const records = DRAWING_BUDGET_2D + 40;
    await connectTo(page, { records, limit: records, layout: "grid" });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    await expect(panel).toHaveAttribute("data-records", String(records));
    const keysBefore = await page.evaluate(() => Object.keys(localStorage).sort());
    const valuesBefore = await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort()));

    await panel.getByRole("button", { name: "Draw anyway" }).click();
    await drawn2d(page, records);
    await expect(panel).toHaveCount(0);
    expect((await renderedGraph(page)).paintedPixels).toBeGreaterThan(0);
    // Nothing about the choice is stored.
    expect(await page.evaluate(() => Object.keys(localStorage).sort())).toEqual(keysBefore);
    expect(await page.evaluate(() => JSON.stringify(Object.entries(localStorage).sort()))).toBe(valuesBefore);

    // The same connection draws again without asking: a refresh, here.
    await page.getByRole("button", { name: "Refresh snapshot" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Snapshot refreshed" })).toBeVisible();
    await drawn2d(page, records);
    await expect(panel).toHaveCount(0);

    // A new connection asks again.
    await page.getByRole("button", { name: "Disconnect", exact: true }).click();
    await expect(page.getByText("Not connected.", { exact: true })).toBeVisible();
    await connect(page);
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);

    // So does a new page.
    await panel.getByRole("button", { name: "Draw anyway" }).click();
    await drawn2d(page, records);
    await page.reload();
    await connect(page);
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);
  });

  test("lowering the limit reloads under the budget and draws, and leaves the stored profile alone", async ({ page }) => {
    const { full, limits } = await connectTo(page, { records: BIG, limit: BIG, layout: "grid" });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    const limitForm = panel.getByRole("form", { name: "Load fewer records" });
    await expect(limitForm).toContainText(`Each model loads up to ${NUMBER.format(BIG)} records now.`);

    // The limit offered is the largest that fits the budget.
    const offered = suggestedLimit(modelCounts(full.nodes), DRAWING_BUDGET_2D, BIG);
    const loaded = loadedAt(BIG, offered);
    expect(loaded).toBeLessThanOrEqual(DRAWING_BUDGET_2D);
    expect(loadedAt(BIG, offered + 1)).toBeGreaterThan(DRAWING_BUDGET_2D);
    await expect(limitForm.getByLabel("Records per model")).toHaveValue(String(offered));

    await limitForm.getByRole("button", { name: "Reload" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Snapshot refreshed" })).toBeVisible();
    await drawn2d(page, loaded);
    await expect(panel).toHaveCount(0);
    expect(limits).toEqual([BIG, offered]);
    await expect(page.locator(".status-item")).toContainText(`${loaded} nodes / ${boundedSnapshot(full, offered).edges.length} edges / limit ${offered}`);

    // The connection now uses the new limit; the stored profile still has its own.
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await expect(dialog.getByLabel("Limit", { exact: true })).toHaveValue(String(offered));
    expect(await storedLimits(page)).toEqual([BIG]);
    await dialog.getByRole("button", { name: "Close connection settings" }).click();

    // Connecting again from the same page uses it again.
    await page.getByRole("button", { name: "Disconnect", exact: true }).click();
    await expect(page.getByText("Not connected.", { exact: true })).toBeVisible();
    await connect(page);
    await drawn2d(page, loaded);
    await expect(panel).toHaveCount(0);
    expect(limits).toEqual([BIG, offered, offered]);
  });

  test("a limit that is still too many asks again", async ({ page }) => {
    const { limits } = await connectTo(page, { records: BIG, limit: BIG });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    const tooMany = Math.max(DRAWING_BUDGET_2D, DRAWING_BUDGET_3D) + 1;
    const limitForm = panel.getByRole("form", { name: "Load fewer records" });
    await limitForm.getByLabel("Records per model").fill(String(tooMany));
    await limitForm.getByRole("button", { name: "Reload" }).click();
    await expect(panel).toHaveAttribute("data-limit", String(tooMany));
    await expect(panel).toHaveAttribute("data-records", String(loadedAt(BIG, tooMany)));
    await expect(anyCanvas(page)).toHaveCount(0);
    expect(limits).toEqual([BIG, tooMany]);
    // Not a number, or out of range: there is nothing to reload with.
    for (const unusable of ["", "0", "2.5", "25001"]) {
      await limitForm.getByLabel("Records per model").fill(unusable);
      await expect(limitForm.getByRole("button", { name: "Reload" })).toBeDisabled();
    }
  });

  test("a workspace under the budget is drawn at once, as it always was", async ({ page }) => {
    const records = Math.min(200, DRAWING_BUDGET_2D);
    const { limits } = await connectTo(page, { records, limit: 300 });
    await drawn2d(page, records);
    await expect(budgetPanel(page)).toHaveCount(0);
    expect((await renderedGraph(page)).nodes).toHaveLength(records);
    expect(limits).toEqual([300]);

    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    await drawn3d(page, records);
    await expect(budgetPanel(page)).toHaveCount(0);
  });

  test("a snapshot exactly at the budget is drawn", async ({ page }) => {
    await connectTo(page, { records: DRAWING_BUDGET_2D, limit: DRAWING_BUDGET_2D, layout: "grid" });
    await drawn2d(page, DRAWING_BUDGET_2D);
    await expect(budgetPanel(page)).toHaveCount(0);
  });

  test("Refresh and a 2D/3D switch keep the guard", async ({ page }) => {
    const { limits } = await connectTo(page, { records: BIG, limit: BIG });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();

    await panel.getByRole("button", { name: "Refresh snapshot" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Snapshot refreshed" })).toBeVisible();
    expect(limits).toEqual([BIG, BIG]);
    await expect(panel).toBeVisible();
    await expect(panel).toHaveAttribute("data-records", String(BIG));
    await expect(anyCanvas(page)).toHaveCount(0);

    const dimension = panel.getByRole("group", { name: "View dimension" });
    await dimension.getByRole("button", { name: "3D" }).click();
    await expect(dimension.getByRole("button", { name: "3D" })).toHaveAttribute("aria-pressed", "true");
    await expect(panel).toHaveAttribute("data-budget", String(DRAWING_BUDGET_3D));
    await expect(panel.locator(".drawing-budget-summary")).toContainText("The 3D view draws up to");
    await expect(anyCanvas(page)).toHaveCount(0);

    await panel.getByRole("button", { name: "Refresh snapshot" }).click();
    await expect.poll(() => limits.length).toBe(3);
    await expect(panel.getByRole("button", { name: "Refresh snapshot" })).toBeEnabled();
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);

    await dimension.getByRole("button", { name: "2D" }).click();
    await expect(dimension.getByRole("button", { name: "2D" })).toHaveAttribute("aria-pressed", "true");
    await expect(panel).toHaveAttribute("data-budget", String(DRAWING_BUDGET_2D));
    await expect(anyCanvas(page)).toHaveCount(0);
  });

  test("a snapshot between the two budgets is drawn only by the view that has room for it", async ({ page }) => {
    test.skip(DRAWING_BUDGET_2D === DRAWING_BUDGET_3D, "the two views share one budget");
    const [smaller, larger] = DRAWING_BUDGET_2D < DRAWING_BUDGET_3D ? (["2d", "3d"] as const) : (["3d", "2d"] as const);
    const records = Math.min(drawingBudget(larger), drawingBudget(smaller) + 60);
    await connectTo(page, { records, limit: records, dimension: smaller, layout: "grid" });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    await expect(panel).toHaveAttribute("data-budget", String(drawingBudget(smaller)));
    // The choice says the other view has room, and only then.
    await expect(panel.locator(".drawing-budget-other")).toHaveText(
      `The ${larger.toUpperCase()} view draws up to ${NUMBER.format(drawingBudget(larger))}, so it can show these. Switch with the ${larger.toUpperCase()} button above.`
    );

    await panel.getByRole("group", { name: "View dimension" }).getByRole("button", { name: larger.toUpperCase() }).click();
    // The 3D scene holding every record is the whole of the point here. Its layout is not
    // waited for: settling a thousand records drawn in software takes most of a minute.
    if (larger === "3d") await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-node-count", String(records), { timeout: DRAW_3D_TIMEOUT_MS });
    else await drawn2d(page, records);
    await expect(panel).toHaveCount(0);

    // A scene this size drawn in software holds the page for seconds at a time, so the page
    // is given as long to answer the switch back as it was to draw.
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: smaller.toUpperCase() }).click();
    await expect(panel).toBeVisible({ timeout: DRAW_3D_TIMEOUT_MS });
    await expect(anyCanvas(page)).toHaveCount(0, { timeout: DRAW_3D_TIMEOUT_MS });
  });

  test("switching layout, view and tab keeps the guard, and so does leaving the focus view", async ({ page }) => {
    const { full } = await connectTo(page, { records: BIG, limit: BIG });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();

    // The Design tab's preview draws the same records, so it shows the same choice.
    await page.getByRole("tab", { name: "Design", exact: true }).click();
    const design = page.getByRole("region", { name: "Visual Design Space" });
    await expect(design).toBeVisible();
    await expect(panel).toBeVisible();
    await expect(panel.getByRole("group", { name: "View dimension" })).toHaveCount(0);
    await expect(anyCanvas(page)).toHaveCount(0);
    const layout = design.getByRole("region", { name: "Layout Mode" });
    for (const mode of ["Container/map", "Ordered bands", "Edge-network"]) {
      await layout.getByRole("button", { name: mode }).click();
      await expect(layout.getByRole("button", { name: mode })).toHaveClass(/active/);
      await expect(panel).toBeVisible();
      await expect(anyCanvas(page)).toHaveCount(0);
    }
    for (const style of ["grid", "circle", "hierarchy", "groups", "force"]) {
      await layout.getByLabel("Layout style").selectOption(style);
      await expect(layout.getByLabel("Layout style")).toHaveValue(style);
      await expect(panel).toBeVisible();
      await expect(anyCanvas(page)).toHaveCount(0);
    }
    // Ordered bands with a model and a field chosen, and status lanes with them.
    await layout.getByRole("button", { name: "Ordered bands" }).click();
    const bands = design.getByRole("region", { name: "Ordered Bands" });
    await bands.getByLabel("Band model").selectOption("Ticket");
    await bands.getByLabel("Order bands by").selectOption("status");
    await expect(bands.getByLabel("Order bands by")).toHaveValue("status");
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);

    // The Schema tab draws models, not records: it is not held to the budget.
    await page.getByRole("tab", { name: "Schema", exact: true }).click();
    await expect(budgetPanel(page)).toHaveCount(0);
    expect((await renderedGraph(page)).nodes).toHaveLength(full.nodeModels.length);

    // Back on the Data tab the choice is there again, with the bands layout still chosen.
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);

    // The focus view is not held to the budget either. Leaving it returns to the choice.
    const team = full.nodes.find((node) => node.model === "Team")!;
    const focusForm = panel.getByRole("form", { name: "Focus on one record" });
    await focusForm.getByLabel("Model").selectOption("Team");
    await focusForm.getByLabel("Record name or id").fill(team.id);
    await focusForm.getByRole("button", { name: "Focus" }).click();
    const focus = page.getByTestId("focus-3d");
    await expect(focus).toHaveAttribute("data-focus-root", `Team:${team.id}`, { timeout: LAYOUT_TIMEOUT_MS });
    await focusAtRest(page);
    await expect(panel).toBeHidden();
    await page.getByRole("button", { name: "Clear focus" }).first().click();
    await expect(focus).toHaveCount(0);
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);

    // The same from the query bar's own focus entry, left with Escape.
    const entry = page.getByRole("form", { name: "Focus on a record" });
    await entry.getByLabel("Focus model").selectOption("Team");
    await entry.getByLabel("Record id").fill(team.id);
    await entry.getByRole("button", { name: "Focus" }).click();
    await expect(focus).toHaveAttribute("data-focus-root", `Team:${team.id}`, { timeout: LAYOUT_TIMEOUT_MS });
    await focusAtRest(page);
    await page.keyboard.press("Escape");
    await expect(focus).toHaveCount(0);
    await expect(panel).toBeVisible();
    await expect(anyCanvas(page)).toHaveCount(0);
  });

  test("a filter that brings the records under the budget draws them, and clearing it asks again", async ({ page }) => {
    const { full } = await connectTo(page, { records: BIG, limit: BIG });
    const panel = budgetPanel(page);
    await expect(panel).toBeVisible();
    const teams = full.nodes.filter((node) => node.model === "Team").length;
    expect(teams).toBeLessThanOrEqual(DRAWING_BUDGET_2D);
    const queryBar = page.getByRole("region", { name: "Data query and filter" });
    await queryBar.getByRole("combobox", { name: "Model", exact: true }).selectOption("Team");
    await drawn2d(page, teams);
    await expect(panel).toHaveCount(0);
    await queryBar.getByRole("button", { name: "Clear", exact: true }).click();
    await expect(panel).toBeVisible();
    await expect(panel).toHaveAttribute("data-records", String(BIG));
    await expect(anyCanvas(page)).toHaveCount(0);
  });

  test("a stored profile's own limit is the one used, and is never rewritten", async ({ page }) => {
    const { limits } = await connectTo(page, { records: BIG, limit: 150 });
    const loaded = loadedAt(BIG, 150);
    await expect(page.locator(".status-item")).toContainText(`${loaded} nodes`);
    await expect(page.locator(".status-item")).toContainText("limit 150");
    expect(limits).toEqual([150]);
    expect(await storedLimits(page)).toEqual([150]);
    // Whether that draws is the budget's business, as for any snapshot.
    if (loaded > DRAWING_BUDGET_2D) {
      await expect(budgetPanel(page)).toHaveAttribute("data-limit", "150");
      await budgetPanel(page).getByRole("button", { name: "Refresh snapshot" }).click();
    } else {
      await drawn2d(page, loaded);
      await page.getByRole("button", { name: "Refresh snapshot" }).click();
    }
    await expect(page.getByRole("status").filter({ hasText: "Snapshot refreshed" })).toBeVisible();
    expect(limits).toEqual([150, 150]);
    expect(await storedLimits(page)).toEqual([150]);

    // A reload reads the same stored limit back.
    await page.reload();
    await page.getByRole("button", { name: "Change connection" }).click();
    await expect(page.getByRole("dialog", { name: "Connection settings" }).getByLabel("Limit", { exact: true })).toHaveValue("150");
    expect(await storedLimits(page)).toEqual([150]);
  });

  test("a connection with no stored limit starts at 300 per model", async ({ page }) => {
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    // The built-in fixture is far under the budget: it is drawn, as before.
    expect((await renderedGraph(page)).nodes).toHaveLength(fixtureSnapshot.nodes.length);
    await expect(budgetPanel(page)).toHaveCount(0);
    await expect(page.locator(".status-item")).toContainText("limit 300");
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await expect(dialog.getByLabel("Limit", { exact: true })).toHaveValue("300");
    await dialog.getByRole("button", { name: "New profile", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "New profile created" })).toBeVisible();
    await expect(dialog.getByLabel("Limit", { exact: true })).toHaveValue("300");
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`the choice fits the page at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await connectTo(page, { records: BIG, limit: BIG });
      const panel = budgetPanel(page);
      await expect(panel).toBeVisible();
      const body = panel.locator(".drawing-budget-body");

      // Nothing runs off either side of the panel.
      expect(await body.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
      const panelBox = (await panel.boundingBox())!;
      const controls = panel.locator("button, input, select, h2, h3, li, p");
      for (const box of await controls.evaluateAll((elements) => elements.map((element) => {
        const rect = element.getBoundingClientRect();
        return { left: rect.left, right: rect.right, width: rect.width };
      }))) {
        expect(box.width).toBeGreaterThan(0);
        expect(box.left).toBeGreaterThanOrEqual(panelBox.x - 0.5);
        expect(box.right).toBeLessThanOrEqual(panelBox.x + panelBox.width + 0.5);
      }

      // The heading is clear of the toolbar above it.
      const heading = (await panel.getByRole("heading", { level: 2 }).boundingBox())!;
      const toolbar = (await panel.locator(".graph-toolbar").boundingBox())!;
      expect(heading.y).toBeGreaterThanOrEqual(toolbar.y + toolbar.height);

      // Side by side on a wide page, one under another on a narrow one.
      const choices = await panel.locator(".drawing-budget-choice").evaluateAll((elements) => elements.map((element) => {
        const rect = element.getBoundingClientRect();
        return { top: rect.top, left: rect.left, bottom: rect.bottom };
      }));
      expect(choices).toHaveLength(3);
      if (viewport.width > 1000) {
        expect(new Set(choices.map((choice) => Math.round(choice.top))).size).toBe(1);
        expect(choices[0].left).toBeLessThan(choices[1].left);
        expect(choices[1].left).toBeLessThan(choices[2].left);
      } else {
        expect(new Set(choices.map((choice) => Math.round(choice.left))).size).toBe(1);
        expect(choices[1].top).toBeGreaterThanOrEqual(choices[0].bottom);
        expect(choices[2].top).toBeGreaterThanOrEqual(choices[1].bottom);
      }

      // The "Connected" notice goes away by itself; the picture is taken without it.
      await expect(page.getByRole("status").filter({ hasText: "Connected" })).toHaveCount(0);
      await page.screenshot({ path: `test-results/drawing-budget-${viewport.width}.png`, fullPage: true });

      // Every control can be brought into view and used, the last one included.
      const drawAnyway = panel.getByRole("button", { name: "Draw anyway" });
      await drawAnyway.scrollIntoViewIfNeeded();
      await expect(drawAnyway).toBeInViewport({ ratio: 1 });
      await panel.getByRole("form", { name: "Load fewer records" }).getByRole("button", { name: "Reload" }).scrollIntoViewIfNeeded();
      await expect(panel.getByRole("form", { name: "Load fewer records" }).getByRole("button", { name: "Reload" })).toBeInViewport({ ratio: 1 });
    });
  }
});
