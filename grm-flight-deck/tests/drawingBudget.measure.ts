// Measures what the drawing budget is set from: how long the browser's main thread is held
// while a snapshot of a given size is laid out and first drawn, in 2D and in 3D. It is not part
// of the test suite. Run it with `npm run measure:drawing-budget`; it prints one line per size.
//
// MEASURE_SIZES (comma-separated record counts), MEASURE_DIMENSIONS ("2d", "3d" or "2d,3d") and
// MEASURE_LINKS_PER_RECORD change what is measured. MEASURE_LAYOUT stores a 2D layout style for
// the workspace before the app starts ("models", "groups", "hierarchy", "circle" or "grid"), as
// choosing it in the app would; without it the 2D view opens in whatever it would by itself.
// MEASURE_FORCE=1 chooses the force layout once the view has opened, as the Layout control
// does, and measures from that choice: a stored "force" is not run on a large snapshot.
// MEASURE_OVERLAY is a JSON object of other stored Design settings for the workspace, such as
// {"layout":{"mode":"bands"},"bands":{"model":"Ticket","field":"status"}}.
// MEASURE_SHOT=1 saves a picture of each run under test-results/measure.
//
// In 2D it also reports how long a frame takes while the drawn graph is panned and zoomed.

import { expect, test } from "@playwright/test";
import { RENDER_DIMENSION_STORAGE_KEY } from "../src/DimensionToggle";
import { drawingBudget } from "../src/drawingBudget";
import { STORE_STORAGE_KEY } from "../src/graphStore";
import { emptyVisualProjectionOverlay, VISUAL_OVERLAY_STORAGE_KEY, visualProjectionOverlayKey } from "../src/projectionOverlay";
import { largeWorkspace, serveLargeWorkspace, storedServiceProfile } from "./largeFixture";

const SIZES = (process.env.MEASURE_SIZES ?? "250,500,1000,1500,2000,3000,5000").split(",").map(Number);
const DIMENSIONS = (process.env.MEASURE_DIMENSIONS ?? "2d,3d").split(",").filter((value): value is "2d" | "3d" => value === "2d" || value === "3d");
const LINKS_PER_RECORD = Number(process.env.MEASURE_LINKS_PER_RECORD ?? 1.72);
const LAYOUT = process.env.MEASURE_LAYOUT ?? "";
const FORCE = process.env.MEASURE_FORCE === "1";
const OVERLAY = JSON.parse(process.env.MEASURE_OVERLAY ?? "{}") as { layout?: Record<string, string> };
const STORED = Boolean(LAYOUT) || Object.keys(OVERLAY).length > 0;
const NAME = FORCE ? "force" : LAYOUT || OVERLAY.layout?.mode || "";
const SETTLE_TIMEOUT_MS = 300_000;

test.describe.configure({ timeout: 600_000 });

