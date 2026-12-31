// What the browser specs share: the hooks they wait on, and how the page's errors are collected.
// Nothing here sleeps: every wait is on state the app exposes.

import { expect, type Locator, type Page } from "@playwright/test";
import type { Core } from "cytoscape";
import { RENDER_DIMENSION_STORAGE_KEY } from "../src/DimensionToggle";
import { emptyVisualProjectionOverlay, VISUAL_OVERLAY_STORAGE_KEY, visualProjectionOverlayKey } from "../src/projectionOverlay";
import { largeWorkspace, serveLargeWorkspace, storedServiceProfile } from "./largeFixture";

export const STORE_STORAGE_KEY = "grm-flight-deck.graph-store.v1";

// The 3D force layout runs for four seconds of wall time before it settles, and WebGL is drawn
// in software on CI, so settling gets a generous limit and the 3D tests a longer one than the
// 30s default: several of them rebuild the scene three times.
export const LAYOUT_TIMEOUT_MS = 30_000;
export const TEST_3D_TIMEOUT_MS = 120_000;

export const pageErrors = new WeakMap<Page, string[]>();

export function collectUnexpectedBrowserErrors(page: Page) {
  const errors: string[] = [];
  pageErrors.set(page, errors);
  page.on("console", (message) => {
    if (message.type() === "error" && !message.text().includes("Failed to load resource: the server responded with a status of 404")) {
      errors.push(message.text());
    }
  });
  page.on("pageerror", (error) => {
    errors.push(error.message);
  });
}

// The 3D graph says when its force layout has stopped and the camera fit has started. Waiting
// for that, not for the "Rendering" overlay to be absent, cannot pass before the layout began.
export async function layoutSettled3d(page: Page) {
  await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-layout", "settled", { timeout: LAYOUT_TIMEOUT_MS });
  await expect(page.locator(".rendering-overlay")).toHaveCount(0);
}

// Does something that rebuilds the 3D scene, then waits for the rebuilt layout to settle.
export async function layoutRebuilt3d(page: Page, change: () => Promise<unknown>) {
  const canvas = page.getByTestId("graph-3d");
  const before = Number(await canvas.getAttribute("data-layout-generation") ?? 0);
  await change();
  await expect.poll(async () => Number(await canvas.getAttribute("data-layout-generation") ?? 0), { timeout: LAYOUT_TIMEOUT_MS }).toBeGreaterThan(before);
  await layoutSettled3d(page);
}

