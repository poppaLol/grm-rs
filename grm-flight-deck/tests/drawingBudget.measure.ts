// Measures what the drawing budget is set from: how long the browser's main thread is held
// while a snapshot of a given size is laid out and first drawn, in 2D and in 3D. It is not part
// of the test suite. Run it with `npm run measure:drawing-budget`; it prints one line per size.
//
// MEASURE_SIZES (comma-separated record counts), MEASURE_DIMENSIONS ("2d", "3d" or "2d,3d") and
// MEASURE_LINKS_PER_RECORD change what is measured.

import { expect, test } from "@playwright/test";
import { RENDER_DIMENSION_STORAGE_KEY } from "../src/DimensionToggle";
import { drawingBudget } from "../src/drawingBudget";
import { STORE_STORAGE_KEY } from "../src/graphStore";
import { largeWorkspace, serveLargeWorkspace, storedServiceProfile } from "./largeFixture";

const SIZES = (process.env.MEASURE_SIZES ?? "250,500,1000,1500,2000,3000,5000").split(",").map(Number);
const DIMENSIONS = (process.env.MEASURE_DIMENSIONS ?? "2d,3d").split(",").filter((value): value is "2d" | "3d" => value === "2d" || value === "3d");
const LINKS_PER_RECORD = Number(process.env.MEASURE_LINKS_PER_RECORD ?? 1.72);
const SETTLE_TIMEOUT_MS = 300_000;

test.describe.configure({ timeout: 600_000 });

for (const dimension of DIMENSIONS) {
  for (const records of SIZES) {
    test(`${dimension} ${records} records`, async ({ page }) => {
      const full = largeWorkspace(records, LINKS_PER_RECORD);
      await serveLargeWorkspace(page, full);
      await page.addInitScript(([storeKey, store, dimensionKey, value]) => {
        localStorage.setItem(storeKey, store);
        localStorage.setItem(dimensionKey, value);
        const tasks: { start: number; duration: number }[] = [];
        (window as unknown as { __longTasks: typeof tasks }).__longTasks = tasks;
        new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) tasks.push({ start: entry.startTime, duration: entry.duration });
        }).observe({ type: "longtask", buffered: true });
      }, [STORE_STORAGE_KEY, JSON.stringify(storedServiceProfile(full.workspace, 25000)), RENDER_DIMENSION_STORAGE_KEY, dimension] as const);
      await page.goto("/");
      const connect = page.getByRole("button", { name: "Connect", exact: true });
      await expect(connect).toBeEnabled();
      // Long tasks are reported late, so those of loading the page are told apart by when they began.
      const connectAt = await page.evaluate(() => performance.now());
      const started = Date.now();
      await connect.click();
      // Over the budget the app asks first; the measurement is of drawing it all.
      const drawAnyway = page.getByRole("button", { name: "Draw anyway" });
      await expect(page.getByText(/service snapshot:/i)).toBeVisible({ timeout: SETTLE_TIMEOUT_MS });
      if (full.nodes.length > drawingBudget(dimension)) await drawAnyway.click();
      if (dimension === "3d") {
        // The scene says "settled" while it is still empty, so the records are waited for first.
        await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-node-count", String(full.nodes.length), { timeout: SETTLE_TIMEOUT_MS });
        await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-layout", "settled", { timeout: SETTLE_TIMEOUT_MS });
      } else {
        await page.waitForFunction(() => {
          const element = document.querySelector(".graph-canvas") as (HTMLElement & { _cyreg?: { cy?: { destroyed(): boolean } } }) | null;
          return element?._cyreg?.cy && !element._cyreg.cy.destroyed() && !document.querySelector(".rendering-overlay");
        }, undefined, { timeout: SETTLE_TIMEOUT_MS });
      }
      const elapsed = Date.now() - started;
      // Two more frames, so the first draw after the layout is counted.
      await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
      const tasks = (await page.evaluate(() => (window as unknown as { __longTasks: { start: number; duration: number }[] }).__longTasks))
        .filter((task) => task.start >= connectAt).map((task) => task.duration);
      const longest = Math.round(Math.max(0, ...tasks));
      const blocked = Math.round(tasks.reduce((total, task) => total + Math.max(0, task - 50), 0));
      console.log(`MEASURE ${dimension} records=${full.nodes.length} links=${full.edges.length} longest_task_ms=${longest} total_blocking_ms=${blocked} long_tasks=${tasks.length} settled_after_ms=${elapsed}`);
    });
  }
}