for (const dimension of DIMENSIONS) {
  for (const records of SIZES) {
    test(`${dimension} ${records} records`, async ({ page }) => {
      const full = largeWorkspace(records, LINKS_PER_RECORD);
      await serveLargeWorkspace(page, full);
      const profile = storedServiceProfile(full.workspace, 25000);
      const overlay = STORED
        ? JSON.stringify({
            [visualProjectionOverlayKey(profile.selectedProfileId, full.workspace)]: {
              ...emptyVisualProjectionOverlay(profile.selectedProfileId, full.workspace),
              ...OVERLAY,
              layout: { ...OVERLAY.layout, ...(LAYOUT ? { style: LAYOUT } : {}) }
            }
          })
        : null;
      await page.addInitScript(([storeKey, store, dimensionKey, value, overlayKey, storedOverlay]) => {
        localStorage.setItem(storeKey, store);
        localStorage.setItem(dimensionKey, value);
        if (storedOverlay !== null) localStorage.setItem(overlayKey, storedOverlay);
        const tasks: { start: number; duration: number }[] = [];
        (window as unknown as { __longTasks: typeof tasks }).__longTasks = tasks;
        new PerformanceObserver((list) => {
          for (const entry of list.getEntries()) tasks.push({ start: entry.startTime, duration: entry.duration });
        }).observe({ type: "longtask", buffered: true });
      }, [STORE_STORAGE_KEY, JSON.stringify(profile), RENDER_DIMENSION_STORAGE_KEY, dimension, VISUAL_OVERLAY_STORAGE_KEY, overlay] as const);
      await page.goto("/");
      const connect = page.getByRole("button", { name: "Connect", exact: true });
      await expect(connect).toBeEnabled();
      // Long tasks are reported late, so those of loading the page are told apart by when they began.
      let connectAt = await page.evaluate(() => performance.now());
      let started = Date.now();
      await connect.click();
      // Connecting lands on the Summary page and loads no records: the measurement starts when
      // the Data tab is opened, which is when they are loaded and drawn.
      await expect(page.getByTestId("workspace-summary")).toHaveAttribute("data-state", "ready", { timeout: SETTLE_TIMEOUT_MS });
      connectAt = await page.evaluate(() => performance.now());
      started = Date.now();
      await page.getByRole("tab", { name: "Data", exact: true }).click();
      // Over the budget the app asks first; the measurement is of drawing it all.
      const drawAnyway = page.getByRole("button", { name: "Draw anyway" });
      await expect(page.getByText(/service snapshot:/i)).toBeVisible({ timeout: SETTLE_TIMEOUT_MS });
      if (full.nodes.length > drawingBudget(dimension)) await drawAnyway.click();
      if (dimension === "3d") {
        // The scene says "settled" while it is still empty, so the records are waited for first.
        await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-node-count", String(full.nodes.length), { timeout: SETTLE_TIMEOUT_MS });
        await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-layout", "settled", { timeout: SETTLE_TIMEOUT_MS });
      } else {
        const drawn = () => page.waitForFunction(() => {
          const element = document.querySelector(".graph-canvas") as (HTMLElement & { _cyreg?: { cy?: { destroyed(): boolean } } }) | null;
          return element?._cyreg?.cy && !element._cyreg.cy.destroyed() && !document.querySelector(".rendering-overlay");
        }, undefined, { timeout: SETTLE_TIMEOUT_MS });
        await drawn();
        const canvas = page.getByTestId("graph-2d");
        // Under the threshold the view opened in the force layout, and that is the measurement.
        if (FORCE && await canvas.getAttribute("data-layout-mode") !== "force") {
          const generation = Number(await canvas.getAttribute("data-layout-generation") ?? 0);
          connectAt = await page.evaluate(() => performance.now());
          started = Date.now();
          await page.getByRole("combobox", { name: "Layout", exact: true }).selectOption("force");
          await expect.poll(async () => Number(await canvas.getAttribute("data-layout-generation") ?? 0), { timeout: SETTLE_TIMEOUT_MS }).toBeGreaterThan(generation);
          await expect(canvas).toHaveAttribute("data-layout-mode", "force");
          await drawn();
        }
      }
      const elapsed = Date.now() - started;
      // Two more frames, so the first draw after the layout is counted.
      await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
      const tasks = (await page.evaluate(() => (window as unknown as { __longTasks: { start: number; duration: number }[] }).__longTasks))
        .filter((task) => task.start >= connectAt).map((task) => task.duration);
      const longest = Math.round(Math.max(0, ...tasks));
      const blocked = Math.round(tasks.reduce((total, task) => total + Math.max(0, task - 50), 0));
      let frames = "";
      let layout = "";
      if (dimension === "2d") {
        layout = ` layout=${await page.getByTestId("graph-2d").getAttribute("data-layout-mode")}`;
        // Pan and zoom by turns for 24 frames, and time each: what moving about the graph costs.
        const times = await page.getByTestId("graph-2d").evaluate((element) => new Promise<number[]>((resolve) => {
          const cy = (element as unknown as { _cyreg: { cy: { panBy(by: { x: number; y: number }): void; zoom(): number; zoom(level: number): void } } })._cyreg.cy;
          const seen: number[] = [];
          let last = performance.now();
          const tick = () => {
            const now = performance.now();
            seen.push(now - last);
            last = now;
            if (seen.length > 24) { resolve(seen.slice(1)); return; }
            if (seen.length % 2) cy.panBy({ x: 12, y: 6 });
            else cy.zoom(cy.zoom() * 1.03);
            requestAnimationFrame(tick);
          };
          requestAnimationFrame(tick);
        }));
        frames = ` pan_zoom_frame_mean_ms=${Math.round(times.reduce((total, time) => total + time, 0) / times.length)} pan_zoom_frame_max_ms=${Math.round(Math.max(...times))}`;
      }
      if (process.env.MEASURE_SHOT === "1") await page.screenshot({ path: `test-results/measure/shot-${dimension}-${NAME || "default"}-${records}.png` });
      console.log(`MEASURE ${dimension}${layout} records=${full.nodes.length} links=${full.edges.length} longest_task_ms=${longest} total_blocking_ms=${blocked} long_tasks=${tasks.length} settled_after_ms=${elapsed}${frames}`);
    });
  }
}