// Resolves once the camera of a 3D view has not moved for several animation frames in a row.
// Camera moves are timed tweens started synchronously by the action that causes them, so this
// waits for exactly as long as the move takes, however slowly frames are being drawn.
export async function cameraAtRest(canvas: Locator, hook: "__flightDeck3d" | "__flightDeckFocus" = "__flightDeck3d") {
  await canvas.evaluate((element, name) => new Promise<void>((resolve) => {
    type Vec = { x: number; y: number; z: number };
    const graph = (element as unknown as Record<string, { camera(): { position: Vec }; controls(): { target?: Vec } }>)[name];
    let last = "";
    let still = 0;
    const tick = () => {
      const position = graph.camera().position;
      const target = graph.controls().target ?? { x: 0, y: 0, z: 0 };
      const now = [position.x, position.y, position.z, target.x, target.y, target.z].map((value) => value.toFixed(3)).join(",");
      still = now === last ? still + 1 : 0;
      last = now;
      if (still >= 5) resolve();
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }), hook);
}

// A graph canvas (2D, or the focus view) answers a change of its size after the size has held
// still for a moment: the 2D graph is laid out again, the focus view is framed again unless its
// camera was moved by hand. It says so with data-size ("settling", then "settled") and counts
// each answer in data-size-generation, whether or not it had anything to do. This makes a
// change that resizes the canvas, then waits for the answer to the size it ended at.
export async function sizeSettled(canvas: Locator, change: () => Promise<unknown>) {
  const before = Number(await canvas.getAttribute("data-size-generation") ?? 0);
  await change();
  await sizeAtRest(canvas);
  await expect.poll(async () => Number(await canvas.getAttribute("data-size-generation") ?? 0)).toBeGreaterThan(before);
}

// Waits out any change of size the canvas has still to answer. A ResizeObserver reports in the
// frame after the size changed, so two frames are let pass for the last report to be in.
export async function sizeAtRest(canvas: Locator) {
  await canvas.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(canvas).not.toHaveAttribute("data-size", "settling");
}

// The focus view, with any size change answered and its camera no longer moving.
export async function focusAtRest(page: Page) {
  const canvas = page.getByTestId("focus-3d");
  await sizeAtRest(canvas);
  await cameraAtRest(canvas, "__flightDeckFocus");
}

// The 3D views work out what is under the pointer on an animation frame, at most once every
// 50ms, and a click acts on whatever was found last. After moving the mouse, this waits until
// a frame later than that interval has been drawn, so the click lands on what is there now.
export async function pointerResolved(canvas: Locator) {
  await canvas.evaluate(() => new Promise<void>((resolve) => {
    const moved = performance.now();
    let framesAfter = 0;
    const tick = (now: number) => {
      if (now - moved > 60) framesAfter += 1;
      if (framesAfter >= 2) resolve();
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }));
}

export function graphCanvas(page: Page): Locator {
  return page.locator(".graph-canvas canvas").first();
}

export async function renderedGraph(page: Page) {
  await page.waitForFunction(() => {
    const element = document.querySelector(".graph-canvas") as (HTMLElement & { _cyreg?: { cy?: Core } }) | null;
    return element?._cyreg?.cy && !element._cyreg.cy.destroyed() && !document.querySelector(".rendering-overlay");
  });
  return page.locator(".graph-canvas").evaluate((element) => {
    const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
    let paintedPixels = 0;
    for (const canvas of element.querySelectorAll("canvas")) {
      const context = canvas.getContext("2d");
      if (!context) continue;
      const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
      for (let offset = 3; offset < pixels.length; offset += 4) {
        if (pixels[offset] > 0) paintedPixels += 1;
      }
    }
    return {
      nodes: cy.nodes().map((node) => ({
        id: node.id(), label: String(node.data("label")), color: String(node.data("color")),
        parent: node.data("parent") as string | undefined, classes: node.classes(), position: node.renderedPosition(),
        shape: node.style("shape"), width: node.width(), height: node.height(), group: node.data("group"),
        borderColor: node.style("border-color"), borderWidth: Number.parseFloat(node.style("border-width")),
        borderOpacity: Number.parseFloat(node.style("border-opacity")), props: node.data("props")
      })),
      edges: cy.edges().map((edge) => ({
        id: edge.id(), label: String(edge.data("label")), source: edge.source().id(), target: edge.target().id(),
        displayLabel: edge.style("label"), color: edge.data("edgeColor"), width: Number.parseFloat(edge.style("width")),
        lineStyle: edge.style("line-style"), opacity: Number.parseFloat(edge.style("opacity")),
        arrowScale: Number.parseFloat(edge.style("arrow-scale")), props: edge.data("props")
      })),
      paintedPixels
    };
  });
}

// Drawing thousands of records takes a second or two here and longer on a slower runner; the
// limit is a generous one, because the wait is on the graph and not on a clock.
export const DRAW_TIMEOUT_MS = 90_000;

/**
 * Opens the app on a stored profile for a generated workspace of `records` records, served as
 * the gateway would serve it, connects, and opens the Data tab (or with `open: "summary"` stays
 * on the Summary page, where connecting lands). Returns the workspace and the limits the
 * snapshot endpoint was asked for, which grows as the app asks again.
 *
 * `layout` stores the Design tab's layout style for the workspace before the app starts, as
 * choosing it in an earlier session would have.
 */
export async function connectToLargeWorkspace(page: Page, options: { records: number; limit: number; dimension?: "2d" | "3d"; layout?: string; open?: "data" | "summary" }) {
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
  if (options.open === "summary") await connectToSummary(page);
  else await connectService(page);
  return { full, limits };
}

/**
 * Presses Connect, waits for the Summary page (where every workspace opens), then opens the
 * Data tab and waits for the served snapshot. The moment Data is opened is marked for
 * `longestTaskSince`, since that is when the records are loaded and drawn.
 */
export async function connectService(page: Page) {
  await connectToSummary(page);
  await markNow(page);
  await openData(page);
}

/** The Summary page of a connected workspace. */
export function summaryPage(page: Page): Locator {
  return page.getByTestId("workspace-summary");
}

/** Presses Connect and waits for the Summary page of the workspace. Nothing else is opened. */
export async function connectToSummary(page: Page) {
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(summaryPage(page)).toHaveAttribute("data-state", "ready", { timeout: 15_000 });
}

/**
 * Opens the Data tab of a connected workspace and waits for its records. A workspace opens on
 * the Summary page and loads no records until a view that draws them is shown, so a test of
 * the Data view starts here. The status line says what has been read: the summary once
 * connected, the snapshot once the records are in.
 */
export async function openData(page: Page) {
  const status = page.locator(".status-line");
  await expect(status).toContainText(/(fixture|service) (summary|snapshot):/i, { timeout: 15_000 });
  await page.getByRole("tab", { name: "Data", exact: true }).click();
  await expect(status).toContainText(/(fixture|service) snapshot:/i, { timeout: 15_000 });
}

/** Marks this moment: `longestTaskSince` reports on what the page did from here on. */
export async function markNow(page: Page) {
  // Long tasks are reported late, so earlier ones are told apart by when they began.
  await page.evaluate(() => { (window as unknown as { __markedAt: number }).__markedAt = performance.now(); });
}

/**
 * The longest single stretch, in milliseconds, for which the page's main thread was held since
 * the last `markNow` (or `connectService`). For a page opened by `connectToLargeWorkspace`.
 */
export function longestTaskSince(page: Page): Promise<number> {
  // Long tasks are reported a little after they end: two frames on, those just finished are in.
  return page.evaluate(() => new Promise<number>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => {
    const state = window as unknown as { __longTasks: { start: number; duration: number }[]; __markedAt: number };
    resolve(Math.max(0, ...state.__longTasks.filter((task) => task.start >= state.__markedAt).map((task) => task.duration)));
  }))));
}

