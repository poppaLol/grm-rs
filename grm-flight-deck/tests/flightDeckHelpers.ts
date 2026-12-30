// What the browser specs share: the hooks they wait on, and how the page's errors are collected.
// Nothing here sleeps: every wait is on state the app exposes.

import { expect, type Locator, type Page } from "@playwright/test";
import type { Core } from "cytoscape";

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