/** The 2D graph's own element: it carries data-layout-mode and data-layout-generation. */
export function graph2d(page: Page): Locator {
  return page.getByTestId("graph-2d");
}

/** Waits until the 2D graph has laid out and drawn exactly `records` records. */
export async function drawn2d(page: Page, records: number) {
  await page.waitForFunction((expected) => {
    const element = document.querySelector(".graph-canvas") as (HTMLElement & { _cyreg?: { cy?: Core } }) | null;
    const cy = element?._cyreg?.cy;
    return Boolean(cy) && !cy!.destroyed() && !document.querySelector(".rendering-overlay") && cy!.nodes().length === expected;
  }, records, { timeout: DRAW_TIMEOUT_MS });
}

/**
 * Does something that lays the 2D graph out again, then waits for that layout to have been run
 * to its end and drawn. The graph counts its finished layouts in data-layout-generation, so
 * this cannot pass on the layout that was there before.
 */
export async function laidOutAgain2d(page: Page, change: () => Promise<unknown>) {
  const canvas = graph2d(page);
  const before = Number(await canvas.getAttribute("data-layout-generation") ?? 0);
  await change();
  await expect.poll(async () => Number(await canvas.getAttribute("data-layout-generation") ?? 0), { timeout: DRAW_TIMEOUT_MS }).toBeGreaterThan(before);
  await expect(page.locator(".rendering-overlay")).toHaveCount(0, { timeout: DRAW_TIMEOUT_MS });
}
