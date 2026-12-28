import { expect, type Locator, type Page, test } from "@playwright/test";
import type { Core } from "cytoscape";
import { RENDER_DIMENSION_STORAGE_KEY } from "../src/DimensionToggle";
import { fixtureFocusSnapshot, fixtureSecurityAuditStatus, fixtureSecurityStatus, fixtureSnapshot, fixtureVisualProjection } from "../src/fixtures";
import { focusFromSnapshot } from "../src/focusTree";
import { groupByStatus, statusGroup } from "../src/statusGroups";
import {
  SELECTION_PANEL_DEFAULT_WIDTH,
  SELECTION_PANEL_GRAPH_RESERVE,
  SELECTION_PANEL_MAX_WIDTH,
  SELECTION_PANEL_MIN_WIDTH,
  SELECTION_PANEL_WIDTH_STORAGE_KEY
} from "../src/SelectionResizeHandle";
import { schemaFocusResponse } from "../src/schemaFocus";

const STORE_STORAGE_KEY = "grm-flight-deck.graph-store.v1";
const VISUAL_OVERLAY_STORAGE_KEY = "grm-flight-deck.visual-overlays.v1";

// The 3D force layout runs for four seconds of wall time before it settles, and WebGL is drawn
// in software on CI, so settling gets a generous limit and the 3D tests a longer one than the
// 30s default: several of them rebuild the scene three times.
const LAYOUT_TIMEOUT_MS = 30_000;
const TEST_3D_TIMEOUT_MS = 120_000;

const pageErrors = new WeakMap<Page, string[]>();

const SECRET_NEEDLES = [
  "alice",
  "s3cr3t",
  "token=",
  "frag",
  "BEGIN PRIVATE KEY",
  "privateKey",
  "client.key",
  "client.crt",
  "policyTable",
  "fingerprint"
];

test.describe("flight-deck Visual Design Space", () => {
  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "GRM flight-deck" })).toBeVisible();
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  test("loads the default fixture projection in Data mode", async ({ page }) => {
    const workspaceMode = page.getByLabel("Workspace mode");

    await expect(workspaceMode.getByRole("tab", { name: "Data" })).toHaveClass(/active/);
    await expect(page.getByLabel("Data query and filter")).toBeVisible();
    await expect(page.getByRole("complementary", { name: "Schema and projection" })).toHaveCount(0);
    await expect(graphCanvas(page)).toBeVisible();

    await openSchemaMode(page);
    await expect(page.getByRole("region", { name: "Visual projection", exact: true })).toBeVisible();
    await expect(page.getByText("Generated visual guidance; workspace data remains canonical.")).toBeVisible();
    await expect(page.getByText("local_fixture_schema_metadata")).toBeVisible();
    await expect(page.getByText("schema-by-endpoints")).toBeVisible();
  });

  test("keeps schema filter, graph, and sidebar in sync", async ({ page }) => {
    await openSchemaMode(page);
    const panel = schemaPanel(page);
    const filter = page.getByPlaceholder("model, field, or edge direction");

    await expect(panel.getByText("roadmap item", { exact: true })).toBeVisible();
    await expect(panel.getByText("work slice", { exact: true })).toBeVisible();

    await filter.fill("HAS_WORK_SLICE");

    await expect(panel.getByText("roadmap item", { exact: true })).toBeVisible();
    await expect(panel.getByText("work slice", { exact: true })).toBeVisible();
    await expect(panel.getByText("has work slice", { exact: true })).toBeVisible();
    await expect(panel.getByText("security requirement", { exact: true })).toHaveCount(0);
    await expect(graphCanvas(page)).toBeVisible();
    await expect(page.getByRole("textbox", { name: "Schema filter" })).toBeVisible();
  });

  test("collapses and restores the schema panel without leaving the Schema tab", async ({ page }) => {
    await openSchemaMode(page);
    await page.getByRole("button", { name: "Collapse schema panel" }).click();
    await expect(schemaPanel(page)).toHaveCount(0);
    await expect(page.getByRole("tab", { name: "Schema", exact: true })).toHaveAttribute("aria-selected", "true");
    const expand = page.getByRole("button", { name: "Expand schema panel" });
    await expect(expand).toBeVisible();
    await expect(expand.locator("svg")).toHaveCount(1);
    await expand.click();
    await expect(schemaPanel(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "Collapse schema panel" }).locator("svg")).toHaveCount(1);
  });

  test("connection toggle retains its state across tabs and preserves the profile on disconnect", async ({ page }) => {
    const disconnect = page.getByRole("button", { name: "Disconnect", exact: true });
    await expect(disconnect).toHaveAttribute("aria-pressed", "true");
    await openSchemaMode(page);
    await expect(disconnect).toHaveAttribute("aria-pressed", "true");
    await disconnect.click();
    const connect = page.getByRole("button", { name: "Connect", exact: true });
    await expect(connect).toHaveAttribute("aria-pressed", "false");
    await expect(page.getByText("Not connected.", { exact: true })).toBeVisible();
    await expect(page.getByText(/fixture snapshot:/i)).toHaveCount(0);
    await expect(page.getByText("Local workspace", { exact: true })).toBeVisible();
    await connect.click();
    await expect(disconnect).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible();
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`hides and restores node and edge details without a collapsed rail at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await renderedGraph(page);
      for (const id of ["13", "e2"]) {
        await page.locator(".graph-canvas").evaluate((element, itemId) => {
          const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
          cy.getElementById(itemId).emit("tap");
        }, id);
        const details = page.getByRole("complementary", { name: "Selection", exact: true });
        await expect(details).toBeVisible();
        await page.getByRole("button", { name: "Collapse selection details" }).click();
        await expect(details).toHaveCount(0);
        await expect(page.locator(".inspector.collapsed")).toHaveCount(0);
        const expand = page.getByRole("button", { name: "Open selection details" });
        await expect(expand).toBeVisible();
        await expand.click();
        await expect(details).toBeVisible();
        await page.screenshot({ path: `test-results/details-${id}-${viewport.width}.png`, fullPage: true });
        await page.getByRole("button", { name: "Collapse selection details" }).click();
      }
      await openDesignMode(page);
      await renderedGraph(page);
      await page.locator(".graph-canvas").evaluate((element) => {
        const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
        cy.getElementById("13").emit("tap");
      });
      const previewDetails = page.getByRole("complementary", { name: "Selection", exact: true });
      await expect(previewDetails).toBeVisible();
      const graphBox = await page.locator(".graph-shell").boundingBox();
      const detailsBox = await previewDetails.boundingBox();
      if (viewport.width > 1000) expect(detailsBox!.x).toBeGreaterThanOrEqual(graphBox!.x + graphBox!.width);
      else expect(detailsBox!.y).toBeGreaterThanOrEqual(graphBox!.y + graphBox!.height);
      await page.screenshot({ path: `test-results/design-details-${viewport.width}.png`, fullPage: true });
      await page.getByRole("button", { name: "Collapse selection details" }).click();
      await expect(previewDetails).toHaveCount(0);
      await page.getByRole("button", { name: "Open selection details" }).click();
      await expect(previewDetails).toBeVisible();
    });
  }

  test("Design preview layout controls stay in sync and can switch rendering strategy", async ({ page }) => {
    await openDesignMode(page);
    const layout = designSpace(page).getByRole("region", { name: "Layout Mode" });
    const previewLayout = page.getByRole("combobox", { name: "Layout", exact: true });
    await expect(previewLayout).toHaveValue("force");
    for (const style of ["grid", "circle", "hierarchy"]) {
      await previewLayout.selectOption(style);
      await expect(layout.getByLabel("Layout style")).toHaveValue(style);
      await renderedGraph(page);
      await expect(previewLayout).toHaveValue(style);
    }
    await layout.getByLabel("Layout style").selectOption("groups");
    await renderedGraph(page);
    await expect(previewLayout).toHaveValue("groups");
    const containers = designSpace(page).getByRole("region", { name: "Containers" });
    await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
    await containers.getByLabel("Render as").selectOption("region");
    await layout.getByRole("button", { name: "Container/map" }).click();
    await expect(page.getByText("5 regions / 0 collapsed", { exact: true })).toBeVisible();
    await layout.getByRole("button", { name: "Edge-network" }).click();
    await renderedGraph(page);
    await expect(page.getByText("5 regions / 0 collapsed", { exact: true })).toHaveCount(0);
    await expect(previewLayout).toBeEnabled();
  });

  test("manual arrangement marks the layout and survives visual edits and resize", async ({ page }) => {
    await openDesignMode(page);
    await page.getByRole("combobox", { name: "Layout", exact: true }).selectOption("grid");
    const graph = await renderedGraph(page);
    const node = graph.nodes.find((item) => item.id === "13")!;
    const canvas = await page.locator(".graph-canvas").boundingBox();
    await page.mouse.move(canvas!.x + node.position.x, canvas!.y + node.position.y);
    await page.mouse.down();
    await page.mouse.move(canvas!.x + node.position.x + 50, canvas!.y + node.position.y + 30, { steps: 12 });
    await page.mouse.up();
    await expect(page.getByRole("combobox", { name: "Layout", exact: true })).toHaveValue("grid");
    await expect(page.getByLabel("Arrangement moved", { exact: true })).toHaveText("*");
    const position = () => page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      return cy.getElementById("13").position();
    });
    const arranged = await position();
    const nodeSetup = designSpace(page).getByRole("region", { name: "Node Setup" });
    await nodeSetup.getByLabel("Node model").selectOption("RoadmapItem");
    await nodeSetup.getByLabel("Colour").selectOption("flight-deck-amber");
    await renderedGraph(page);
    expect(await position()).toEqual(arranged);
    await page.setViewportSize({ width: 1280, height: 900 });
    await renderedGraph(page);
    expect(await position()).toEqual(arranged);
    await page.screenshot({ path: "test-results/design-manual-arrangement.png", fullPage: true });
    await page.getByRole("button", { name: "Restore automatic layout" }).click();
    await renderedGraph(page);
    await expect(page.getByRole("combobox", { name: "Layout", exact: true })).toHaveValue("grid");
    await expect(page.getByLabel("Arrangement moved", { exact: true })).toHaveCount(0);
  });

  for (const mode of ["Data", "Schema", "Design"]) {
    test(`dragging in ${mode} keeps the preset dropdown and offers reset`, async ({ page }) => {
      await page.getByRole("tab", { name: mode, exact: true }).click();
      const layout = page.getByRole("combobox", { name: "Layout", exact: true });
      await layout.selectOption("grid");
      const dragNode = async () => {
        const graph = await renderedGraph(page);
        const node = graph.nodes.find((item) => item.id === (mode === "Schema" ? "schema-node:RoadmapItem" : "13"))!;
        const box = await page.locator(".graph-canvas").boundingBox();
        await page.mouse.move(box!.x + node.position.x, box!.y + node.position.y);
        await page.mouse.down();
        await page.mouse.move(box!.x + node.position.x + 40, box!.y + node.position.y + 20, { steps: 10 });
        await page.mouse.up();
      };
      await dragNode();
      const marker = page.getByLabel("Arrangement moved", { exact: true });
      const reset = page.getByRole("button", { name: "Restore automatic layout" });
      await expect(layout).toHaveValue("grid");
      await expect(marker).toHaveText("*");
      await expect(reset).toBeVisible();
      await expect(page.getByText("Custom", { exact: true })).toHaveCount(0);
      await page.screenshot({ path: `test-results/moved-layout-${mode}.png`, fullPage: true });
      await reset.click();
      await renderedGraph(page);
      await expect(marker).toHaveCount(0);
      await expect(reset).toHaveCount(0);
      await expect(layout).toHaveValue("grid");
      await dragNode();
      await expect(marker).toBeVisible();
      await layout.selectOption("circle");
      await renderedGraph(page);
      await expect(marker).toHaveCount(0);
      await expect(layout).toHaveValue("circle");
    });
  }

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`fits Data and Schema to the available canvas at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      for (const mode of ["Data", "Schema"]) {
        await page.getByRole("tab", { name: mode, exact: true }).click();
        await renderedGraph(page);
        // The canvas answers the new window size once it has held still, not at once.
        await sizeAtRest(page.locator(".graph-canvas"));
        const framing = await page.locator(".graph-canvas").evaluate((element) => {
          const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
          const bounds = cy.elements().renderedBoundingBox();
          return { bounds, width: cy.width(), height: cy.height(), layout: document.querySelector<HTMLSelectElement>(".layout-control select")?.value };
        });
        expect(framing.bounds.x1).toBeGreaterThanOrEqual(0);
        expect(framing.bounds.y1).toBeGreaterThanOrEqual(0);
        expect(framing.bounds.x2).toBeLessThanOrEqual(framing.width + 1);
        expect(framing.bounds.y2).toBeLessThanOrEqual(framing.height + 1);
        if (mode === "Data") {
          expect(framing.bounds.w / (framing.width - 144)).toBeGreaterThan(0.7);
          expect(framing.bounds.h / (framing.height - 144)).toBeGreaterThan(0.7);
        } else {
          expect(framing.layout).toBe("grid");
        }
        await page.screenshot({ path: `test-results/graph-fit-${mode}-${viewport.width}.png`, fullPage: true });
      }
    });
  }

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`supports clear profile actions and disconnection at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await page.getByRole("button", { name: "Change connection" }).click();
      const dialog = page.getByRole("dialog", { name: "Connection settings" });
      const fixture = dialog.getByRole("checkbox", { name: "Fixture", exact: true });
      const box = await fixture.boundingBox();
      const label = await dialog.getByText("Fixture", { exact: true }).boundingBox();
      expect(box!.width).toBeGreaterThanOrEqual(18);
      expect(label!.x).toBeGreaterThan(box!.x + box!.width);
      await page.screenshot({ path: `test-results/connection-dialog-${viewport.width}.png`, fullPage: true });
      await dialog.getByLabel("Profile name", { exact: true }).fill("Saved workspace");
      await dialog.getByRole("button", { name: "Save profile", exact: true }).click();
      await expect(dialog.getByRole("button", { name: "Saving", exact: true }).locator("svg")).toHaveClass(/icon-spin/);
      await expect(page.getByRole("status").filter({ hasText: "Profile saved" })).toBeVisible();
      await expect(dialog).toBeVisible();

      await dialog.getByRole("button", { name: "New profile", exact: true }).click();
      await expect(dialog.getByRole("button", { name: "Creating", exact: true }).locator("svg")).toHaveClass(/icon-spin/);
      await expect(page.getByRole("status").filter({ hasText: "New profile created" })).toBeVisible();
      await expect(dialog.getByLabel("Profile name", { exact: true })).toHaveValue("");
      await expect(dialog.getByLabel("Gateway URL", { exact: true })).toHaveValue("");
      await expect(dialog.getByLabel("Workspace", { exact: true })).toHaveValue("");
      await expect(fixture).not.toBeChecked();
      await expect(dialog.getByRole("button", { name: "Connect", exact: true })).toBeDisabled();
      await dialog.getByLabel("Profile name", { exact: true }).fill("Second workspace");
      await dialog.getByLabel("Workspace", { exact: true }).fill("flight-deck-demo");
      await fixture.check();
      await dialog.getByRole("button", { name: "Save profile", exact: true }).click();
      await expect(page.getByRole("status").filter({ hasText: "Profile saved" })).toBeVisible();
      await dialog.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(dialog.getByRole("button", { name: "Connecting", exact: true }).locator("svg")).toHaveClass(/icon-spin/);
      await expect(dialog).toHaveCount(0);
      await expect(page.getByRole("status").filter({ hasText: "Connected" })).toBeVisible();
      await expect(page.getByText(/fixture snapshot:/i)).toBeVisible();

      await page.getByRole("button", { name: "Change connection" }).click();
      await dialog.getByRole("button", { name: "Remove profile", exact: true }).click();
      await expect(dialog).toHaveCount(0);
      await expect(page.getByText("No connection", { exact: true })).toBeVisible();
      await expect(page.getByText("Not connected.", { exact: true })).toBeVisible();
      await expect(page.getByRole("status").filter({ hasText: "Profile removed" })).toBeVisible();
      const persisted = await page.evaluate((key) => JSON.parse(localStorage.getItem(key) ?? "{}"), STORE_STORAGE_KEY);
      expect(persisted.selectedProfileId).toBe("");
      expect(persisted.profiles.map((profile: { name: string }) => profile.name)).toEqual(["Saved workspace"]);

      await page.reload();
      await expect(page.getByText("No connection", { exact: true })).toBeVisible();
      await expect(page.getByText(/fixture snapshot:/i)).toHaveCount(0);
      await page.getByRole("button", { name: "Change connection" }).click();
      await dialog.getByLabel("Profile", { exact: true }).selectOption("local-workspace");
      await dialog.getByRole("button", { name: "Remove profile", exact: true }).click();
      await expect(dialog).toHaveCount(0);
      await page.reload();
      await expect(page.getByText("No connection", { exact: true })).toBeVisible();
      await page.getByRole("button", { name: "Change connection" }).click();
      await expect(dialog.getByLabel("Profile", { exact: true })).toHaveValue("");
      await expect(dialog.getByLabel("Profile", { exact: true }).locator("option")).toHaveText(["No profiles"]);
      await expect(dialog.getByRole("button", { name: "New profile", exact: true })).toBeEnabled();
    });
  }

  test("a failed datasource connection keeps the dialog open and permits retry", async ({ page }) => {
    await page.route("**/api/**", (route) => route.fulfill({ status: 503, contentType: "text/plain", body: "Datasource unavailable" }));
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await dialog.getByLabel("Fixture").uncheck();
    await dialog.getByRole("button", { name: "Connect", exact: true }).click();
    await expect(dialog.getByRole("alert")).toContainText("snapshot request failed: HTTP 503");
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Connect", exact: true })).toBeEnabled();
    const errors = pageErrors.get(page) ?? [];
    expect(errors.every((message) => message.includes("503"))).toBeTruthy();
    errors.length = 0;
    await dialog.getByLabel("Fixture").check();
    await dialog.getByRole("button", { name: "Connect", exact: true }).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible();
  });

  test("uses keyboard-accessible tabs with a dedicated Design workspace", async ({ page }) => {
    const tabs = page.getByRole("tablist", { name: "Workspace mode" });
    await expect(tabs.getByRole("tab")).toHaveCount(4);
    await tabs.getByRole("tab", { name: "Data", exact: true }).focus();
    await page.keyboard.press("ArrowRight");
    await expect(tabs.getByRole("tab", { name: "Schema", exact: true })).toBeFocused();
    await expect(page.getByRole("tabpanel", { name: "Schema", exact: true })).toBeVisible();
    await expect(designSpace(page)).toHaveCount(0);
    await page.keyboard.press("End");
    await expect(tabs.getByRole("tab", { name: "Design", exact: true })).toBeFocused();
    await expect(tabs.getByRole("tab", { name: "Design", exact: true })).toHaveAttribute("aria-selected", "true");
    await expect(designSpace(page)).toBeVisible();
    await expect(page.getByRole("heading", { name: "Preview", exact: true })).toBeVisible();
    await expect.poll(async () => (await renderedGraph(page)).paintedPixels).toBeGreaterThan(100);
    await page.screenshot({ path: "test-results/design-workspace-desktop.png", fullPage: true });
    await page.keyboard.press("ArrowRight");
    await expect(tabs.getByRole("tab", { name: "Data", exact: true })).toBeFocused();
    await expect(designSpace(page)).toHaveCount(0);
    await page.keyboard.press("ArrowLeft");
    await expect(tabs.getByRole("tab", { name: "Design", exact: true })).toBeFocused();
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(designSpace(page)).toBeVisible();
    await expect(page.getByRole("tabpanel", { name: "Design", exact: true })).toBeVisible();
    const sizing = await page.evaluate(() => ({ width: document.documentElement.clientWidth, content: document.documentElement.scrollWidth }));
    expect(sizing.content).toBeLessThanOrEqual(sizing.width);
    await renderedGraph(page);
    await page.screenshot({ path: "test-results/design-workspace-mobile.png", fullPage: true });
  });

  test("applies Node Setup overrides to local visual projection", async ({ page }) => {
    await openDesignMode(page);
    const design = designSpace(page);
    const nodeSetup = design.getByRole("region", { name: "Node Setup" });

    await nodeSetup.getByLabel("Node model").selectOption("RoadmapItem");
    await nodeSetup.getByLabel("Display name").fill("PM roadmap");
    await nodeSetup.getByLabel("Colour").selectOption("flight-deck-amber");
    await nodeSetup.getByLabel("Glyph / shape").selectOption("card");
    await nodeSetup.getByLabel("Detail density").selectOption("rich");
    await nodeSetup.getByLabel("Visual role").selectOption("anchor");

    await expect.poll(async () => (await renderedGraph(page)).nodes.find((node) => node.id === "13")?.label).toContain("PM roadmap");
    await expect(nodeSetup.getByLabel("Glyph / shape")).toHaveValue("card");
    await expect(nodeSetup.getByLabel("Detail density")).toHaveValue("rich");
    await expect(nodeSetup.getByLabel("Visual role")).toHaveValue("anchor");
    await expect.poll(async () => (await renderedGraph(page)).nodes.find((node) => node.id === "13")?.color).toBe("#d19a4a");
    await expect(graphCanvas(page)).toBeVisible();
  });

  test("applies Edge Links overrides including label visibility", async ({ page }) => {
    await openDesignMode(page);
    const edgeLinks = designSpace(page).getByRole("region", { name: "Edge Links" });

    await edgeLinks.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    await edgeLinks.getByLabel("Link label").fill("contains work");
    await edgeLinks.getByLabel("Link style").selectOption("dependency");
    await edgeLinks.getByLabel("Direction emphasis").selectOption("strong");
    await edgeLinks.getByLabel("Line weight").selectOption("strong");
    await edgeLinks.getByLabel("Line style").selectOption("dashed");
    await edgeLinks.getByLabel("Label visibility").selectOption("always");

    await expect.poll(async () => (await renderedGraph(page)).edges.find((edge) => edge.id === "e2")?.label).toBe("contains work");
    await expect(edgeLinks.getByLabel("Link style")).toHaveValue("dependency");
    await expect(edgeLinks.getByLabel("Direction emphasis")).toHaveValue("strong");
    await expect(edgeLinks.getByLabel("Line weight")).toHaveValue("strong");
    await expect(edgeLinks.getByLabel("Line style")).toHaveValue("dashed");
    await expect(edgeLinks.getByLabel("Label visibility")).toHaveValue("always");
    await expect(graphCanvas(page)).toBeVisible();
  });

  test("supports advisory containers and layout mode switching", async ({ page }) => {
    await openDesignMode(page);
    const design = designSpace(page);
    const containers = design.getByRole("region", { name: "Containers" });
    const layoutMode = design.getByRole("region", { name: "Layout Mode" });

    await expect(containers.getByText("Containment-like rendering is advisory")).toBeVisible();
    await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
    await containers.getByLabel("Render as").selectOption("section");
    await containers.getByLabel("Collapse affordance").selectOption("expanded");
    await containers.getByLabel("Style token").fill("roadmap-section");

    await layoutMode.getByRole("button", { name: "Container/map" }).click();
    await layoutMode.getByLabel("Layout style").selectOption("groups");
    await expect(layoutMode.getByRole("button", { name: "Container/map" })).toHaveClass(/active/);
    await expect(graphCanvas(page)).toBeVisible();

    await layoutMode.getByRole("button", { name: "Edge-network" }).click();
    await expect(layoutMode.getByRole("button", { name: "Edge-network" })).toHaveClass(/active/);
    await expect(graphCanvas(page)).toBeVisible();
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`renders and collapses relationship regions at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await openDesignMode(page);
      const design = designSpace(page);
      const containers = design.getByRole("region", { name: "Containers" });
      await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
      await containers.getByLabel("Render as").selectOption("lane");
      await containers.getByLabel("Collapse affordance").selectOption("expanded");
      await design.getByRole("button", { name: "Container/map" }).click();
      await page.getByLabel("Workspace mode").getByRole("tab", { name: "Data" }).click();
      await expect(page.getByText("5 regions / 0 collapsed", { exact: true })).toBeVisible();
      await expect(page.getByText("Rendering graph", { exact: true })).toHaveCount(0);
      const expanded = await renderedGraph(page);
      expect(expanded.nodes).toHaveLength(fixtureSnapshot.nodes.length + 5);
      expect(expanded.nodes.find((node) => node.id === "566")?.parent).toBe("visual-container:13");
      expect(expanded.nodes.find((node) => node.id === "visual-container:13")?.classes).toContain("render-lane");
      expect(expanded.edges).toHaveLength(fixtureSnapshot.edges.length);
      expect(expanded.paintedPixels).toBeGreaterThan(100);
      await page.locator(".graph-shell").screenshot({ path: `test-results/container-map-expanded-${viewport.width}.png` });

      await openDesignMode(page);
      await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
      await containers.getByLabel("Collapse affordance").selectOption("collapsed");
      await page.getByLabel("Workspace mode").getByRole("tab", { name: "Data" }).click();
      await expect(page.getByText("5 regions / 5 collapsed", { exact: true })).toBeVisible();
      await expect(page.getByText("Rendering graph", { exact: true })).toHaveCount(0);
      const collapsed = await renderedGraph(page);
      expect(collapsed.nodes.map((node) => node.id)).not.toContain("566");
      expect(collapsed.nodes.map((node) => node.id)).not.toContain("13");
      expect(collapsed.edges.find((edge) => edge.id === "e1")?.target).toBe("visual-container:13");
      expect(collapsed.edges.find((edge) => edge.id === "e3")?.source).toBe("visual-container:13");
      expect(collapsed.edges.map((edge) => edge.id)).not.toContain("e2");
      expect(collapsed.paintedPixels).toBeGreaterThan(100);
      await page.locator(".graph-shell").screenshot({ path: `test-results/container-map-collapsed-${viewport.width}.png` });
      const region = collapsed.nodes.find((node) => node.id === "visual-container:13")!;
      await page.locator(".graph-canvas").click({ position: region.position });
      const selection = page.getByRole("complementary", { name: "Selection" });
      await expect(selection.getByRole("heading", { name: "Build the GRM flight-deck", exact: true })).toBeVisible();
      await expect(selection.getByText("node / roadmap item", { exact: true })).toBeVisible();
      await expect(selection.getByText("active", { exact: true })).toBeVisible();

      await page.reload();
      await expect(page.getByText("5 regions / 5 collapsed", { exact: true })).toBeVisible({ timeout: 15_000 });
      await openDesignMode(page);
      await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
      await containers.getByLabel("Collapse affordance").selectOption("expanded");
      await design.getByRole("button", { name: "Edge-network" }).click();
      await page.getByLabel("Workspace mode").getByRole("tab", { name: "Data" }).click();
      await expect(page.locator(".container-map-summary")).toHaveCount(0);
      await expect(page.getByText("Rendering graph", { exact: true })).toHaveCount(0);
      const restored = await renderedGraph(page);
      expect(restored.nodes).toHaveLength(fixtureSnapshot.nodes.length);
      expect(restored.edges).toHaveLength(fixtureSnapshot.edges.length);
      expect(restored.nodes.every((node) => !node.parent)).toBeTruthy();
    });
  }

  for (const workspace of ["flight-deck-demo", "project-memory"]) {
    test(`service workspace ${workspace} shows bounded evidence and preserves layout overrides`, async ({ page }) => {
      const base = fixtureSnapshot.summary!;
      const reason = "1 node models exceeded the per-model snapshot limit";
      const snapshot = {
        ...fixtureSnapshot,
        workspace,
        modelLimit: 20,
        partialReason: reason,
        summary: {
          ...base,
          workspace,
          backend: "inmemory",
          fullWorkspace: {
            ...base.fullWorkspace,
            nodeCount: base.fullWorkspace.nodeCount + 100,
            nodeCounts: { ...base.fullWorkspace.nodeCounts, WorkSlice: base.fullWorkspace.nodeCounts.WorkSlice + 100 }
          },
          completeness: { ...base.completeness, modelLimit: 20, complete: false, truncatedNodeModels: ["WorkSlice"], reason }
        }
      };
      await page.route("**/api/**", async (route) => {
        const path = new URL(route.request().url()).pathname;
        const payload = path.endsWith("/snapshot") ? snapshot
          : path.endsWith("/visual-projection") ? { ...fixtureVisualProjection, workspace }
          : path.endsWith("/audit/status") ? fixtureSecurityAuditStatus : fixtureSecurityStatus;
        await route.fulfill({ json: payload });
      });
      await page.getByRole("button", { name: "Change connection" }).click();
      const dialog = page.getByRole("dialog", { name: "Connection settings" });
      await dialog.getByLabel("Fixture").uncheck();
      await dialog.getByRole("textbox", { name: "Workspace" }).fill(workspace);
      await dialog.getByRole("button", { name: "Save profile" }).click();
      await dialog.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(dialog).toHaveCount(0);
      await openSchemaMode(page);
      const evidence = page.getByRole("region", { name: "Visual projection", exact: true }).locator(".snapshot-evidence");
      await expect(evidence.getByText(`${base.fullWorkspace.nodeCount + 100} nodes / ${base.fullWorkspace.edgeCount} relationships`, { exact: true })).toBeVisible();
      await expect(evidence.getByText(`${fixtureSnapshot.nodes.length} nodes / ${fixtureSnapshot.edges.length} relationships`, { exact: true })).toBeVisible();
      await expect(evidence.getByText("20 per model", { exact: true })).toBeVisible();
      await expect(evidence.getByText(reason, { exact: true })).toBeVisible();
      await openDesignMode(page);
      const layout = designSpace(page).getByRole("region", { name: "Layout Mode" });
      // Service workspaces start from the generated projection: no implicit container map.
      await expect(layout.getByRole("button", { name: "Edge-network" })).toHaveClass(/active/);
      await expect(layout.getByRole("button", { name: "Container/map" })).not.toHaveClass(/active/);
      expect((await renderedGraph(page)).nodes.filter((node) => node.classes.includes("visual-container"))).toHaveLength(0);
      await layout.getByRole("button", { name: "Container/map" }).click();
      await page.reload();
      // Service profiles persist settings, but reconnect explicitly after reload.
      await page.getByRole("button", { name: "Connect", exact: true }).click();
      await expect(page.getByText(/service snapshot:/i)).toBeVisible();
      await openDesignMode(page);
      await expect(designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Container/map" })).toHaveClass(/active/);
    });
  }

  test("persists local overlays by profile and workspace only", async ({ page }) => {
    await openDesignMode(page);
    await makeNodeAndContainerOverride(page, "PM roadmap");

    await page.reload();
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await openDesignMode(page);
    await designSpace(page).getByRole("region", { name: "Node Setup" }).getByLabel("Node model").selectOption("RoadmapItem");
    await expect(designSpace(page).getByRole("region", { name: "Node Setup" }).getByLabel("Display name")).toHaveValue("PM roadmap");
    await expect.poll(async () => (await renderedGraph(page)).nodes.some((node) => node.label.includes("PM roadmap"))).toBeTruthy();
    await expect(designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Container/map" })).toHaveClass(/active/);

    await changeWorkspace(page, "another-memory");
    await openDesignMode(page);
    await expect.poll(async () => (await renderedGraph(page)).nodes.some((node) => node.label.includes("PM roadmap"))).toBeFalsy();
    await expect(designSpace(page).getByRole("region", { name: "Node Setup" }).getByLabel("Display name")).toHaveValue("");
    await expect(designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Edge-network" })).toHaveClass(/active/);

    await createProfile(page, "Second profile", "flight-deck-demo");
    await openDesignMode(page);
    await expect.poll(async () => (await renderedGraph(page)).nodes.some((node) => node.label.includes("PM roadmap"))).toBeFalsy();
  });

  test("resets node, edge, container, and layout overrides to generated defaults", async ({ page }) => {
    await openDesignMode(page);
    await makeNodeEdgeContainerAndLayoutOverrides(page);

    await designSpace(page).getByRole("button", { name: "Reset to generated defaults" }).click();

    const design = designSpace(page);
    await expect.poll(async () => (await renderedGraph(page)).nodes.some((node) => node.label.includes("PM roadmap"))).toBeFalsy();
    await expect.poll(async () => (await renderedGraph(page)).edges.some((edge) => edge.label === "contains work")).toBeFalsy();
    await expect(design.getByRole("region", { name: "Node Setup" }).getByLabel("Display name")).toHaveValue("");
    await expect(design.getByRole("region", { name: "Node Setup" }).getByLabel("Glyph / shape")).toHaveValue("generated");
    await expect(design.getByRole("region", { name: "Edge Links" }).getByLabel("Label visibility")).toHaveValue("generated");
    await expect(design.getByRole("region", { name: "Containers" }).getByLabel("Render as")).toHaveValue("generated");
    await expect(design.getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Edge-network" })).toHaveClass(/active/);

    const overlayPayload = await page.evaluate((key) => localStorage.getItem(key), VISUAL_OVERLAY_STORAGE_KEY);
    const overlays = overlayPayload ? JSON.parse(overlayPayload) : {};
    const current = overlays["local-workspace::flight-deck-demo"];
    expect(current === undefined || hasNoEffectiveOverrides(current)).toBeTruthy();
  });

  test("does not persist credential-bearing connection material or secret-like visual overlay data", async ({ page }) => {
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await dialog.getByLabel("Fixture").uncheck();
    await dialog.getByRole("textbox", { name: "Gateway URL" }).fill("https://alice:s3cr3t@127.0.0.1:3001/client.key?token=abc#frag");
    await dialog.getByRole("textbox", { name: "Profile name" }).fill("Secret scrub profile");
    await dialog.getByRole("button", { name: "Save profile" }).click();
    await dialog.getByRole("button", { name: "Close connection settings" }).click();

    await openDesignMode(page);
    await makeNodeAndContainerOverride(page, "Secret safe roadmap");

    const storage = await page.evaluate(() => ({ ...localStorage }));
    const serializedStorage = JSON.stringify(storage);
    for (const needle of SECRET_NEEDLES) {
      expect(serializedStorage).not.toContain(needle);
    }

    const profilePayload = JSON.parse(storage[STORE_STORAGE_KEY] ?? "{}");
    expect(JSON.stringify(profilePayload)).toContain("https://127.0.0.1:3001");
    expect(JSON.stringify(profilePayload)).not.toContain("client.key");
    expect(JSON.stringify(profilePayload)).not.toContain("alice");
    expect(JSON.stringify(profilePayload)).not.toContain("s3cr3t");
    expect(JSON.stringify(profilePayload)).not.toContain("token=abc");
    expect(JSON.stringify(profilePayload)).not.toContain("#frag");

    const overlayPayload = JSON.parse(storage[VISUAL_OVERLAY_STORAGE_KEY] ?? "{}");
    expect(JSON.stringify(overlayPayload)).toContain("Secret safe roadmap");
    expect(JSON.stringify(overlayPayload)).toContain("container-map");
    for (const needle of SECRET_NEEDLES) {
      expect(JSON.stringify(overlayPayload)).not.toContain(needle);
    }
  });

  test("survives switching between Data, Schema, and Audit after design edits", async ({ page }) => {
    await openDesignMode(page);
    await makeNodeEdgeContainerAndLayoutOverrides(page);

    const workspaceMode = page.getByLabel("Workspace mode");
    await workspaceMode.getByRole("tab", { name: "Data" }).click();
    await expect(page.getByLabel("Data query and filter")).toBeVisible();
    await expect(graphCanvas(page)).toBeVisible();

    await workspaceMode.getByRole("tab", { name: "Schema" }).click();
    await expect(designSpace(page)).toHaveCount(0);
    await expect(schemaPanel(page)).toBeVisible();
    await expect(graphCanvas(page)).toBeVisible();

    await workspaceMode.getByRole("tab", { name: "Audit" }).click();
    await expect(page.getByRole("heading", { name: "Audit" })).toBeVisible();
    await expect(page.getByPlaceholder("principal, workspace, outcome, operation")).toBeVisible();
    await expect(page.getByText("bounded snapshot read")).toBeVisible();
  });

  test("every node glyph changes the rendered shape and dimensions", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Node Setup" });
    await controls.getByLabel("Node model").selectOption("RoadmapItem");
    for (const [option, shape, width, height] of [
      ["card", "round-rectangle", 36, 22], ["hex", "hexagon", 16, 16],
      ["diamond", "diamond", 16, 16], ["lane", "round-rectangle", 58, 20],
      ["dot", "ellipse", 16, 16], ["generated", "ellipse", 16, 16]
    ] as const) {
      await test.step(option, async () => {
        await controls.getByLabel("Glyph / shape").selectOption(option);
        const graph = await renderedGraph(page);
        const node = graph.nodes.find((item) => item.id === "13")!;
        expect(node).toMatchObject({ shape, width, height });
        expect(graph.nodes.find((item) => item.id === "566")?.shape).toBe("ellipse");
        expect(graph.paintedPixels).toBeGreaterThan(100);
      });
    }
  });

  test("all detail density options resize cards without changing node properties", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Node Setup" });
    await controls.getByLabel("Node model").selectOption("RoadmapItem");
    await controls.getByLabel("Glyph / shape").selectOption("card");
    for (const option of ["rich", "compact", "standard", "generated"]) {
      await test.step(option, async () => {
        await controls.getByLabel("Detail density").selectOption(option);
        const node = (await renderedGraph(page)).nodes.find((item) => item.id === "13")!;
        expect(node.width).toBe(option === "rich" ? 46 : 36);
        expect(node.height).toBe(option === "rich" ? 28 : 22);
        expect(node.props).toEqual(fixtureSnapshot.nodes.find((item) => item.id === "13")!.props);
      });
    }
  });

  test("all visual roles apply the expected border treatment", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Node Setup" });
    await controls.getByLabel("Node model").selectOption("RoadmapItem");
    for (const [option, color] of [
      ["anchor", "rgb(255,209,102)"], ["risk", "rgb(255,106,61)"],
      ["evidence", "rgb(137,213,155)"], ["actor", "rgb(198,168,255)"],
      ["decision", "rgb(213,248,255)"], ["context", "rgb(213,248,255)"],
      ["object", "rgb(213,248,255)"], ["process", "rgb(213,248,255)"],
      ["generated", "rgb(213,248,255)"]
    ]) {
      await test.step(option, async () => {
        await controls.getByLabel("Visual role").selectOption(option);
        const node = (await renderedGraph(page)).nodes.find((item) => item.id === "13")!;
        expect(node.borderColor).toBe(color);
        expect(node.borderWidth).toBe(option === "generated" ? 1 : 2.2);
        expect(node.borderOpacity).toBe(option === "generated" ? 0.32 : 0.88);
      });
    }
  });

  test("all palette options and grouping affect only the chosen node model", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Node Setup" });
    await controls.getByLabel("Node model").selectOption("RoadmapItem");
    const unchanged = (await renderedGraph(page)).nodes.find((item) => item.id === "566")!;
    await controls.getByLabel("Group / lane").fill("Delivery lane");
    for (const [token, color] of [
      ["flight-deck-blue", "#2f9fd0"], ["flight-deck-teal", "#3aa7a3"],
      ["flight-deck-indigo", "#5e83d8"], ["flight-deck-green", "#2dbe8f"],
      ["flight-deck-violet", "#8f7be8"], ["flight-deck-amber", "#d19a4a"],
      ["flight-deck-rose", "#d46d7d"], ["flight-deck-sky", "#6db6e8"], ["", "#2f9fd0"]
    ]) {
      await test.step(token || "Generated", async () => {
        await controls.getByLabel("Colour").selectOption(token);
        const graph = await renderedGraph(page);
        expect(graph.nodes.find((item) => item.id === "13")).toMatchObject({ color, group: "Delivery lane" });
        expect(graph.nodes.find((item) => item.id === "566")).toMatchObject({ color: unchanged.color, group: unchanged.group });
      });
    }
  });

  test("every edge style applies its rendered stroke treatment", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    for (const [option, color, width, lineStyle] of [
      ["dependency", "#ffd166", 1.7, "dashed"], ["evidence", "#89d59b", 1.7, "dotted"],
      ["warning", "#ff6a3d", 2.4, "solid"], ["directed", "#536675", 1, "solid"],
      ["generated", "#536675", 1, "solid"]
    ] as const) {
      await test.step(option, async () => {
        await controls.getByLabel("Link style").selectOption(option);
        const graph = await renderedGraph(page);
        expect(graph.edges.find((item) => item.id === "e2")).toMatchObject({ color, width, lineStyle });
        expect(graph.edges.find((item) => item.id === "e1")?.color).toBe("#536675");
      });
    }
  });

  test("every direction emphasis changes rendered opacity and arrow size", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    for (const [option, opacity, arrowScale] of [
      ["strong", 0.9, 0.9], ["muted", 0.32, 0.45], ["normal", 0.56, 0.62], ["generated", 0.56, 0.62]
    ] as const) {
      await test.step(option, async () => {
        await controls.getByLabel("Direction emphasis").selectOption(option);
        expect((await renderedGraph(page)).edges.find((item) => item.id === "e2")).toMatchObject({ opacity, arrowScale });
      });
    }
  });

  test("every line weight controls rendered edge width", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    for (const [option, width] of [["fine", 0.8], ["strong", 2.4], ["normal", 1], ["generated", 1]] as const) {
      await test.step(option, async () => {
        await controls.getByLabel("Line weight").selectOption(option);
        expect((await renderedGraph(page)).edges.find((item) => item.id === "e2")?.width).toBe(width);
      });
    }
  });

  test("every line style controls the rendered stroke pattern", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    for (const option of ["dashed", "dotted", "solid", "generated"]) {
      await test.step(option, async () => {
        await controls.getByLabel("Line style").selectOption(option);
        expect((await renderedGraph(page)).edges.find((item) => item.id === "e2")?.lineStyle).toBe(option === "generated" ? "solid" : option);
      });
    }
  });

  test("all edge label visibility options preserve canonical edge properties", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
    await controls.getByLabel("Link label").fill("delivers");
    for (const option of ["always", "hidden", "self-loops", "generated"]) {
      await test.step(option, async () => {
        await controls.getByLabel("Label visibility").selectOption(option);
        const edge = (await renderedGraph(page)).edges.find((item) => item.id === "e2")!;
        expect(edge.displayLabel).toBe(option === "always" ? "delivers" : "");
        expect(edge.label).toBe("delivers");
        expect(edge.props).toEqual({ ...fixtureSnapshot.edges.find((item) => item.id === "2")!.props, selfLoop: false });
      });
    }
  });

  test("every container presentation and collapse option preserves relationships", async ({ page }) => {
    await openDesignMode(page);
    const containers = designSpace(page).getByRole("region", { name: "Containers" });
    await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
    await designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Container/map" }).click();
    for (const option of ["region", "card", "lane", "section", "generated"]) {
      await test.step(option, async () => {
        await containers.getByLabel("Render as").selectOption(option);
        const graph = await renderedGraph(page);
        expect(graph.nodes.filter((item) => item.classes.includes("visual-container"))).toHaveLength(5);
        expect(graph.nodes.find((item) => item.id === "visual-container:13")?.classes).toContain(`render-${option}`);
        expect(graph.nodes.find((item) => item.id === "566")?.parent).toBe("visual-container:13");
        expect(graph.edges).toHaveLength(fixtureSnapshot.edges.length);
        expect(graph.paintedPixels).toBeGreaterThan(100);
      });
    }
    for (const option of ["collapsed", "expanded", "generated"]) {
      await test.step(option, async () => {
        await containers.getByLabel("Collapse affordance").selectOption(option);
        const graph = await renderedGraph(page);
        expect(graph.nodes.some((item) => item.id === "566")).toBe(option !== "collapsed");
        expect(graph.edges.find((item) => item.id === "e1")?.target).toBe(option === "collapsed" ? "visual-container:13" : "13");
      });
    }
  });

  test("self-loop label visibility distinguishes loops from ordinary dependencies", async ({ page }) => {
    const slices = fixtureSnapshot.nodes.filter((node) => node.model === "WorkSlice");
    const edgeHint = {
      model: "DEPENDS_ON", label: "depends on", fromModel: "WorkSlice", toModel: "WorkSlice",
      group: "edge:WorkSlice->WorkSlice", styleToken: "directed", directionEmphasis: "directed", detailFields: ["reason"]
    };
    const snapshot = {
      ...fixtureSnapshot,
      edgeModels: [...fixtureSnapshot.edgeModels, "DEPENDS_ON"],
      schemaEdges: [...(fixtureSnapshot.schemaEdges ?? []), { model: "DEPENDS_ON", fromModel: "WorkSlice", toModel: "WorkSlice", fields: [] }],
      edges: [...fixtureSnapshot.edges,
        { id: "loop", model: "DEPENDS_ON", from: slices[0].id, to: slices[0].id, props: { reason: "Revisit this step" } },
        { id: "dependency", model: "DEPENDS_ON", from: slices[0].id, to: slices[1].id, props: { reason: "Continue to the next step" } }
      ]
    };
    await page.route("**/api/**", async (route) => {
      const path = new URL(route.request().url()).pathname;
      const payload = path.endsWith("/snapshot") ? snapshot
        : path.endsWith("/visual-projection") ? { ...fixtureVisualProjection, edgeModels: [...fixtureVisualProjection.edgeModels, edgeHint] }
        : path.endsWith("/audit/status") ? fixtureSecurityAuditStatus : fixtureSecurityStatus;
      await route.fulfill({ json: payload });
    });
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await dialog.getByLabel("Fixture").uncheck();
    await dialog.getByRole("button", { name: "Connect", exact: true }).click();
    await expect(dialog).toHaveCount(0);
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Edge Links" });
    await controls.getByLabel("Edge model").selectOption("DEPENDS_ON");
    await controls.getByLabel("Link label").fill("next step");
    for (const option of ["self-loops", "always", "hidden", "generated"]) {
      await test.step(option, async () => {
        await controls.getByLabel("Label visibility").selectOption(option);
        const graph = await renderedGraph(page);
        expect(graph.edges.find((edge) => edge.id === "eloop")?.displayLabel).toBe(option === "hidden" ? "" : "next step");
        expect(graph.edges.find((edge) => edge.id === "edependency")?.displayLabel).toBe(option === "always" ? "next step" : "");
      });
    }
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`all Design layouts render and survive tab switches at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await openDesignMode(page);
      const layout = designSpace(page).getByRole("region", { name: "Layout Mode" });
      for (const option of ["grid", "circle", "hierarchy", "groups", "force", "generated"]) {
        await test.step(option, async () => {
          await layout.getByLabel("Layout style").selectOption(option);
          const graph = await renderedGraph(page);
          expect(graph.nodes).toHaveLength(fixtureSnapshot.nodes.length);
          expect(graph.edges).toHaveLength(fixtureSnapshot.edges.length);
          expect(graph.paintedPixels).toBeGreaterThan(100);
          expect(graph.nodes.every((item) => Number.isFinite(item.position.x) && Number.isFinite(item.position.y))).toBeTruthy();
          await page.getByRole("tab", { name: "Data", exact: true }).click();
          await renderedGraph(page);
          await expect(page.getByRole("combobox", { name: "Layout", exact: true })).toHaveValue(option === "generated" ? "force" : option);
          await openDesignMode(page);
          await renderedGraph(page);
          await expect(layout.getByLabel("Layout style")).toHaveValue(option);
        });
      }
      await layout.getByLabel("Layout style").selectOption("circle");
      await renderedGraph(page);
      await page.reload();
      await page.getByText(/fixture snapshot:/i).waitFor();
      await openDesignMode(page);
      await renderedGraph(page);
      await expect(layout.getByLabel("Layout style")).toHaveValue("circle");
      await expect(page.getByRole("combobox", { name: "Layout", exact: true })).toHaveValue("circle");
    });
  }

  test("Fit restores graph framing without changing node positions", async ({ page }) => {
    await renderedGraph(page);
    const positions = await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      const positions = cy.nodes().map((node) => ({ id: node.id(), ...node.position() }));
      cy.zoom(4);
      cy.pan({ x: -1000, y: -1000 });
      return positions;
    });
    await page.getByRole("button", { name: "Fit", exact: true }).click();
    const framed = await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      return { positions: cy.nodes().map((node) => ({ id: node.id(), ...node.position() })), bounds: cy.elements().renderedBoundingBox(), width: cy.width(), height: cy.height() };
    });
    expect(framed.positions).toEqual(positions);
    expect(framed.bounds.x1).toBeGreaterThanOrEqual(0);
    expect(framed.bounds.y1).toBeGreaterThanOrEqual(0);
    expect(framed.bounds.x2).toBeLessThanOrEqual(framed.width);
    expect(framed.bounds.y2).toBeLessThanOrEqual(framed.height);
  });

  test("selection glow follows every node glyph without clipping its blur", async ({ page }) => {
    await openDesignMode(page);
    const controls = designSpace(page).getByRole("region", { name: "Node Setup" });
    await controls.getByLabel("Node model").selectOption("RoadmapItem");
    for (const [glyph, shape] of [
      ["dot", "ellipse"], ["card", "round-rectangle"], ["hex", "hexagon"],
      ["diamond", "diamond"], ["lane", "round-rectangle"], ["generated", "ellipse"]
    ]) {
      await test.step(glyph, async () => {
        await controls.getByLabel("Glyph / shape").selectOption(glyph);
        await renderedGraph(page);
        await selectForGlow(page, "13");
        const appearance = await selectionGlow(page);
        expect(appearance.shape).toBe(shape);
        expect(appearance.blur).toContain("blur(8px)");
        expect(appearance.outerClip).toBe("none");
        if (shape === "ellipse") expect(appearance.radius).toBe("50%");
        if (shape === "round-rectangle") expect(Number.parseFloat(appearance.radius)).toBeGreaterThan(0);
        if (shape === "diamond" || shape === "hexagon") expect(appearance.innerClip).toContain("polygon");
        await page.screenshot({ path: `test-results/selection-glow-${glyph}.png`, fullPage: true });
      });
    }
  });

  for (const viewport of [{ width: 1440, height: 1000 }, { width: 390, height: 844 }]) {
    test(`wide container selection glow follows rounded corners at ${viewport.width}px`, async ({ page }) => {
      await page.setViewportSize(viewport);
      await openDesignMode(page);
      const containers = designSpace(page).getByRole("region", { name: "Containers" });
      await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
      await containers.getByLabel("Render as").selectOption("card");
      await containers.getByLabel("Collapse affordance").selectOption("expanded");
      await designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Container/map" }).click();
      await page.getByRole("tab", { name: "Data", exact: true }).click();
      await renderedGraph(page);
      await selectForGlow(page, "visual-container:13");
      const appearance = await selectionGlow(page);
      expect(appearance.shape).toBe("round-rectangle");
      expect(appearance.width).toBeGreaterThan(appearance.height);
      expect(Number.parseFloat(appearance.radius)).toBeGreaterThan(0);
      expect(appearance.outerClip).toBe("none");
      await page.locator(".graph-shell").screenshot({ path: `test-results/selection-glow-container-${viewport.width}.png` });
    });
  }

  test("Schema selection glow follows model-card corners and clears on deselection", async ({ page }) => {
    await openSchemaMode(page);
    await renderedGraph(page);
    await selectForGlow(page, "schema-node:RoadmapItem");
    const appearance = await selectionGlow(page);
    expect(appearance.shape).toBe("round-rectangle");
    expect(Number.parseFloat(appearance.radius)).toBeGreaterThan(0);
    await page.locator(".graph-canvas").evaluate((element) => {
      (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy.nodes().unselect();
    });
    await expect(page.locator(".selection-reticule")).toHaveCSS("opacity", "0");
  });

  test("3D view draws the same graph, selects by click, and remembers the choice", async ({ page }) => {
    test.setTimeout(TEST_3D_TIMEOUT_MS);
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await expect(canvas3d.locator("canvas").first()).toBeVisible({ timeout: 15_000 });
    await layoutSettled3d(page);
    const nodeIds = new Set(fixtureSnapshot.nodes.map((node) => node.id));
    const loadedEdges = fixtureSnapshot.edges.filter((edge) => nodeIds.has(edge.from) && nodeIds.has(edge.to));
    await expect(canvas3d).toHaveAttribute("data-node-count", String(fixtureSnapshot.nodes.length));
    await expect(canvas3d).toHaveAttribute("data-link-count", String(loadedEdges.length));
    await expect(page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" })).toHaveAttribute("aria-pressed", "true");
    // Let the camera finish its fit transition before reading pixels or clicking.
    await cameraAtRest(canvas3d);

    const painted = await canvas3d.evaluate((element) => {
      const webgl = element.querySelector("canvas") as HTMLCanvasElement;
      const copy = document.createElement("canvas");
      copy.width = webgl.width;
      copy.height = webgl.height;
      const context = copy.getContext("2d")!;
      context.drawImage(webgl, 0, 0);
      const pixels = context.getImageData(0, 0, copy.width, copy.height).data;
      let count = 0;
      for (let offset = 0; offset < pixels.length; offset += 4) {
        if (Math.abs(pixels[offset] - 10) + Math.abs(pixels[offset + 1] - 13) + Math.abs(pixels[offset + 2] - 14) > 24) count += 1;
      }
      return count;
    });
    expect(painted).toBeGreaterThan(500);

    const point = await canvas3d.evaluate((element) => {
      type Node3D = { id: string; x: number; y: number; z: number };
      const graph = (element as HTMLElement & { __flightDeck3d: { graphData(): { nodes: Node3D[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } } }).__flightDeck3d;
      const rect = element.getBoundingClientRect();
      // Pick the node nearest the centre of the view, away from the toolbar.
      const projected = graph.graphData().nodes.map((node) => ({ node, screen: graph.graph2ScreenCoords(node.x, node.y, node.z) }));
      projected.sort((a, b) => Math.hypot(a.screen.x - rect.width / 2, a.screen.y - rect.height / 2) - Math.hypot(b.screen.x - rect.width / 2, b.screen.y - rect.height / 2));
      return { x: rect.left + projected[0].screen.x, y: rect.top + projected[0].screen.y };
    });
    // The 3D view resolves the object under the pointer on its next frame, so hover first.
    await page.mouse.move(point.x, point.y);
    await pointerResolved(canvas3d);
    await page.mouse.click(point.x, point.y);
    await expect(page.getByRole("complementary", { name: "Selection", exact: true })).toBeVisible();

    // Edges select too: click the middle of a straight link well away from any node,
    // once the camera has finished flying to the selected node.
    await cameraAtRest(canvas3d);
    const edgePoint = await canvas3d.evaluate((element) => {
      type End = { id: string; x: number; y: number; z: number };
      type Link3D = { id: string; source: End; target: End; membership: boolean; curvature: number; render: { model: string } | null };
      const graph = (element as HTMLElement & { __flightDeck3d: { graphData(): { nodes: End[]; links: Link3D[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } } }).__flightDeck3d;
      const rect = element.getBoundingClientRect();
      const { nodes, links } = graph.graphData();
      const nodeScreens = nodes.map((node) => graph.graph2ScreenCoords(node.x, node.y, node.z));
      const segments = links.map((link) => ({
        link,
        a: graph.graph2ScreenCoords(link.source.x, link.source.y, link.source.z),
        b: graph.graph2ScreenCoords(link.target.x, link.target.y, link.target.z)
      }));
      const distanceToSegment = (p: { x: number; y: number }, a: { x: number; y: number }, b: { x: number; y: number }) => {
        const length = (b.x - a.x) ** 2 + (b.y - a.y) ** 2;
        const t = length === 0 ? 0 : Math.max(0, Math.min(1, ((p.x - a.x) * (b.x - a.x) + (p.y - a.y) * (b.y - a.y)) / length));
        return Math.hypot(p.x - (a.x + t * (b.x - a.x)), p.y - (a.y + t * (b.y - a.y)));
      };
      for (const { link, a, b } of segments) {
        if (link.membership || !link.render || link.curvature !== 0) continue;
        const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
        // No node, and no other line, close enough to take the click instead.
        const clear = nodeScreens.every((screen) => Math.hypot(screen.x - mid.x, screen.y - mid.y) > 28)
          && segments.every((other) => other.link === link || distanceToSegment(mid, other.a, other.b) > 14);
        const inside = mid.x > 40 && mid.y > 80 && mid.x < rect.width - 40 && mid.y < rect.height - 40;
        // The Selection panel may now cover part of the canvas.
        const visible = element.contains(document.elementFromPoint(rect.left + mid.x, rect.top + mid.y));
        if (clear && inside && visible && Math.hypot(a.x - b.x, a.y - b.y) > 60) {
          return { id: link.id, model: link.render.model, x: rect.left + mid.x, y: rect.top + mid.y };
        }
      }
      return null;
    });
    expect(edgePoint).not.toBeNull();
    // Nudge off and back on so the hit radius is refreshed for the current zoom before clicking.
    await page.mouse.move(edgePoint!.x + 2, edgePoint!.y + 2);
    await page.mouse.move(edgePoint!.x, edgePoint!.y);
    await pointerResolved(canvas3d);
    await page.mouse.click(edgePoint!.x, edgePoint!.y);
    await expect(canvas3d).toHaveAttribute("data-selected-link", edgePoint!.id);
    const selection = page.getByRole("complementary", { name: "Selection", exact: true });
    await expect(selection.locator(".kind")).toContainText("edge");

    await page.reload();
    await expect(page.getByTestId("graph-3d").locator("canvas").first()).toBeVisible({ timeout: 15_000 });
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "2D" }).click();
    await expect(page.getByTestId("graph-3d")).toHaveCount(0);
    expect((await renderedGraph(page)).nodes).toHaveLength(fixtureSnapshot.nodes.length);
  });
});

test.describe("flight-deck 3D model boxes", () => {
  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  test("each model gets a box that holds its records, and Free removes the boxes", async ({ page }) => {
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    const layout = page.getByRole("group", { name: "3D layout" });
    await expect(layout.getByRole("button", { name: "Boxes" })).toHaveAttribute("aria-pressed", "true");
    const models = new Set(fixtureSnapshot.nodes.map((node) => node.model));
    await expect(canvas3d).toHaveAttribute("data-box-count", String(models.size));

    const escaped = await canvas3d.evaluate((element) => {
      type Box = { key: string; center: { x: number; y: number; z: number }; size: { x: number; y: number; z: number } };
      type Node3D = { id: string; x: number; y: number; z: number };
      const host = element as HTMLElement & {
        __flightDeck3d: { graphData(): { nodes: Node3D[] } };
        __flightDeck3dBoxes: { boxes: Box[]; boxOf: Map<string, string> };
      };
      const boxes = new Map(host.__flightDeck3dBoxes.boxes.map((box) => [box.key, box]));
      return host.__flightDeck3d.graphData().nodes.filter((node) => {
        const box = boxes.get(host.__flightDeck3dBoxes.boxOf.get(node.id)!)!;
        return (["x", "y", "z"] as const).some((axis) => Math.abs(node[axis] - box.center[axis]) > box.size[axis] / 2 + 0.5);
      }).map((node) => node.id);
    });
    expect(escaped).toEqual([]);

    // Workstream boxes with status storeys: every record stays on its own storey.
    await layoutRebuilt3d(page, async () => {
      await page.getByLabel("Group boxes by").selectOption("workstream");
      await page.getByLabel("Floors").selectOption("status");
    });
    await expect.poll(() => canvas3d.evaluate((element) => {
      const plan = (element as HTMLElement & { __flightDeck3dBoxes: { floors: { keys: string[] } | null; boxes: { key: string }[] } | null }).__flightDeck3dBoxes;
      return Boolean(plan?.floors && plan.boxes.some((box) => box.key.startsWith("workstream:")));
    })).toBe(true);
    const offStorey = await canvas3d.evaluate((element) => {
      type Cell = { center: { x: number; y: number; z: number }; size: { x: number; y: number; z: number } };
      type Node3D = { id: string; x: number; y: number; z: number };
      const host = element as HTMLElement & {
        __flightDeck3d: { graphData(): { nodes: Node3D[] } };
        __flightDeck3dBoxes: { cellOf: Map<string, Cell> };
      };
      return host.__flightDeck3d.graphData().nodes.filter((node) => {
        const cell = host.__flightDeck3dBoxes.cellOf.get(node.id)!;
        return (["x", "y", "z"] as const).some((axis) => Math.abs(node[axis] - cell.center[axis]) > cell.size[axis] / 2 + 0.5);
      }).map((node) => node.id);
    });
    expect(offStorey).toEqual([]);
    await page.reload();
    await expect(page.getByLabel("Group boxes by")).toHaveValue("workstream");
    await expect(page.getByLabel("Floors")).toHaveValue("status");

    await page.getByRole("group", { name: "3D layout" }).getByRole("button", { name: "Free" }).click();
    await expect(canvas3d).toHaveAttribute("data-box-count", "0");
    await page.reload();
    await expect(page.getByRole("group", { name: "3D layout" }).getByRole("button", { name: "Free" })).toHaveAttribute("aria-pressed", "true");
  });

  test("fit fills the view with the box plan, below the toolbar, and box labels never overlap", async ({ page }) => {
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    await layoutRebuilt3d(page, async () => {
      await page.getByLabel("Group boxes by").selectOption("workstream");
      await page.getByLabel("Floors").selectOption("status");
    });
    // The fit is a 600ms camera move after the layout settles.
    await cameraAtRest(canvas3d);

    const framing = await canvas3d.evaluate((element) => {
      type Box = { center: { x: number; y: number; z: number }; size: { x: number; y: number; z: number } };
      const host = element as HTMLElement & {
        __flightDeck3d: { graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } };
        __flightDeck3dBoxes: { boxes: Box[] };
      };
      const points = host.__flightDeck3dBoxes.boxes.flatMap((box) => [-0.5, 0.5].flatMap((dx) => [-0.5, 0.5].flatMap((dy) => [-0.5, 0.5].map((dz) =>
        host.__flightDeck3d.graph2ScreenCoords(box.center.x + dx * box.size.x, box.center.y + dy * box.size.y, box.center.z + dz * box.size.z)))));
      const toolbar = element.parentElement!.querySelector(".graph-toolbar")!.getBoundingClientRect();
      const canvas = element.getBoundingClientRect();
      return {
        width: element.clientWidth,
        height: element.clientHeight,
        toolbarBottom: toolbar.bottom - canvas.top,
        minX: Math.min(...points.map((p) => p.x)),
        maxX: Math.max(...points.map((p) => p.x)),
        minY: Math.min(...points.map((p) => p.y)),
        maxY: Math.max(...points.map((p) => p.y))
      };
    });
    expect(framing.minX).toBeGreaterThanOrEqual(-2);
    expect(framing.maxX).toBeLessThanOrEqual(framing.width + 2);
    expect(framing.minY).toBeGreaterThanOrEqual(framing.toolbarBottom - 2);
    expect(framing.maxY).toBeLessThanOrEqual(framing.height + 2);
    const filled = Math.max((framing.maxX - framing.minX) / framing.width, (framing.maxY - framing.minY) / (framing.height - framing.toolbarBottom));
    expect(filled).toBeGreaterThan(0.8);

    await expect(canvas3d).toHaveAttribute("data-box-labels", /^[1-9]\d*\/\d+$/);
    const overlaps = await canvas3d.evaluate((element) => {
      const rects = (element as HTMLElement & { __flightDeck3dLabelRects: { key: string; left: number; top: number; width: number; height: number }[] }).__flightDeck3dLabelRects;
      const found: string[] = [];
      rects.forEach((a, i) => rects.slice(i + 1).forEach((b) => {
        if (a.left < b.left + b.width && b.left < a.left + a.width && a.top < b.top + b.height && b.top < a.top + a.height) found.push(`${a.key} / ${b.key}`);
      }));
      return found;
    });
    expect(overlaps).toEqual([]);
  });

  test("clicking a record centres it from the same angle, without diving in", async ({ page }) => {
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    await cameraAtRest(canvas3d);
    type CameraState = { position: { x: number; y: number; z: number }; target: { x: number; y: number; z: number } };
    const camera = () => canvas3d.evaluate((element): CameraState => {
      const graph = (element as HTMLElement & { __flightDeck3d: { camera(): { position: { x: number; y: number; z: number } }; controls(): { target: { x: number; y: number; z: number } } } }).__flightDeck3d;
      const { x, y, z } = graph.camera().position;
      const target = graph.controls().target;
      return { position: { x, y, z }, target: { x: target.x, y: target.y, z: target.z } };
    });
    const before = await camera();
    const point = await canvas3d.evaluate((element) => {
      type Node3D = { x: number; y: number; z: number };
      const graph = (element as HTMLElement & { __flightDeck3d: { graphData(): { nodes: Node3D[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } } }).__flightDeck3d;
      const rect = element.getBoundingClientRect();
      const projected = graph.graphData().nodes.map((node) => graph.graph2ScreenCoords(node.x, node.y, node.z));
      projected.sort((a, b) => Math.hypot(a.x - rect.width / 2, a.y - rect.height / 2) - Math.hypot(b.x - rect.width / 2, b.y - rect.height / 2));
      return { x: rect.left + projected[0].x, y: rect.top + projected[0].y };
    });
    await page.mouse.move(point.x, point.y);
    await pointerResolved(canvas3d);
    await page.mouse.click(point.x, point.y);
    await expect(page.getByRole("complementary", { name: "Selection", exact: true })).toBeVisible();
    await cameraAtRest(canvas3d);
    const after = await camera();

    // The camera now pivots on a record...
    const pivotGap = await canvas3d.evaluate((element, target) => {
      const graph = (element as HTMLElement & { __flightDeck3d: { graphData(): { nodes: { x: number; y: number; z: number }[] } } }).__flightDeck3d;
      return Math.min(...graph.graphData().nodes.map((node) => Math.hypot(node.x - target.x, node.y - target.y, node.z - target.z)));
    }, after.target);
    expect(pivotGap).toBeLessThan(1);
    // ...seen from the same direction as before the click...
    const offset = (state: CameraState) => ({ x: state.position.x - state.target.x, y: state.position.y - state.target.y, z: state.position.z - state.target.z });
    const length = (v: { x: number; y: number; z: number }) => Math.hypot(v.x, v.y, v.z);
    const [a, b] = [offset(before), offset(after)];
    expect((a.x * b.x + a.y * b.y + a.z * b.z) / (length(a) * length(b))).toBeGreaterThan(0.999);
    // ...no further back than it was, and not so close that the record fills the view: it is
    // at most 16px in radius, unless the camera was already closer than that.
    expect(length(b)).toBeLessThanOrEqual(length(a) + 1);
    const radiusPx = await canvas3d.evaluate((element, target) => {
      const graph = (element as HTMLElement & { __flightDeck3d: { camera(): { fov: number; position: { x: number; y: number; z: number } }; graphData(): { nodes: { x: number; y: number; z: number; radius: number }[] } } }).__flightDeck3d;
      const node = graph.graphData().nodes.reduce((best, n) =>
        Math.hypot(n.x - target.x, n.y - target.y, n.z - target.z) < Math.hypot(best.x - target.x, best.y - target.y, best.z - target.z) ? n : best);
      const camera = graph.camera();
      const distance = Math.hypot(camera.position.x - node.x, camera.position.y - node.y, camera.position.z - node.z);
      return (node.radius * element.clientHeight) / 2 / (distance * Math.tan((camera.fov * Math.PI) / 360));
    }, after.target);
    if (length(b) < length(a) - 1) expect(radiusPx).toBeLessThanOrEqual(16.5);

    // The selection ring sits on the selected record, drawn at least 34px across.
    await expect(canvas3d).toHaveAttribute("data-selected-node", /.+/);
    const ring = await canvas3d.evaluate((element) => {
      type Vec = { x: number; y: number; z: number };
      const host = element as HTMLElement & {
        __flightDeck3d: { graphData(): { nodes: (Vec & { id: string })[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } };
        __flightDeck3dSelectionRing: { visible: boolean; position: Vec; scale: Vec };
      };
      const ringSprite = host.__flightDeck3dSelectionRing;
      const node = host.__flightDeck3d.graphData().nodes.find((n) => n.id === element.dataset.selectedNode)!;
      const centre = host.__flightDeck3d.graph2ScreenCoords(ringSprite.position.x, ringSprite.position.y, ringSprite.position.z);
      // Sprites face the camera, so a point half the ring's width up the screen is roughly its
      // radius: measure with the camera's up direction instead of guessing.
      const graph = host.__flightDeck3d as unknown as { camera(): { up: Vec; matrixWorld: { elements: number[] } } };
      const m = graph.camera().matrixWorld.elements;
      const up = { x: m[4], y: m[5], z: m[6] };
      const half = (ringSprite.scale.x * 0.76) / 2;
      const top = host.__flightDeck3d.graph2ScreenCoords(ringSprite.position.x + up.x * half, ringSprite.position.y + up.y * half, ringSprite.position.z + up.z * half);
      return {
        visible: ringSprite.visible,
        offset: Math.hypot(ringSprite.position.x - node.x, ringSprite.position.y - node.y, ringSprite.position.z - node.z),
        diameterPx: 2 * Math.hypot(top.x - centre.x, top.y - centre.y)
      };
    });
    expect(ring.visible).toBe(true);
    expect(ring.offset).toBeLessThan(1);
    expect(ring.diameterPx).toBeGreaterThanOrEqual(31);

    // Clicking empty space clears the selection, and the ring with it.
    const corner = (await canvas3d.boundingBox())!;
    await page.mouse.click(corner.x + 12, corner.y + 12);
    await expect(canvas3d).toHaveAttribute("data-selected-node", "");
    await expect.poll(() => canvas3d.evaluate((element) =>
      (element as HTMLElement & { __flightDeck3dSelectionRing: { visible: boolean } }).__flightDeck3dSelectionRing.visible)).toBe(false);
  });

  test("Free fit frames the records", async ({ page }) => {
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    await page.getByRole("group", { name: "3D layout" }).getByRole("button", { name: "Free" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await expect(canvas3d).toHaveAttribute("data-box-count", "0");
    await layoutSettled3d(page);
    await cameraAtRest(canvas3d);
    const framing = await canvas3d.evaluate((element) => {
      type Node3D = { x: number; y: number; z: number };
      const host = element as HTMLElement & {
        __flightDeck3d: { graphData(): { nodes: Node3D[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } };
      };
      const points = host.__flightDeck3d.graphData().nodes.map((node) => host.__flightDeck3d.graph2ScreenCoords(node.x, node.y, node.z));
      const inside = points.filter((p) => p.x >= 0 && p.x <= element.clientWidth && p.y >= 0 && p.y <= element.clientHeight);
      return {
        inside: inside.length / points.length,
        spanX: (Math.max(...points.map((p) => p.x)) - Math.min(...points.map((p) => p.x))) / element.clientWidth,
        spanY: (Math.max(...points.map((p) => p.y)) - Math.min(...points.map((p) => p.y))) / element.clientHeight
      };
    });
    expect(framing.inside).toBeGreaterThanOrEqual(0.9);
    expect(Math.max(framing.spanX, framing.spanY)).toBeGreaterThan(0.6);
  });

  test("Schema 3D has no layout switch and no boxes", async ({ page }) => {
    await openSchemaMode(page);
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    await layoutSettled3d(page);
    await expect(page.getByRole("group", { name: "3D layout" })).toHaveCount(0);
    await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-box-count", "0");
  });

  test("the selection survives a rebuild and a switch from 2D", async ({ page }) => {
    const dimension = page.getByRole("group", { name: "View dimension" });
    await dimension.getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    await cameraAtRest(canvas3d);
    const point = await canvas3d.evaluate((element) => {
      type Node3D = { x: number; y: number; z: number };
      const graph = (element as HTMLElement & { __flightDeck3d: { graphData(): { nodes: Node3D[] }; graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } } }).__flightDeck3d;
      const rect = element.getBoundingClientRect();
      const projected = graph.graphData().nodes.map((node) => graph.graph2ScreenCoords(node.x, node.y, node.z));
      projected.sort((a, b) => Math.hypot(a.x - rect.width / 2, a.y - rect.height / 2) - Math.hypot(b.x - rect.width / 2, b.y - rect.height / 2));
      return { x: rect.left + projected[0].x, y: rect.top + projected[0].y };
    });
    await page.mouse.move(point.x, point.y);
    await pointerResolved(canvas3d);
    await page.mouse.click(point.x, point.y);
    await expect(canvas3d).toHaveAttribute("data-selected-node", /.+/);
    const selected = (await canvas3d.getAttribute("data-selected-node"))!;
    const ringOn = () => canvas3d.evaluate((element) => {
      const host = element as HTMLElement & { __flightDeck3dSelectionRing?: { visible: boolean } };
      return host.__flightDeck3dSelectionRing?.visible ?? false;
    });

    // Rebuilding the scene (new floors) keeps the record selected and ringed.
    await layoutRebuilt3d(page, () => page.getByLabel("Floors").selectOption("status"));
    await expect(canvas3d).toHaveAttribute("data-selected-node", selected);
    await expect.poll(ringOn).toBe(true);
    await expect(page.getByRole("complementary", { name: "Selection", exact: true })).toBeVisible();

    // So does a round trip through 2D, which remounts the 3D view.
    await dimension.getByRole("button", { name: "2D" }).click();
    await expect(page.getByTestId("graph-3d")).toHaveCount(0);
    await dimension.getByRole("button", { name: "3D" }).click();
    await layoutSettled3d(page);
    await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-selected-node", selected);
    await expect.poll(ringOn).toBe(true);
  });
});

test.describe("flight-deck 3D fallback", () => {
  test("a browser without WebGL falls back to 2D instead of a blank page", async ({ page }) => {
    const uncaught: string[] = [];
    page.on("pageerror", (error) => uncaught.push(error.message));
    // 3D was the last choice, but this browser cannot create a WebGL context.
    await page.addInitScript((key) => {
      localStorage.setItem(key, "3d");
      const original = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type: string, ...rest: unknown[]) {
        return /webgl/i.test(type) ? null : (original as (...args: unknown[]) => unknown).call(this, type, ...rest);
      } as typeof original;
    }, RENDER_DIMENSION_STORAGE_KEY);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(page.getByText("The 3D view could not start in this browser, so the graph is shown in 2D.")).toBeVisible();
    await expect(page.getByTestId("graph-3d")).toHaveCount(0);
    await expect(graphCanvas(page)).toBeVisible();
    expect(await page.evaluate((key) => localStorage.getItem(key), RENDER_DIMENSION_STORAGE_KEY)).toBe("2d");
    expect(uncaught).toEqual([]);
  });
});

test.describe("flight-deck focus view", () => {
  type FocusBox = { key: string; kind: string; recordId?: string; x: number; y: number; z: number; h: number; repeat: boolean };
  type FocusHost = HTMLElement & {
    __flightDeckFocus: {
      graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number };
      cameraPosition(position: { x: number; y: number; z: number }, lookAt: { x: number; y: number; z: number }, ms: number): void;
    };
    __flightDeckFocusLayout: { boxes: FocusBox[]; arrows: FocusArrow[] };
  };
  type FocusArrow = { x: number; z: number; toward: 1 | -1; direction: "out" | "in"; key: string };

  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  async function focusById(page: Page, model: string, id: string) {
    const form = page.getByRole("form", { name: "Focus on a record" });
    await form.getByLabel("Focus model").selectOption(model);
    await form.getByLabel("Record id").fill(id);
    await form.getByRole("button", { name: "Focus" }).click();
  }

  async function clickRecord(page: Page, recordId: string, clicks = 1) {
    const canvas = page.getByTestId("focus-3d");
    // Let the camera finish moving before asking where the box is on screen. Selecting a record
    // opens the selection panel, which narrows the view and frames it again.
    await focusAtRest(page);
    const point = await canvas.evaluate((element, id) => {
      const host = element as FocusHost;
      const box = host.__flightDeckFocusLayout.boxes.find((entry) => entry.recordId === id && !entry.repeat)!;
      const screen = host.__flightDeckFocus.graph2ScreenCoords(box.x, box.y + box.h / 2, box.z);
      const rect = element.getBoundingClientRect();
      return { x: rect.left + screen.x, y: rect.top + screen.y };
    }, recordId);
    // The 3D view resolves the object under the pointer on its next frame, so hover first.
    await page.mouse.move(point.x, point.y);
    await pointerResolved(canvas);
    for (let i = 0; i < clicks; i += 1) await page.mouse.click(point.x, point.y);
  }

  test("focuses on a record by model and id, draws its tree, and bounds it by depth and direction", async ({ page }) => {
    await focusById(page, "RoadmapItem", "13");
    const canvas = page.getByTestId("focus-3d");
    await expect(canvas.locator("canvas").first()).toBeVisible({ timeout: 15_000 });
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");
    // The root, its four slices, the product context it belongs to and the decision that
    // informs it, then everything one more link out.
    const depthTwo = focusFromSnapshot(fixtureFocusSnapshot, { model: "RoadmapItem", id: "13", depth: 2, incoming: true })!;
    await expect(canvas).toHaveAttribute("data-record-count", String(depthTwo.result.nodes.length));
    expect(depthTwo.result.nodes.some((node) => node.model === "AcceptanceCriterion")).toBe(true);
    // The 2D graph is not drawn underneath: it is kept, out of sight, for when the focus is cleared.
    await expect(page.locator(".graph-canvas:visible")).toHaveCount(1);
    await expect(page.locator(".graph-canvas").first()).toBeHidden();

    // The focused record is selected, so its fields are in the selection panel.
    const selection = page.getByRole("complementary", { name: "Selection", exact: true });
    await expect(selection.getByRole("heading", { name: "Build the GRM flight-deck" })).toBeVisible();
    await expect(selection.getByText("The focus view is on this record.")).toBeVisible();
    await expect(canvas).toHaveAttribute("data-selected-node", "13");
    const crumbs = page.getByRole("navigation", { name: "Focus path" });
    await expect(crumbs.locator("[aria-current=location]")).toHaveText("Build the GRM flight-deck");
    await expect(page.locator(".focus-summary")).toContainText("within 2 links, links out and in");
    await expect(page.locator(".focus-truncated")).toHaveCount(0);

    // Boxes are painted: status colours on a dark ground.
    await cameraAtRest(canvas, "__flightDeckFocus");
    const painted = await canvas.evaluate((element) => {
      const webgl = element.querySelector("canvas") as HTMLCanvasElement;
      const copy = document.createElement("canvas");
      copy.width = webgl.width;
      copy.height = webgl.height;
      const context = copy.getContext("2d")!;
      context.drawImage(webgl, 0, 0);
      const pixels = context.getImageData(0, 0, copy.width, copy.height).data;
      let count = 0;
      for (let offset = 0; offset < pixels.length; offset += 4) {
        if (Math.abs(pixels[offset] - 10) + Math.abs(pixels[offset + 1] - 13) + Math.abs(pixels[offset + 2] - 14) > 24) count += 1;
      }
      return count;
    });
    expect(painted).toBeGreaterThan(500);

    const depth = page.getByRole("group", { name: "Links out from the focused record" });
    await expect(depth.getByRole("button", { name: "2" })).toHaveAttribute("aria-pressed", "true");
    await depth.getByRole("button", { name: "1" }).click();
    await expect(canvas).toHaveAttribute("data-record-count", "7");
    await expect(depth.getByRole("button", { name: "1" })).toHaveAttribute("aria-pressed", "true");
    // Links out only: the product context and the decision, which point at the roadmap item, go.
    await page.getByRole("group", { name: "Link directions" }).getByRole("button", { name: "Out", exact: true }).click();
    await expect(canvas).toHaveAttribute("data-record-count", "5");
    await depth.getByRole("button", { name: "3" }).click();
    const depthThree = focusFromSnapshot(fixtureFocusSnapshot, { model: "RoadmapItem", id: "13", depth: 3, incoming: false })!;
    await expect(canvas).toHaveAttribute("data-record-count", String(depthThree.result.nodes.length));
    await expect(crumbs.locator("[aria-current=location]")).toHaveText("Build the GRM flight-deck");
  });

  test("draws each link's direction as an arrowhead on its connector, in both viewing angles", async ({ page }) => {
    await focusById(page, "RoadmapItem", "13");
    const canvas = page.getByTestId("focus-3d");
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");
    await expect(page.getByRole("group", { name: "Link directions" }).getByRole("button", { name: "Out + in" })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByRole("list", { name: "Status colours and line arrows" })).toContainText("line arrow: the way a link points");

    const arrows = await canvas.evaluate((element) => (element as FocusHost).__flightDeckFocusLayout.arrows);
    await expect(canvas).toHaveAttribute("data-arrow-count", String(arrows.length));
    const out = arrows.find((arrow) => arrow.direction === "out")!;
    const into = arrows.find((arrow) => arrow.direction === "in")!;
    expect([out.toward, into.toward]).toEqual([1, -1]);

    // Looks closely at one arrowhead and reads the canvas either side of its middle: a head is
    // wide at its base and narrow at its tip, so off the line only the base side is painted.
    const paintedAt = (arrow: FocusArrow, direction: [number, number, number]) => canvas.evaluate(async (element, [arrow, direction]) => {
      const host = element as FocusHost;
      const length = Math.hypot(...direction);
      const [dx, dy, dz] = direction.map((part) => part / length * 150);
      host.__flightDeckFocus.cameraPosition({ x: arrow.x + dx, y: dy, z: arrow.z + dz }, { x: arrow.x, y: 0, z: arrow.z }, 0);
      await new Promise((resolve) => setTimeout(resolve, 500));
      const webgl = element.querySelector("canvas") as HTMLCanvasElement;
      const copy = document.createElement("canvas");
      copy.width = webgl.width;
      copy.height = webgl.height;
      const context = copy.getContext("2d")!;
      context.drawImage(webgl, 0, 0);
      const scale = webgl.width / webgl.clientWidth;
      const brightness = (along: number) => {
        const screen = host.__flightDeckFocus.graph2ScreenCoords(arrow.x + along, 0.36, arrow.z + 1.4);
        const [r, g, b] = context.getImageData(Math.round(screen.x * scale), Math.round(screen.y * scale), 1, 1).data;
        return r + g + b;
      };
      return { base: brightness(-1.6 * arrow.toward), tip: brightness(1.6 * arrow.toward) };
    }, [arrow, direction] as const);

    const angles = page.getByRole("group", { name: "Viewing angle" });
    await expect(angles.getByRole("button", { name: "Top" })).toHaveAttribute("aria-pressed", "true");
    await cameraAtRest(canvas, "__flightDeckFocus");
    for (const arrow of [out, into]) {
      const painted = await paintedAt(arrow, [0, 1, 0.1]);
      expect(painted.base, `${arrow.direction} base, from the top`).toBeGreaterThan(500);
      expect(painted.tip, `${arrow.direction} tip, from the top`).toBeLessThan(200);
    }
    await angles.getByRole("button", { name: "3D" }).click();
    await expect(angles.getByRole("button", { name: "3D" })).toHaveAttribute("aria-pressed", "true");
    await cameraAtRest(canvas, "__flightDeckFocus");
    for (const arrow of [out, into]) {
      const painted = await paintedAt(arrow, [0.07, 1, 0.9]);
      expect(painted.base, `${arrow.direction} base, in 3D`).toBeGreaterThan(500);
      expect(painted.tip, `${arrow.direction} tip, in 3D`).toBeLessThan(200);
    }
  });

  test("drills down from a selected record, steps back along the trail, refreshes and clears", async ({ page }) => {
    await focusById(page, "RoadmapItem", "13");
    const canvas = page.getByTestId("focus-3d");
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");

    // Click a work slice: the selection panel shows it, with a control to focus on it.
    await clickRecord(page, "568");
    const selection = page.getByRole("complementary", { name: "Selection", exact: true });
    await expect(selection.getByRole("heading", { name: "Design graph regions and local visual overlays" })).toBeVisible();
    await expect(canvas).toHaveAttribute("data-selected-node", "568");
    await selection.getByRole("button", { name: "Focus on this record" }).click();
    await expect(canvas).toHaveAttribute("data-focus-root", "WorkSlice:568");
    const crumbs = page.getByRole("navigation", { name: "Focus path" });
    await expect(crumbs.locator("[aria-current=location]")).toHaveText("Design graph regions and local visual overlays");
    await expect(crumbs.getByRole("button", { name: "Build the GRM flight-deck" })).toBeVisible();
    // The slice's decisions point at it, so they are in the tree; a record not in the bounded
    // snapshot can still be selected and read.
    await clickRecord(page, "951");
    await expect(selection.getByRole("heading", { name: "Review designs with a real delivery workspace" })).toBeVisible();
    await expect(selection.locator(".kind")).toContainText("Decision");

    // Double-clicking a record focuses on it too.
    await clickRecord(page, "951", 2);
    await expect(canvas).toHaveAttribute("data-focus-root", "Decision:951");
    await expect(crumbs.getByRole("button")).toHaveCount(3);

    // Back along the trail to the roadmap item.
    await crumbs.getByRole("button", { name: "Build the GRM flight-deck" }).click();
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");
    await expect(crumbs.getByRole("button")).toHaveCount(1);

    // Refresh fetches the same focus again.
    await page.getByRole("button", { name: "Refresh focus" }).click();
    await expect(page.getByText("Focus refreshed")).toBeVisible();
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");

    await page.getByRole("button", { name: "Clear focus" }).click();
    await expect(page.getByTestId("focus-3d")).toHaveCount(0);
    await expect(graphCanvas(page)).toBeVisible();
    expect((await renderedGraph(page)).nodes).toHaveLength(fixtureSnapshot.nodes.length);
  });

  test("focuses from the selection panel of the graph, and returns to that selection", async ({ page }) => {
    await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById("14").emit("tap");
    });
    const selection = page.getByRole("complementary", { name: "Selection", exact: true });
    await expect(selection.getByRole("heading", { name: "Deliver a secure typed API" })).toBeVisible();
    await selection.getByRole("button", { name: "Focus on this record" }).click();
    const canvas = page.getByTestId("focus-3d");
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:14");
    await expect(page.locator(".focus-summary")).toContainText("links out and in");

    await page.getByRole("navigation", { name: "Focus path" }).getByRole("button", { name: "All records" }).click();
    await expect(page.getByTestId("focus-3d")).toHaveCount(0);
    await expect(selection.getByRole("heading", { name: "Deliver a secure typed API" })).toBeVisible();

    // Schema models are not records: no record focus there (they have a schema focus of their own).
    await openSchemaMode(page);
    await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.nodes().first().emit("tap");
    });
    await expect(page.getByRole("complementary", { name: "Selection", exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Focus on this record" })).toHaveCount(0);
  });

  test("a record that does not exist is reported, and the view can be left", async ({ page }) => {
    await focusById(page, "RoadmapItem", "9999");
    await expect(page.getByRole("alert").filter({ hasText: "Could not focus on RoadmapItem 9999: no RoadmapItem record with id 9999" })).toBeVisible();
    await page.locator(".focus-error").getByRole("button", { name: "Clear focus" }).click();
    await expect(page.getByTestId("focus-3d")).toHaveCount(0);
    await expect(graphCanvas(page)).toBeVisible();
  });
});

test.describe("flight-deck connection bar", () => {
  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  test("the snapshot status shares the tab row instead of taking its own", async ({ page }) => {
    const row = page.locator(".workspace-nav-row");
    await expect(row.locator(".status-line")).toContainText(/fixture snapshot:/i);
    const rowBox = (await row.boundingBox())!;
    const statusBox = (await row.locator(".status-line").boundingBox())!;
    expect(statusBox.y).toBeGreaterThanOrEqual(rowBox.y);
    expect(statusBox.y + statusBox.height).toBeLessThanOrEqual(rowBox.y + rowBox.height);
    await expect(page.locator("main > .status-line")).toHaveCount(0);
  });

  test("hiding the connection bar gives the graph its height and is remembered", async ({ page }) => {
    const shell = page.locator(".graph-shell").first();
    const before = (await shell.boundingBox())!.height;
    await page.getByRole("button", { name: "Hide connection bar" }).click();
    await expect(page.locator("#connection-bar")).toHaveCount(0);
    await expect.poll(async () => (await shell.boundingBox())!.height).toBeGreaterThan(before + 40);
    // The tab row keeps the connection name and the connect switch.
    const compact = page.getByRole("group", { name: "Connection", exact: true });
    await expect(compact.getByRole("button", { name: /^(Connect|Disconnect)$/ })).toBeVisible();
    await expect(page.getByRole("tab", { name: "Data" })).toBeVisible();

    await page.reload();
    await expect(page.getByRole("button", { name: "Show connection bar" })).toBeVisible();
    await expect(page.locator("#connection-bar")).toHaveCount(0);
    await page.getByRole("button", { name: "Show connection bar" }).click();
    await expect(page.locator("#connection-bar")).toBeVisible();
    await expect(page.getByRole("button", { name: "Change connection" })).toBeVisible();
    await page.reload();
    await expect(page.locator("#connection-bar")).toBeVisible();
  });

  test("hiding the query bar gives the graph its height, flags an active filter, and is remembered", async ({ page }) => {
    const shell = page.locator(".graph-shell").first();
    const before = (await shell.boundingBox())!.height;
    await page.getByRole("textbox", { name: "Search" }).fill("a");
    await page.getByRole("button", { name: "Hide query bar" }).click();
    await expect(page.locator("#query-bar")).toHaveCount(0);
    await expect(page.locator(".query-message")).toHaveCount(0);
    await expect.poll(async () => (await shell.boundingBox())!.height).toBeGreaterThan(before + 80);
    // The search still narrows the graph, so the way back says so.
    await expect(page.getByRole("button", { name: "Show query bar (filter active)" })).toBeVisible();

    await page.reload();
    const show = page.getByRole("button", { name: /^Show query bar/ });
    await expect(show).toBeVisible();
    await expect(page.locator("#query-bar")).toHaveCount(0);

    // Schema keeps a way to reopen its panel while the bar is hidden.
    await page.getByLabel("Workspace mode").getByRole("tab", { name: "Schema" }).click();
    await expect(page.getByRole("button", { name: /^Show query bar/ })).toContainText("Filter");
    if (await page.getByRole("button", { name: "Collapse schema panel" }).count()) {
      await page.getByRole("button", { name: "Collapse schema panel" }).click();
    }
    await page.getByRole("button", { name: "Expand schema panel" }).click();
    await expect(schemaPanel(page)).toBeVisible();

    await page.getByLabel("Workspace mode").getByRole("tab", { name: "Data" }).click();
    await page.getByRole("button", { name: /^Show query bar/ }).click();
    await expect(page.locator("#query-bar")).toBeVisible();
    await page.getByRole("button", { name: "Clear" }).click();
    await page.reload();
    await expect(page.locator("#query-bar")).toBeVisible();
  });

  test("a hidden query bar flags an executed query that narrowed the graph", async ({ page }) => {
    const workspace = "flight-deck-demo";
    await page.route("**/api/**", async (route) => {
      const path = new URL(route.request().url()).pathname;
      if (path.endsWith("/query")) {
        await route.fulfill({ json: {
          workspace,
          command: "node.find WorkSlice limit=2",
          kind: "query",
          queryShape: "node.find",
          evidence: { provenance: "service", label: "service-backed typed query", planKind: "node.find", steps: [], indexes: [] },
          result: { ...fixtureSnapshot, workspace, nodes: fixtureSnapshot.nodes.slice(0, 2), edges: [] }
        } });
        return;
      }
      const payload = path.endsWith("/snapshot") ? { ...fixtureSnapshot, workspace }
        : path.endsWith("/visual-projection") ? { ...fixtureVisualProjection, workspace }
        : path.endsWith("/audit/status") ? fixtureSecurityAuditStatus : fixtureSecurityStatus;
      await route.fulfill({ json: payload });
    });
    await page.getByRole("button", { name: "Change connection" }).click();
    const dialog = page.getByRole("dialog", { name: "Connection settings" });
    await dialog.getByLabel("Fixture").uncheck();
    await dialog.getByRole("textbox", { name: "Workspace" }).fill(workspace);
    await dialog.getByRole("button", { name: "Connect", exact: true }).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByText(/service snapshot:/i)).toBeVisible();

    await page.getByRole("textbox", { name: "GRM command" }).fill("node.find WorkSlice limit=2");
    await page.getByRole("button", { name: "Execute", exact: true }).click();
    await expect(page.locator(".query-message")).toContainText("service-backed typed query");
    await page.getByRole("button", { name: "Hide query bar" }).click();
    // No filter is set, but the graph now shows only the query result.
    await expect(page.getByRole("button", { name: "Show query bar (filter active)" })).toBeVisible();
  });
});

test.describe("flight-deck selection panel width", () => {
  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  const panel = (page: Page) => page.getByRole("complementary", { name: "Selection", exact: true });
  const handle = (page: Page) => page.getByRole("separator", { name: "Resize selection details" });
  const width = async (locator: Locator) => Math.round((await locator.boundingBox())!.width);

  async function selectRecord(page: Page, id: string) {
    await renderedGraph(page);
    await page.locator(".graph-canvas").evaluate((element, itemId) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById(itemId).emit("tap");
    }, id);
    await expect(panel(page)).toBeVisible();
  }

  async function dragHandleBy(page: Page, dx: number) {
    const box = (await handle(page).boundingBox())!;
    const x = box.x + box.width / 2;
    const y = box.y + box.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + dx, y + 40, { steps: 12 });
    await page.mouse.up();
  }

  /** The 2D canvas, as Cytoscape sizes it, against the box it is drawn in. */
  async function cytoscapeWidths(page: Page) {
    return page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      return { cy: Math.round(cy.width()), box: Math.round(element.clientWidth), canvas: Math.round(element.querySelector("canvas")!.getBoundingClientRect().width) };
    });
  }

  test("dragging the panel edge resizes panel and graph together, within bounds, and is remembered", async ({ page }) => {
    await selectRecord(page, "13");
    const shell = page.locator(".graph-shell");
    await expect(handle(page)).toHaveAttribute("aria-orientation", "vertical");
    await expect(handle(page)).toHaveAttribute("aria-valuemin", String(SELECTION_PANEL_MIN_WIDTH));
    await expect(handle(page)).toHaveAttribute("aria-valuenow", String(SELECTION_PANEL_DEFAULT_WIDTH));
    await expect(handle(page)).toHaveCSS("cursor", "col-resize");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH);
    expect((await handle(page).boundingBox())!.width).toBeGreaterThanOrEqual(10);
    const shellBefore = await width(shell);
    await page.screenshot({ path: "test-results/selection-panel-2d-default.png" });

    const canvas2d = page.locator(".graph-canvas");
    await sizeSettled(canvas2d, () => dragHandleBy(page, -150));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH + 150);
    await expect.poll(() => width(shell)).toBe(shellBefore - 150);
    await expect(handle(page)).toHaveAttribute("aria-valuenow", String(SELECTION_PANEL_DEFAULT_WIDTH + 150));
    await expect(page.locator("body")).not.toHaveClass(/selection-panel-resizing/);
    // The canvas has followed its box, and nothing was selected as text on the way.
    await expect.poll(async () => { const w = await cytoscapeWidths(page); return w.cy === w.box && w.canvas === w.box; }).toBe(true);
    expect(await page.evaluate(() => String(window.getSelection()))).toBe("");
    expect(await page.evaluate((key) => window.localStorage.getItem(key), SELECTION_PANEL_WIDTH_STORAGE_KEY)).toBe(String(SELECTION_PANEL_DEFAULT_WIDTH + 150));
    // The graph was laid out again for its new box once the drag was over, and still fits in it.
    const graph = await renderedGraph(page);
    const boxWidth = (await cytoscapeWidths(page)).box;
    expect(graph.paintedPixels).toBeGreaterThan(0);
    for (const node of graph.nodes) {
      expect(node.position.x).toBeGreaterThanOrEqual(0);
      expect(node.position.x).toBeLessThanOrEqual(boxWidth);
    }

    await page.reload();
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
    await selectRecord(page, "13");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH + 150);

    // Far past either end, the panel stops at its bounds.
    await sizeSettled(canvas2d, () => dragHandleBy(page, -1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MAX_WIDTH);
    await expect.poll(() => width(shell)).toBeGreaterThanOrEqual(SELECTION_PANEL_GRAPH_RESERVE);
    await page.screenshot({ path: "test-results/selection-panel-2d-widest.png" });
    // The narrowed graph is framed below its toolbar, not under it.
    const clear = await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      const toolbar = element.closest(".graph-shell")!.querySelector(".graph-toolbar")!.getBoundingClientRect();
      return { top: cy.elements().renderedBoundingBox().y1, toolbarBottom: toolbar.bottom - element.getBoundingClientRect().top };
    });
    expect(clear.top).toBeGreaterThanOrEqual(clear.toolbarBottom);
    await sizeSettled(canvas2d, () => dragHandleBy(page, 1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH);
    await page.screenshot({ path: "test-results/selection-panel-2d-narrowest.png" });
    // Nothing in the panel is wider than the panel at its narrowest.
    expect(await panel(page).evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);

    await handle(page).dblclick();
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH);
    expect(await page.evaluate((key) => window.localStorage.getItem(key), SELECTION_PANEL_WIDTH_STORAGE_KEY)).toBe(String(SELECTION_PANEL_DEFAULT_WIDTH));
  });

  test("the arrow keys, Home and End move the panel edge, and the window clamps it", async ({ page }) => {
    await selectRecord(page, "13");
    const shell = page.locator(".graph-shell");
    await handle(page).focus();
    await page.keyboard.press("ArrowLeft");
    await expect(handle(page)).toHaveAttribute("aria-valuenow", String(SELECTION_PANEL_DEFAULT_WIDTH + 16));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH + 16);
    await page.keyboard.press("ArrowRight");
    await page.keyboard.press("ArrowRight");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH - 16);
    await page.keyboard.press("Shift+ArrowLeft");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH + 48);

    await page.keyboard.press("Home");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH);
    await page.keyboard.press("ArrowRight");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH);
    await page.keyboard.press("End");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MAX_WIDTH);
    await page.keyboard.press("ArrowLeft");
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MAX_WIDTH);
    await expect(handle(page)).toBeFocused();

    // A smaller window takes width from the panel before the graph loses its reserve...
    await page.setViewportSize({ width: 1000, height: 900 });
    await expect(handle(page)).toHaveAttribute("aria-valuemax", String(1000 - SELECTION_PANEL_GRAPH_RESERVE));
    await expect.poll(() => width(panel(page))).toBe(1000 - SELECTION_PANEL_GRAPH_RESERVE);
    await expect.poll(() => width(shell)).toBe(SELECTION_PANEL_GRAPH_RESERVE);
    // ...the Schema catalogue beside it takes more...
    await openSchemaMode(page);
    await renderedGraph(page);
    await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.nodes().first().emit("tap");
    });
    await expect(handle(page)).toHaveAttribute("aria-valuemax", String(1000 - 245 - SELECTION_PANEL_GRAPH_RESERVE));
    await expect.poll(() => width(panel(page))).toBe(1000 - 245 - SELECTION_PANEL_GRAPH_RESERVE);
    // ...and a window that grows again gives back the width that was asked for.
    await page.setViewportSize({ width: 1440, height: 1000 });
    const roomAgain = Math.min(SELECTION_PANEL_MAX_WIDTH, 1440 - 245 - SELECTION_PANEL_GRAPH_RESERVE);
    await expect(handle(page)).toHaveAttribute("aria-valuenow", String(roomAgain));
    await expect.poll(() => width(panel(page))).toBe(roomAgain);
    expect(await page.evaluate((key) => window.localStorage.getItem(key), SELECTION_PANEL_WIDTH_STORAGE_KEY)).toBe(String(SELECTION_PANEL_MAX_WIDTH));

    // Stacked below the graph on a narrow screen, the panel has no edge to drag.
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(panel(page)).toBeVisible();
    await expect(handle(page)).toBeHidden();
    await expect.poll(() => width(panel(page))).toBe(390);
  });

  test("the focus view is framed again below its toolbar when the panel edge moves, unless the camera was moved by hand", async ({ page }) => {
    test.setTimeout(TEST_3D_TIMEOUT_MS);
    type Box = { x: number; y: number; z: number; w: number; h: number; d: number };
    type Host = HTMLElement & {
      __flightDeckFocus: { graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number }; cameraPosition(): { x: number; y: number; z: number } };
      __flightDeckFocusLayout: { boxes: Box[] };
    };
    const canvas = page.getByTestId("focus-3d");
    /** Where the highest corner of any box is on screen, against the bottom of the toolbar. */
    const framing = () => canvas.evaluate((element) => {
      const host = element as Host;
      const rect = element.getBoundingClientRect();
      let top = Infinity;
      for (const box of host.__flightDeckFocusLayout.boxes) {
        for (const dx of [-0.5, 0.5]) for (const dz of [-0.5, 0.5]) for (const dy of [-0.5, 0.5]) {
          top = Math.min(top, host.__flightDeckFocus.graph2ScreenCoords(box.x + dx * box.w, box.y + dy * box.h, box.z + dz * box.d).y);
        }
      }
      const toolbar = element.closest(".focus-shell")!.querySelector(".graph-toolbar")!.getBoundingClientRect();
      const camera = host.__flightDeckFocus.cameraPosition();
      return { top, toolbarBottom: toolbar.bottom - rect.top, toolbarTop: toolbar.top - rect.top, height: rect.height, camera: [camera.x, camera.y, camera.z].map((value) => Math.round(value * 100) / 100) };
    });

    await selectRecord(page, "14");
    await panel(page).getByRole("button", { name: "Focus on this record" }).click();
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:14");
    await focusAtRest(page);
    const fits = async () => Number(await canvas.getAttribute("data-fit-generation") ?? 0);
    const wide = await framing();
    expect(wide.top).toBeGreaterThanOrEqual(wide.toolbarBottom);

    // Widest panel: the view is narrow enough for the toolbar to drop under the breadcrumb, and
    // the tree is framed again under where the toolbar is now.
    const fitsWide = await fits();
    await sizeSettled(canvas, () => dragHandleBy(page, -1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MAX_WIDTH);
    expect(await fits()).toBeGreaterThan(fitsWide);
    await focusAtRest(page);
    const narrow = await framing();
    expect(narrow.toolbarTop).toBeGreaterThan(wide.toolbarTop);
    expect(narrow.camera).not.toEqual(wide.camera);
    expect(narrow.top).toBeGreaterThanOrEqual(narrow.toolbarBottom);
    expect(narrow.top).toBeLessThan(narrow.toolbarBottom + narrow.height / 3);
    await page.screenshot({ path: "test-results/selection-panel-focus-widest-fixed.png" });

    // A camera the reader has moved is left where they put it.
    const box = (await canvas.boundingBox())!;
    await page.mouse.move(box.x + box.width / 2, box.y + box.height * 0.7);
    await page.mouse.wheel(0, -400);
    await expect.poll(async () => (await framing()).camera).not.toEqual(narrow.camera);
    await focusAtRest(page);
    const zoomed = await framing();
    // The view answers its new size (the generation moves on) without framing the tree again.
    const fitsZoomed = await fits();
    await sizeSettled(canvas, () => dragHandleBy(page, 1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH);
    await focusAtRest(page);
    expect(await fits()).toBe(fitsZoomed);
    expect((await framing()).camera).toEqual(zoomed.camera);

    // Fit takes the view back, and from then on it follows the size again.
    await page.getByRole("button", { name: "Fit", exact: true }).click();
    await expect.poll(fits).toBe(fitsZoomed + 1);
    await focusAtRest(page);
    const fitted = await framing();
    expect(fitted.camera).not.toEqual(zoomed.camera);
    expect(fitted.top).toBeGreaterThanOrEqual(fitted.toolbarBottom);
    await sizeSettled(canvas, () => dragHandleBy(page, -300));
    // At least once: a slow drag can hold still long enough to be answered on the way.
    expect(await fits()).toBeGreaterThan(fitsZoomed + 1);
    await focusAtRest(page);
    const again = await framing();
    expect(again.camera).not.toEqual(fitted.camera);
    expect(again.top).toBeGreaterThanOrEqual(again.toolbarBottom);
  });

  test("the panel edge works in 3D, the focus view, Schema and the Design preview, and Audit has none", async ({ page }) => {
    test.setTimeout(TEST_3D_TIMEOUT_MS);
    await selectRecord(page, "14");
    await handle(page).focus();
    await page.keyboard.press("Home");

    // 3D
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d").locator("canvas").first();
    await expect(canvas3d).toBeVisible({ timeout: 15_000 });
    await layoutSettled3d(page);
    await expect(panel(page)).toBeVisible();
    const before3d = await width(canvas3d);
    await dragHandleBy(page, -200);
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH + 200);
    await expect.poll(() => width(canvas3d)).toBe(before3d - 200);
    expect(await canvas3d.evaluate((element) => Math.round(element.getBoundingClientRect().width) === Math.round((element as HTMLCanvasElement).closest("[data-testid='graph-3d']")!.clientWidth))).toBe(true);

    // Focus view
    await panel(page).getByRole("button", { name: "Focus on this record" }).click();
    const focusCanvas = page.getByTestId("focus-3d").locator("canvas").first();
    await expect(page.getByTestId("focus-3d")).toHaveAttribute("data-focus-root", "RoadmapItem:14");
    await expect(focusCanvas).toBeVisible();
    await expect(panel(page)).toBeVisible();
    const focusView = page.getByTestId("focus-3d");
    await focusAtRest(page);
    await sizeSettled(focusView, () => handle(page).dblclick());
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_DEFAULT_WIDTH);
    await focusAtRest(page);
    await page.screenshot({ path: "test-results/selection-panel-focus-default.png" });
    const beforeFocus = await width(focusCanvas);
    await sizeSettled(focusView, () => dragHandleBy(page, -1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MAX_WIDTH);
    await expect.poll(() => width(focusCanvas)).toBe(beforeFocus - (SELECTION_PANEL_MAX_WIDTH - SELECTION_PANEL_DEFAULT_WIDTH));
    await focusAtRest(page);
    await page.screenshot({ path: "test-results/selection-panel-focus-widest.png" });
    await sizeSettled(focusView, () => dragHandleBy(page, 1200));
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH);
    await expect.poll(() => width(focusCanvas)).toBe(beforeFocus + (SELECTION_PANEL_DEFAULT_WIDTH - SELECTION_PANEL_MIN_WIDTH));
    await focusAtRest(page);
    await page.screenshot({ path: "test-results/selection-panel-focus-narrowest.png" });
    await page.getByRole("navigation", { name: "Focus path" }).getByRole("button", { name: "All records" }).click();
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "2D" }).click();

    // Audit drops the selection, so there is no panel there and no edge left behind.
    await page.getByLabel("Workspace mode").getByRole("tab", { name: "Audit" }).click();
    await expect(page.getByRole("region", { name: "Execution events" })).toBeVisible();
    await expect(panel(page)).toHaveCount(0);
    await expect(handle(page)).toHaveCount(0);
    expect(await page.locator(".flight-deck").evaluate((element) => (element as HTMLElement).style.getPropertyValue("--selection-panel-width"))).toBe("");

    // Schema, with the catalogue open on the other side.
    await openSchemaMode(page);
    await renderedGraph(page);
    await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.nodes().first().emit("tap");
    });
    await expect(panel(page)).toBeVisible();
    const catalogueWidth = await width(schemaPanel(page));
    const schemaShell = await width(page.locator(".graph-shell"));
    const schemaPanelWidth = await width(panel(page));
    await dragHandleBy(page, -100);
    await expect.poll(() => width(panel(page))).toBe(schemaPanelWidth + 100);
    await expect.poll(() => width(page.locator(".graph-shell"))).toBe(schemaShell - 100);
    await expect.poll(() => width(schemaPanel(page))).toBe(catalogueWidth);
    await expect.poll(async () => { const w = await cytoscapeWidths(page); return w.cy === w.box; }).toBe(true);
    await page.screenshot({ path: "test-results/selection-panel-schema.png" });

    // Design preview: the edge runs beside the preview graph, below the preview heading.
    await openDesignMode(page);
    await renderedGraph(page);
    await page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById("13").emit("tap");
    });
    await expect(panel(page)).toBeVisible();
    await handle(page).focus();
    await page.keyboard.press("Home");
    const designShell = await width(page.locator(".graph-shell"));
    await dragHandleBy(page, -120);
    await expect.poll(() => width(panel(page))).toBe(SELECTION_PANEL_MIN_WIDTH + 120);
    await expect.poll(() => width(page.locator(".graph-shell"))).toBe(designShell - 120);
    const handleBox = (await handle(page).boundingBox())!;
    const panelBox = (await panel(page).boundingBox())!;
    expect(Math.abs(handleBox.x + handleBox.width / 2 - panelBox.x)).toBeLessThanOrEqual(1);
    expect(Math.abs(handleBox.y - panelBox.y)).toBeLessThanOrEqual(1);
    expect(Math.abs(handleBox.height - panelBox.height)).toBeLessThanOrEqual(1);
    await page.screenshot({ path: "test-results/selection-panel-design.png" });
  });
});

test.describe("flight-deck status lanes", () => {
  // Two of these switch to 3D, whose layout alone takes four seconds a rebuild.
  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  type Box = { x1: number; y1: number; x2: number; y2: number };
  const inside = (inner: Box, outer: Box, slack = 1) =>
    inner.x1 >= outer.x1 - slack && inner.y1 >= outer.y1 - slack && inner.x2 <= outer.x2 + slack && inner.y2 <= outer.y2 + slack;
  const apart = (a: Box, b: Box) => a.x2 <= b.x1 || b.x2 <= a.x1 || a.y2 <= b.y1 || b.y2 <= a.y1;

  /** Puts the Data graph into ordered bands for a model and field, through the Design tab. */
  async function showBands(page: Page, model: string, field: string, more: { label: string; value: string }[] = []) {
    await openDesignMode(page);
    await page.getByRole("group", { name: "Visual layout strategy" }).getByRole("button", { name: "Ordered bands" }).click();
    await page.getByLabel("Band model").selectOption(model);
    await page.getByLabel("Order bands by").selectOption(field);
    for (const { label, value } of more) await page.getByLabel(label).selectOption(value);
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(page.getByLabel("Status lanes")).toBeVisible();
  }

  /** What the 2D ordered bands have drawn, or null while the graph is being rebuilt. */
  async function bandGraph(page: Page) {
    return page.locator(".graph-canvas").evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg?: { cy?: Core } })._cyreg?.cy;
      if (!cy || cy.destroyed() || document.querySelector(".rendering-overlay") || cy.nodes(".band-lane").length === 0) return null;
      const box = (node: ReturnType<Core["nodes"]>[number], includeLabels: boolean) => {
        const b = node.renderedBoundingBox({ includeLabels, includeOverlays: false });
        return { x1: b.x1, y1: b.y1, x2: b.x2, y2: b.y2 };
      };
      const toolbar = document.querySelector(".graph-toolbar") as HTMLElement;
      const all = cy.elements().renderedBoundingBox();
      return {
        zoom: cy.zoom(), pan: cy.pan(), width: cy.width(), height: cy.height(),
        extent: { x1: all.x1, y1: all.y1, x2: all.x2, y2: all.y2 },
        toolbarBottom: toolbar.getBoundingClientRect().bottom - element.getBoundingClientRect().top,
        bands: cy.nodes(".band-lane").map((node) => ({ key: node.id().replace("band-lane:", ""), label: String(node.data("label")), outlined: node.hasClass("band-lane-outline"), box: box(node, false) })),
        bandHeaders: cy.nodes(".band-header").not(".band-status-header").map((node) => ({ key: node.id(), box: box(node, true) })),
        statusLanes: cy.nodes(".band-status-lane").map((node) => ({ key: String(node.data("statusGroup")), label: String(node.data("label")), color: String(node.data("color")), count: Number(node.data("count")), box: box(node, false) })),
        statusHeaders: cy.nodes(".band-status-header").map((node) => ({ key: String(node.data("statusGroup")), label: node.style("label") as string, box: box(node, true) })),
        cards: cy.nodes(".band-card").map((node) => ({ id: node.id(), statusGroup: String(node.data("statusGroup")), status: String((node.data("props") as { status?: string }).status), position: node.renderedPosition(), box: box(node, false) }))
      };
    });
  }

  /** The drawn bands once they show the given status lanes, by label and in drawing order. */
  async function bandsWithLanes(page: Page, labels: string[]) {
    await expect.poll(async () => (await bandGraph(page))?.statusLanes.map((lane) => lane.label) ?? null).toEqual(labels);
    return (await bandGraph(page))!;
  }

  test("2D status lanes cross the bands in the order, labels and colours of the status groups", async ({ page }) => {
    await showBands(page, "WorkSlice", "readiness");
    // Off until asked for, as the 3D floors are.
    await expect(page.getByLabel("Status lanes")).toHaveValue("none");
    const plain = await bandsWithLanes(page, []);
    expect(plain.bands.map((band) => band.label)).toEqual(["Completed", "readiness 2", "readiness 3", "readiness 4"]);
    expect(plain.bands.every((band) => !band.outlined)).toBe(true);

    await page.getByLabel("Status lanes").selectOption("status");
    const drawn = await bandsWithLanes(page, ["done", "in progress", "planned"]);
    await expect(page.locator(".graph-toolbar").getByRole("status")).toHaveText("4 bands by readiness, 3 status lanes");
    await page.screenshot({ path: "test-results/status-lanes-2d.png" });

    // The same groups, colours and counts as the shared rule gives the fixture's work slices.
    const groups = groupByStatus(fixtureSnapshot.nodes.filter((node) => node.model === "WorkSlice")).groups;
    expect(drawn.statusLanes.map((lane) => [lane.key, lane.label, lane.color, lane.count])).toEqual(groups.map((group) => [group.key, group.label, group.color, group.memberIds.length]));
    // The bands are still there, in the same order, each now an outline around the tinted lanes.
    expect(drawn.bands.map((band) => band.label)).toEqual(plain.bands.map((band) => band.label));
    expect(drawn.bands.every((band) => band.outlined)).toBe(true);
    for (let i = 1; i < drawn.bands.length; i += 1) expect(drawn.bands[i].box.x1).toBeGreaterThan(drawn.bands[i - 1].box.x2);

    // Lanes run top to bottom in group order without overlapping, and span every band.
    for (let i = 1; i < drawn.statusLanes.length; i += 1) expect(drawn.statusLanes[i].box.y1).toBeGreaterThan(drawn.statusLanes[i - 1].box.y2);
    for (const lane of drawn.statusLanes) {
      expect(lane.box.x1).toBeLessThan(drawn.bands[0].box.x1);
      expect(lane.box.x2).toBeGreaterThanOrEqual(drawn.bands.at(-1)!.box.x2 - 1);
    }

    // Every card is inside the lane of its own status group, and inside its band.
    expect(drawn.cards).toHaveLength(fixtureSnapshot.nodes.filter((node) => node.model === "WorkSlice").length);
    for (const card of drawn.cards) {
      expect(card.statusGroup, card.id).toBe(statusGroup(card.status));
      const lane = drawn.statusLanes.find((entry) => entry.key === card.statusGroup)!;
      expect(inside(card.box, lane.box), `${card.id} in the ${lane.label} lane`).toBe(true);
      expect(drawn.bands.filter((band) => inside(card.box, band.box)), `${card.id} in one band`).toHaveLength(1);
    }
    // A blocked slice is in hand: it sits in the "in progress" lane, in the band of its readiness.
    const blocked = drawn.cards.find((card) => card.id === "572")!;
    expect(blocked.status).toBe("blocked");
    expect(inside(blocked.box, drawn.statusLanes[1].box)).toBe(true);
    expect(inside(blocked.box, drawn.bands.find((band) => band.label === "readiness 2")!.box)).toBe(true);
    // Within a lane the records keep the band order: readiness never falls from left to right.
    for (const lane of drawn.statusLanes) {
      const leftToRight = drawn.cards.filter((card) => card.statusGroup === lane.key).sort((a, b) => a.position.x - b.position.x);
      const readiness = leftToRight.map((card) => Number(fixtureSnapshot.nodes.find((node) => node.id === card.id)!.props.readiness));
      expect(readiness, lane.label).toEqual([...readiness].sort((a, b) => a - b));
    }

    // Labels: each lane's is in the gutter of its own lane, left of the first band; each band's
    // is over its own band and above the first lane; none overlaps another, and none is cut off.
    expect(drawn.statusHeaders.map((header) => header.label)).toEqual(["done", "in progress", "planned"]);
    for (const header of drawn.statusHeaders) {
      const lane = drawn.statusLanes.find((entry) => entry.key === header.key)!;
      expect(inside(header.box, lane.box), `${header.label} label inside its lane`).toBe(true);
      expect(header.box.x2).toBeLessThan(drawn.bands[0].box.x1);
    }
    drawn.bandHeaders.forEach((header, i) => {
      expect(header.box.x1).toBeGreaterThanOrEqual(drawn.bands[i].box.x1);
      expect(header.box.x2).toBeLessThanOrEqual(drawn.bands[i].box.x2);
      expect(header.box.y2).toBeLessThanOrEqual(drawn.statusLanes[0].box.y1);
    });
    const labels = [...drawn.statusHeaders, ...drawn.bandHeaders].map((header) => header.box);
    for (let i = 0; i < labels.length; i += 1) for (let j = i + 1; j < labels.length; j += 1) expect(apart(labels[i], labels[j]), `labels ${i} and ${j}`).toBe(true);
    // The whole drawing is in view, clear of the toolbar.
    expect(drawn.extent.y1).toBeGreaterThanOrEqual(drawn.toolbarBottom);
    expect(inside(drawn.extent, { x1: 0, y1: 0, x2: drawn.width, y2: drawn.height })).toBe(true);
  });

  test("3D floors hold each record on the floor of its 2D lane, and the choice is one setting", async ({ page }) => {
    await showBands(page, "WorkSlice", "readiness");
    await page.getByLabel("Status lanes").selectOption("status");
    const drawn = await bandsWithLanes(page, ["done", "in progress", "planned"]);
    const laneOf = new Map(drawn.cards.map((card) => [card.id, card.statusGroup]));

    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    const canvas3d = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    // "Lanes: status" in 2D is "Floors: status" in 3D.
    await expect(page.getByLabel("Floors")).toHaveValue("status");
    const plan = await canvas3d.evaluate((element) => {
      const boxes = (element as HTMLElement & { __flightDeck3dBoxes: { floors: { keys: string[]; labels: string[]; colors: string[] }; floorOf: Map<string, string>; boxes: { label: string }[] } }).__flightDeck3dBoxes;
      return { floors: boxes.floors, floorOf: [...boxes.floorOf], boxes: boxes.boxes.map((box) => box.label) };
    });
    // Floors bottom to top are the lanes bottom to top, with the same labels and colours.
    expect([...plan.floors.keys].reverse()).toEqual(drawn.statusLanes.map((lane) => lane.key));
    expect([...plan.floors.labels].reverse()).toEqual(drawn.statusLanes.map((lane) => lane.label));
    expect([...plan.floors.colors].reverse()).toEqual(drawn.statusLanes.map((lane) => lane.color));
    expect(plan.boxes).toEqual(drawn.bands.map((band) => band.label));
    const floorOf = new Map(plan.floorOf);
    for (const [id, lane] of laneOf) expect(floorOf.get(id), id).toBe(lane);
    await cameraAtRest(canvas3d);
    await page.screenshot({ path: "test-results/status-lanes-3d.png" });

    // Switched off in 3D, the lanes are off in 2D too.
    await layoutRebuilt3d(page, () => page.getByLabel("Floors").selectOption("none"));
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "2D" }).click();
    await expect(page.getByLabel("Status lanes")).toHaveValue("none");
    await bandsWithLanes(page, []);
  });

  test("a model that is no roadmap gets lanes by its own status, in rows as well as columns", async ({ page }) => {
    await showBands(page, "SecurityRequirement", "priority");
    await page.getByLabel("Status lanes").selectOption("status");
    const drawn = await bandsWithLanes(page, ["in progress", "planned"]);
    expect(drawn.bands.map((band) => band.label)).toEqual(["recommended", "required"]);
    const requirements = fixtureSnapshot.nodes.filter((node) => node.model === "SecurityRequirement");
    expect(drawn.cards.map((card) => card.id).sort()).toEqual(requirements.map((node) => node.id).sort());
    for (const card of drawn.cards) {
      // "partial" and "active" are both in progress.
      expect(card.statusGroup).toBe(statusGroup(card.status));
      expect(inside(card.box, drawn.statusLanes.find((lane) => lane.key === card.statusGroup)!.box), card.id).toBe(true);
    }
    expect(drawn.cards.filter((card) => card.status === "partial").every((card) => card.statusGroup === "active")).toBe(true);
    await page.screenshot({ path: "test-results/status-lanes-2d-requirements.png" });

    // Top to bottom bands: the lanes become columns, left to right in the same order.
    await openDesignMode(page);
    await page.getByLabel("Band orientation").selectOption("rows");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect.poll(async () => {
      const graph = await bandGraph(page);
      return graph && graph.statusLanes.length === 2 && graph.bands.length === 2 && graph.bands[1].box.y1 > graph.bands[0].box.y2;
    }).toBe(true);
    const rows = (await bandGraph(page))!;
    expect(rows.statusLanes.map((lane) => lane.label)).toEqual(["in progress", "planned"]);
    expect(rows.statusLanes[1].box.x1).toBeGreaterThan(rows.statusLanes[0].box.x2);
    for (const header of rows.statusHeaders) {
      const lane = rows.statusLanes.find((entry) => entry.key === header.key)!;
      expect(inside(header.box, lane.box), `${header.label} label inside its lane`).toBe(true);
      expect(header.box.y2).toBeLessThan(rows.bands[0].box.y1);
    }
    for (const card of rows.cards) {
      expect(inside(card.box, rows.statusLanes.find((lane) => lane.key === card.statusGroup)!.box), card.id).toBe(true);
    }
  });

  test("records with no status leave the bands as they were, and the lanes cannot be switched on", async ({ page }) => {
    await showBands(page, "SecurityControl", "layer");
    const before = await bandsWithLanes(page, []);
    await page.getByLabel("Status lanes").selectOption("status");
    await bandsWithLanes(page, ["in progress", "planned"]);

    // Read the status from a field that holds none: every record is then without a status.
    await openDesignMode(page);
    await page.getByLabel("Band status field").selectOption("securityControlId");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(page.getByLabel("Status lanes")).toBeDisabled();
    await expect(page.getByLabel("Status lanes")).toHaveValue("none");
    const after = await bandsWithLanes(page, []);
    expect(after.bands).toEqual(before.bands);
    expect(after.cards.map((card) => [card.id, card.position])).toEqual(before.cards.map((card) => [card.id, card.position]));
    expect(after.cards.every((card) => card.statusGroup === "none")).toBe(true);
  });

  test("a card cannot be dragged out of its status lane or its band, and Fit and a resize frame the bands alike", async ({ page }) => {
    await showBands(page, "WorkSlice", "readiness");
    await page.getByLabel("Status lanes").selectOption("status");
    const drawn = await bandsWithLanes(page, ["done", "in progress", "planned"]);
    const framed = { zoom: drawn.zoom, pan: drawn.pan };
    const near = (a: typeof framed, b: typeof framed) =>
      Math.abs(a.zoom - b.zoom) < 0.002 && Math.abs(a.pan.x - b.pan.x) < 1 && Math.abs(a.pan.y - b.pan.y) < 1;

    // Drag a planned card up and to the left, far past the done lane and the first band.
    const card = drawn.cards.find((entry) => entry.statusGroup === "planned")!;
    const canvas = (await page.locator(".graph-canvas").boundingBox())!;
    await page.mouse.move(canvas.x + card.position.x, canvas.y + card.position.y);
    await page.mouse.down();
    await page.mouse.move(canvas.x + drawn.statusLanes[0].box.x1 + 40, canvas.y + drawn.statusLanes[0].box.y1 + 30, { steps: 16 });
    await page.mouse.up();
    await expect(page.getByLabel("Arrangement moved", { exact: true })).toHaveText("*");
    const moved = (await bandGraph(page))!;
    const held = moved.cards.find((entry) => entry.id === card.id)!;
    expect(held.position).not.toEqual(card.position);
    expect(inside(held.box, moved.statusLanes.find((lane) => lane.key === "planned")!.box)).toBe(true);
    const band = drawn.bands.find((entry) => inside(card.box, entry.box))!;
    expect(inside(held.box, moved.bands.find((entry) => entry.key === band.key)!.box)).toBe(true);

    // Back to the automatic layout: framed exactly as it first was.
    await page.getByRole("button", { name: "Restore automatic layout" }).click();
    await expect.poll(async () => { const graph = await bandGraph(page); return graph ? near(graph, framed) : false; }).toBe(true);

    // A resize and back again ends at the first frame, and so does Fit after a zoom.
    const canvas2d = page.locator(".graph-canvas");
    await sizeSettled(canvas2d, () => page.setViewportSize({ width: 1180, height: 860 }));
    const narrow = (await bandGraph(page))!;
    expect(narrow.extent.y1).toBeGreaterThanOrEqual(narrow.toolbarBottom);
    expect(inside(narrow.extent, { x1: 0, y1: 0, x2: narrow.width, y2: narrow.height })).toBe(true);
    await sizeSettled(canvas2d, () => page.setViewportSize({ width: 1440, height: 1000 }));
    await expect.poll(async () => { const graph = await bandGraph(page); return graph ? near(graph, framed) : false; }).toBe(true);

    await canvas2d.evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.zoom(cy.zoom() * 1.7);
    });
    await page.getByRole("button", { name: "Fit", exact: true }).click();
    await expect.poll(async () => { const graph = await bandGraph(page); return graph ? near(graph, framed) : false; }).toBe(true);
  });
});

// Focus can be opened from every view of the records, and clearing it shows that view as it
// was left: the same arrangement, framing and selection, without a rebuild.
test.describe("flight-deck focus from every view", () => {
  type Vec = { x: number; y: number; z: number };
  type Host3d = HTMLElement & {
    __flightDeck3d: {
      camera(): { position: Vec };
      controls(): { target: Vec };
      graphData(): { nodes: (Vec & { id: string; render: { id: string; anchorId?: string; model: string; label: string } })[] };
      graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number };
    };
    __flightDeck3dSelectionRing?: { visible: boolean };
  };

  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
    await page.goto("/");
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await expect(graphCanvas(page)).toBeVisible({ timeout: 15_000 });
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  const selectionPanel = (page: Page) => page.getByRole("complementary", { name: "Selection", exact: true });
  const focusCanvas = (page: Page) => page.getByTestId("focus-3d");
  // The view the focus was opened from: the first canvas, in front of or behind the focus view.
  const canvas2d = (page: Page) => page.locator(".graph-canvas").first();

  // Where every record is, how the canvas is framed and what is selected in it.
  async function arrangement2d(page: Page) {
    const read = () => canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg?: { cy?: Core } })._cyreg?.cy;
      if (!cy || cy.destroyed() || document.querySelector(".rendering-overlay")) return null;
      const round = (value: number) => Math.round(value * 1000) / 1000;
      return JSON.stringify({
        zoom: round(cy.zoom()),
        pan: { x: round(cy.pan().x), y: round(cy.pan().y) },
        selected: cy.$(":selected").map((item) => item.id()),
        positions: cy.nodes().map((node) => [node.id(), round(node.position().x), round(node.position().y)])
      });
    });
    // Selecting a record opens the selection panel, which resizes the canvas and can run the
    // layout again: wait until two readings in a row agree.
    let last: string | null = null;
    await expect.poll(async () => {
      const now = await read();
      const stable = now !== null && now === last;
      last = now;
      return stable;
    }, { timeout: LAYOUT_TIMEOUT_MS }).toBe(true);
    return JSON.parse(last!) as { zoom: number; pan: { x: number; y: number }; selected: string[]; positions: [string, number, number][] };
  }

  // The middle of a drawn node, when nothing else is drawn or laid over it there.
  async function findNode2d(page: Page, ids: string[]) {
    return canvas2d(page).evaluate((element, candidates) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core & { renderer(): { findNearestElement(x: number, y: number, interactive: boolean, touch: boolean): { id(): string } | undefined } } } })._cyreg.cy;
      const rect = element.getBoundingClientRect();
      for (const id of candidates) {
        const node = cy.getElementById(id);
        if (node.empty()) continue;
        const at = node.renderedPosition();
        const point = { id, x: rect.left + at.x, y: rect.top + at.y };
        const top = document.elementFromPoint(point.x, point.y);
        if (!top || !element.contains(top)) continue;
        if (cy.renderer().findNearestElement(node.position().x, node.position().y, true, false)?.id() === id) return point;
      }
      return null;
    }, ids);
  }

  async function pointOfNode2d(page: Page, ids: string[]) {
    const found = await findNode2d(page, ids);
    expect(found, `one of ${ids.join(", ")} can be clicked`).not.toBeNull();
    return found!;
  }

  const labelOf = (id: string) => fixtureSnapshot.nodes.find((node) => node.id === id.replace("visual-container:", ""))!.label;

  // Selects one of the given records with a real click, and returns the one selected. The
  // first selection opens the selection panel, which resizes the canvas and can lay it out
  // again, so the record is chosen (and clicked) once that has happened: it is then known to
  // be in the clear, away from the toolbar.
  async function selectNode2d(page: Page, ids: string[]) {
    const first = await pointOfNode2d(page, ids);
    await page.mouse.click(first.x, first.y);
    await expect(selectionPanel(page)).toBeVisible();
    await arrangement2d(page);
    // Still in the clear: it is selected. (A second click on it would be a double-click.)
    if (await findNode2d(page, [first.id])) return first.id;
    const point = await pointOfNode2d(page, ids.filter((id) => id !== first.id));
    await page.mouse.click(point.x, point.y);
    await expect(selectionPanel(page).getByRole("heading", { name: labelOf(point.id) })).toBeVisible();
    await arrangement2d(page);
    return point.id;
  }

  async function doubleClickNode2d(page: Page, id: string) {
    const point = await pointOfNode2d(page, [id]);
    await page.mouse.dblclick(point.x, point.y);
  }

  // The selection panel's left edge. Dragging it left widens the panel and narrows the graph.
  const panelEdge = (page: Page) => page.getByRole("separator", { name: "Resize selection details" });
  async function dragPanelEdgeBy(page: Page, dx: number) {
    const box = (await panelEdge(page).boundingBox())!;
    const x = box.x + box.width / 2;
    const y = box.y + box.height / 2;
    await page.mouse.move(x, y);
    await page.mouse.down();
    await page.mouse.move(x + dx, y + 40, { steps: 12 });
    await page.mouse.up();
  }
  async function setPanelWidth(page: Page, width: number) {
    const now = Math.round((await selectionPanel(page).boundingBox())!.width);
    if (now !== width) await dragPanelEdgeBy(page, now - width);
    await expect.poll(async () => Math.round((await selectionPanel(page).boundingBox())!.width)).toBe(width);
  }

  // Whether everything drawn on the 2D canvas is inside it.
  const framed2d = (page: Page) => canvas2d(page).evaluate((element) => {
    const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
    const box = cy.elements().renderedBoundingBox();
    return box.x1 >= 0 && box.y1 >= 0 && box.x2 <= cy.width() && box.y2 <= cy.height() && Math.round(cy.width()) === Math.round(element.clientWidth);
  });

  const LEAVE = ["button", "escape", "crumb"] as const;
  async function leaveFocus(page: Page, how: (typeof LEAVE)[number]) {
    if (how === "button") await page.getByRole("button", { name: "Clear focus" }).click();
    else if (how === "escape") await page.keyboard.press("Escape");
    else await page.getByRole("navigation", { name: "Focus path" }).getByRole("button", { name: "All records" }).click();
    await expect(focusCanvas(page)).toHaveCount(0);
  }

  // Opens the focus view on a selected record, checks the view behind it is kept, and leaves.
  async function roundTrip2d(page: Page, options: { record: string; root: string; enter: "double-click" | "panel"; leave: (typeof LEAVE)[number]; heading: string }) {
    await expect(selectionPanel(page).getByRole("heading", { name: options.heading })).toBeVisible();
    const before = await arrangement2d(page);
    expect(before.selected).toEqual([options.record]);
    if (options.enter === "double-click") await doubleClickNode2d(page, options.record);
    else await selectionPanel(page).getByRole("button", { name: "Focus on this record" }).click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", options.root);
    // The view is still there, behind the focus view: out of sight and out of reach.
    await expect(page.locator(".graph-stage-layer.parked")).toHaveCount(1);
    await expect(canvas2d(page)).toBeHidden();
    await expect(page.locator(".graph-stage-layer.parked")).toHaveAttribute("inert", "");
    await leaveFocus(page, options.leave);
    await expect(canvas2d(page)).toBeVisible();
    expect(await arrangement2d(page)).toEqual(before);
    await expect(selectionPanel(page).getByRole("heading", { name: options.heading })).toBeVisible();
    await expect(page.locator(".selection-reticule")).toHaveCSS("opacity", "1");
  }

  test("2D edge network: a double-click focuses even when the first click moves the record", async ({ page }) => {
    // With nothing selected, the first click of a double-click opens the selection panel, the
    // canvas narrows and the force layout runs again: the record is no longer under the
    // pointer for the second click. It is still the record that is focused on.
    await renderedGraph(page);
    await expect(selectionPanel(page)).toHaveCount(0);
    const point = await pointOfNode2d(page, ["14", "13", "15", "16", "17"]);
    await page.mouse.dblclick(point.x, point.y);
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `RoadmapItem:${point.id}`);
    await leaveFocus(page, "button");
    // Back in the graph, on that record: selected in the panel and marked on the canvas.
    await expect(selectionPanel(page).getByRole("heading", { name: labelOf(point.id) })).toBeVisible();
    expect((await arrangement2d(page)).selected).toEqual([point.id]);
    await expect(page.locator(".selection-reticule")).toHaveCSS("opacity", "1");
  });

  test("2D: a new canvas size reframes a force layout without moving its records, and lays a grid out again", async ({ page }) => {
    await renderedGraph(page);
    const canvas = canvas2d(page);
    const before = await arrangement2d(page);
    // Selecting a record opens the selection panel, which narrows the canvas.
    const point = await pointOfNode2d(page, ["14", "13", "15", "16", "17"]);
    await sizeSettled(canvas, async () => {
      await page.mouse.click(point.x, point.y);
      await expect(selectionPanel(page)).toBeVisible();
    });
    const selected = await arrangement2d(page);
    expect(selected.positions).toEqual(before.positions);
    expect(selected.selected).toEqual([point.id]);
    // The framing did follow the canvas: everything is still in view, at another zoom or pan.
    expect({ zoom: selected.zoom, pan: selected.pan }).not.toEqual({ zoom: before.zoom, pan: before.pan });
    expect(await framed2d(page)).toBe(true);
    // Dragging the panel's edge is the same: a new frame, the same arrangement.
    await sizeSettled(canvas, () => dragPanelEdgeBy(page, -220));
    expect((await arrangement2d(page)).positions).toEqual(before.positions);
    expect(await framed2d(page)).toBe(true);

    // A grid is arranged to the shape of the canvas, so it is laid out again for a new one.
    await page.getByRole("combobox", { name: "Layout", exact: true }).selectOption("grid");
    await renderedGraph(page);
    const grid = await arrangement2d(page);
    await sizeSettled(canvas2d(page), () => dragPanelEdgeBy(page, 220));
    const regrid = await arrangement2d(page);
    expect(regrid.positions).not.toEqual(grid.positions);
    expect(await framed2d(page)).toBe(true);
  });

  test("2D: a view kept behind the focus is not laid out again when the panel is dragged, and is framed for its new size on return", async ({ page }) => {
    const layout = page.getByRole("combobox", { name: "Layout", exact: true });
    for (const style of ["force", "grid"]) {
      await test.step(style, async () => {
        await layout.selectOption(style);
        await renderedGraph(page);
        const record = await selectNode2d(page, ["14", "13", "15", "16", "17"]);
        const canvas = canvas2d(page);
        await sizeAtRest(canvas);
        const before = await arrangement2d(page);
        const sizeAnswered = await canvas.getAttribute("data-size-generation");
        await selectionPanel(page).getByRole("button", { name: "Focus on this record" }).click();
        await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `RoadmapItem:${record}`);
        await focusAtRest(page);
        // Wider, then wider again: the focus view answers each new size; the view behind it does nothing.
        await sizeSettled(focusCanvas(page), () => dragPanelEdgeBy(page, -160));
        await sizeSettled(focusCanvas(page), () => dragPanelEdgeBy(page, -90));
        await expect(canvas).toBeHidden();
        expect(await arrangement2d(page)).toEqual(before);
        expect(await canvas.getAttribute("data-size-generation")).toBe(sizeAnswered);

        await leaveFocus(page, "button");
        await sizeAtRest(canvas);
        const after = await arrangement2d(page);
        // No record has moved, in a grid either: on return the view is only framed again, for
        // the size the canvas has now.
        expect(after.positions).toEqual(before.positions);
        expect(after.selected).toEqual(before.selected);
        expect({ zoom: after.zoom, pan: after.pan }).not.toEqual({ zoom: before.zoom, pan: before.pan });
        expect(await framed2d(page)).toBe(true);
        expect(Number(await canvas.getAttribute("data-size-generation"))).toBe(Number(sizeAnswered) + 1);
        await expect(page.locator(".selection-reticule")).toHaveCSS("opacity", "1");

        // Back to the default width and nothing selected, for the next layout.
        await sizeSettled(canvas, () => dragPanelEdgeBy(page, 250));
        await canvas.evaluate((element) => {
          const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
          cy.elements().unselect();
          cy.emit("tap");
        });
        await expect(selectionPanel(page)).toHaveCount(0);
      });
    }
  });

  test("the focus tree is framed clear of the toolbar, the summary and the legend at every panel width", async ({ page }) => {
    await canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById("13").emit("tap");
    });
    await selectionPanel(page).getByRole("button", { name: "Focus on this record" }).click();
    const canvas = focusCanvas(page);
    await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");
    for (const width of [SELECTION_PANEL_MIN_WIDTH, SELECTION_PANEL_DEFAULT_WIDTH, SELECTION_PANEL_MAX_WIDTH]) {
      await test.step(`${width}px panel`, async () => {
        await setPanelWidth(page, width);
        await focusAtRest(page);
        const room = await canvas.evaluate((element) => {
          const host = element as HTMLElement & {
            __flightDeckFocus: { graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } };
            __flightDeckFocusLayout: { boxes: { x: number; z: number; w: number; d: number; h: number }[] };
          };
          const ys: number[] = [];
          const xs: number[] = [];
          for (const box of host.__flightDeckFocusLayout.boxes) {
            for (const dx of [-0.5, 0.5]) for (const dz of [-0.5, 0.5]) for (const y of [0, box.h]) {
              const at = host.__flightDeckFocus.graph2ScreenCoords(box.x + dx * box.w, y, box.z + dz * box.d);
              xs.push(at.x);
              ys.push(at.y);
            }
          }
          const shell = element.closest(".focus-shell")!;
          const top = element.getBoundingClientRect().top;
          const bottomOf = (selector: string) => {
            const part = shell.querySelector<HTMLElement>(selector);
            return part && part.offsetHeight > 0 ? part.getBoundingClientRect().bottom - top : 0;
          };
          return {
            treeTop: Math.min(...ys), treeBottom: Math.max(...ys), treeLeft: Math.min(...xs), treeRight: Math.max(...xs),
            toolbar: bottomOf(".graph-toolbar"), summary: bottomOf(".focus-notes"), crumbs: bottomOf(".focus-crumbs"),
            legendTop: shell.querySelector(".focus-legend")!.getBoundingClientRect().top - top,
            width: element.clientWidth
          };
        });
        expect(room.treeTop, "below the toolbar").toBeGreaterThanOrEqual(room.toolbar);
        expect(room.treeTop, "below the summary").toBeGreaterThanOrEqual(room.summary);
        expect(room.treeTop, "below the breadcrumb").toBeGreaterThanOrEqual(room.crumbs);
        expect(room.treeBottom, "above the legend").toBeLessThanOrEqual(room.legendTop);
        expect(room.treeLeft).toBeGreaterThanOrEqual(0);
        expect(room.treeRight).toBeLessThanOrEqual(room.width);
      });
    }
  });

  test("2D edge network: every layout style returns as it was, with moved records and framing", async ({ page }) => {
    const layout = page.getByRole("combobox", { name: "Layout", exact: true });
    const styles = ["force", "groups", "hierarchy", "circle", "grid"];
    for (const [index, style] of styles.entries()) {
      await test.step(style, async () => {
        await layout.selectOption(style);
        await expect(layout).toHaveValue(style);
        await renderedGraph(page);
        const record = await selectNode2d(page, ["14", "13", "15", "16", "17"]);
        const heading = labelOf(record);
        if (style === "force") {
          // Move a record by hand (towards the middle, to stay clear of the toolbar), then zoom
          // and pan: all of it must still be there afterwards.
          const point = await pointOfNode2d(page, [record]);
          const box = (await canvas2d(page).boundingBox())!;
          const towards = { x: Math.sign(box.x + box.width / 2 - point.x) || 1, y: Math.sign(box.y + box.height / 2 - point.y) || 1 };
          await page.mouse.move(point.x, point.y);
          await page.mouse.down();
          await page.mouse.move(point.x + towards.x * 46, point.y + towards.y * 28, { steps: 10 });
          await page.mouse.up();
          await expect(page.getByLabel("Arrangement moved", { exact: true })).toHaveText("*");
          await canvas2d(page).evaluate((element, [id, towards]) => {
            const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
            cy.zoom({ level: cy.zoom() * 1.15, renderedPosition: cy.getElementById(id).renderedPosition() });
            cy.panBy({ x: towards.x * 14, y: towards.y * 9 });
          }, [record, towards] as const);
        }
        await roundTrip2d(page, {
          record,
          root: `RoadmapItem:${record}`,
          enter: index % 2 === 0 ? "double-click" : "panel",
          leave: LEAVE[index % LEAVE.length],
          heading
        });
        if (style === "force") await expect(page.getByLabel("Arrangement moved", { exact: true })).toHaveText("*");
        // Deselect, so the next style starts with the selection panel closed.
        await canvas2d(page).evaluate((element) => {
          const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
          cy.elements().unselect();
          cy.emit("tap");
        });
        await expect(selectionPanel(page)).toHaveCount(0);
      });
    }
  });

  test("2D container map: a collapsed region focuses on its source record, an open one on a member", async ({ page }) => {
    await openDesignMode(page);
    const containers = designSpace(page).getByRole("region", { name: "Containers" });
    await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
    await containers.getByLabel("Collapse affordance").selectOption("collapsed");
    await designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Container/map" }).click();
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(page.locator(".container-map-summary")).toContainText("5 regions / 5 collapsed");
    await renderedGraph(page);

    // A collapsed region stands for its source record: selecting it opens that record, and so
    // does focusing on it.
    const region = await selectNode2d(page, ["13", "14", "15", "16", "17"].map((id) => `visual-container:${id}`));
    await roundTrip2d(page, { record: region, root: `RoadmapItem:${region.replace("visual-container:", "")}`, enter: "double-click", leave: "button", heading: labelOf(region) });
    await expect(page.locator(".container-map-summary")).toContainText("5 regions / 5 collapsed");

    // Open regions: a member is a record like any other.
    await page.getByRole("tab", { name: "Design", exact: true }).click();
    await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
    await containers.getByLabel("Collapse affordance").selectOption("expanded");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(page.locator(".container-map-summary")).toContainText("5 regions / 0 collapsed");
    await renderedGraph(page);
    const member = await selectNode2d(page, ["568", "571", "575", "579", "583", "566", "570"]);
    await roundTrip2d(page, { record: member, root: `WorkSlice:${member}`, enter: "double-click", leave: "escape", heading: labelOf(member) });
  });

  test("2D ordered bands: a banded record focuses, a band's own lane does not", async ({ page }) => {
    await openDesignMode(page);
    await designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Ordered bands" }).click();
    const bands = designSpace(page).getByRole("region", { name: "Ordered Bands" });
    await bands.getByLabel("Band model").selectOption("WorkSlice");
    await bands.getByLabel("Order bands by").selectOption("readiness");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(page.locator(".container-map-summary")).toContainText("by readiness");
    await renderedGraph(page);

    // With status lanes as well: band lanes, status lanes and their headers are all drawn as
    // nodes, and none of them is a record.
    await page.getByLabel("Status lanes").selectOption("status");
    await expect(page.locator(".container-map-summary")).toContainText("status lane");
    await renderedGraph(page);
    const records = new Set(fixtureSnapshot.nodes.map((node) => node.id));
    const lanes = await canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core & { renderer(): { findNearestElement(x: number, y: number, interactive: boolean, touch: boolean): unknown } } } })._cyreg.cy;
      const drawn = cy.nodes().filter((node) => node.classes().some((name) => name.startsWith("band-lane") || name.startsWith("band-header") || name.startsWith("band-status")));
      // However a lane were to hear of a double-click, it must not open a focus.
      drawn.forEach((node) => { node.emit("tap"); node.emit("dbltap"); });
      // A place inside a band's lane with no record on it, for a real double-click.
      const rect = element.getBoundingClientRect();
      const zoom = cy.zoom();
      const pan = cy.pan();
      let empty: { x: number; y: number } | null = null;
      for (const lane of cy.nodes(".band-lane").toArray()) {
        const box = lane.boundingBox();
        for (let fx = 0.1; fx < 1 && !empty; fx += 0.1) for (let fy = 0.1; fy < 1 && !empty; fy += 0.1) {
          const x = box.x1 + box.w * fx;
          const y = box.y1 + box.h * fy;
          const at = { x: rect.left + x * zoom + pan.x, y: rect.top + y * zoom + pan.y };
          const top = document.elementFromPoint(at.x, at.y);
          if (top && element.contains(top) && !cy.renderer().findNearestElement(x, y, true, false)) empty = at;
        }
      }
      return { ids: drawn.map((node) => node.id()), bands: cy.nodes(".band-lane").length, statuses: cy.nodes(".band-status-lane").length, empty };
    });
    expect(lanes.bands).toBeGreaterThan(0);
    expect(lanes.statuses).toBeGreaterThan(0);
    // Whatever else is drawn is a record of the snapshot or the frame round one.
    expect(lanes.ids.some((id) => records.has(id))).toBe(false);
    expect(lanes.empty, "an empty place in a lane").not.toBeNull();
    await page.mouse.dblclick(lanes.empty!.x, lanes.empty!.y);
    await expect(selectionPanel(page)).toHaveCount(0);
    await expect(focusCanvas(page)).toHaveCount(0);
    const record = await selectNode2d(page, ["568", "571", "575", "579", "583"]);
    const heading = labelOf(record);
    await expect(focusCanvas(page)).toHaveCount(0);
    await roundTrip2d(page, { record, root: `WorkSlice:${record}`, enter: "double-click", leave: "crumb", heading });
    await expect(page.locator(".container-map-summary")).toContainText("by readiness");
  });

  test("Design preview: focus opens in the preview and returns to it", async ({ page }) => {
    await openDesignMode(page);
    await renderedGraph(page);
    const preview = page.locator(".design-preview");
    const record = await selectNode2d(page, ["14", "13", "15", "16", "17"]);
    const heading = labelOf(record);
    await roundTrip2d(page, { record, root: `RoadmapItem:${record}`, enter: "panel", leave: "button", heading });
    await roundTrip2d(page, { record, root: `RoadmapItem:${record}`, enter: "double-click", leave: "escape", heading });
    // Throughout, this is the Design tab: its controls stay beside the preview.
    await doubleClickNode2d(page, record);
    await expect(preview.getByTestId("focus-3d")).toHaveAttribute("data-focus-root", `RoadmapItem:${record}`);
    await expect(designSpace(page)).toBeVisible();
    await expect(page.getByRole("tab", { name: "Design", exact: true })).toHaveAttribute("aria-selected", "true");
    await expect(preview.getByRole("complementary", { name: "Selection", exact: true }).getByText("The focus view is on this record.")).toBeVisible();
    await leaveFocus(page, "button");
  });

  // What the 3D view looks like from outside: where the camera and every record are, what is
  // selected, and whether it is still the scene that was marked (a rebuilt view would not be).
  type State3d = { camera: Vec; target: Vec; nodes: [string, number, number, number][]; selected: string; ring: boolean; marked: boolean };
  async function state3d(page: Page): Promise<State3d> {
    const canvas = page.getByTestId("graph-3d");
    const read = async () => {
      await cameraAtRest(canvas);
      return canvas.evaluate((element): State3d => {
        const host = element as Host3d & { __focusTestMark?: boolean };
        const graph = host.__flightDeck3d;
        const vec = (value: Vec) => ({ x: value.x, y: value.y, z: value.z });
        return {
          camera: vec(graph.camera().position),
          target: vec(graph.controls().target),
          nodes: graph.graphData().nodes.map((node) => [node.id, node.x, node.y, node.z]),
          selected: element.dataset.selectedNode ?? "",
          ring: host.__flightDeck3dSelectionRing?.visible ?? false,
          marked: host.__focusTestMark === true
        };
      });
    };
    // Read once the camera is at rest. Records that can be dragged drift for a while after a
    // click (the force layout runs on); the comparisons allow for that instead of waiting it out.
    return read();
  }

  // The furthest any record, the camera or its pivot is from where it was.
  function gap3d(a: State3d, b: State3d): number {
    const apart = (p: Vec, q: Vec) => Math.hypot(p.x - q.x, p.y - q.y, p.z - q.z);
    const before = new Map(b.nodes.map(([id, x, y, z]) => [id, { x, y, z }]));
    return Math.max(apart(a.camera, b.camera), apart(a.target, b.target),
      ...a.nodes.map(([id, x, y, z]) => before.has(id) ? apart({ x, y, z }, before.get(id)!) : Number.POSITIVE_INFINITY));
  }

  const mark3d = (page: Page) => page.getByTestId("graph-3d").evaluate((element) => { (element as HTMLElement & { __focusTestMark?: boolean }).__focusTestMark = true; });

  // The records of the 3D scene, nearest the middle of the canvas first, with where each is drawn.
  async function recordsOnScreen3d(page: Page) {
    return page.getByTestId("graph-3d").evaluate((element) => {
      const graph = (element as Host3d).__flightDeck3d;
      const rect = element.getBoundingClientRect();
      return graph.graphData().nodes.map((node) => {
        const screen = graph.graph2ScreenCoords(node.x, node.y, node.z);
        return { id: node.id, model: node.render.model, record: node.render.anchorId ?? node.render.id, x: rect.left + screen.x, y: rect.top + screen.y,
          // What the status line says when the scene finds this record under the pointer.
          hover: `${node.render.model}: ${node.render.label}`,
          off: Math.hypot(screen.x - rect.width / 2, screen.y - rect.height / 2) };
      }).sort((a, b) => a.off - b.off);
    });
  }
  type Record3d = Awaited<ReturnType<typeof recordsOnScreen3d>>[number];

  // Moves the pointer to where a record is drawn and says whether the scene finds that record
  // there. Another record can stand in front of it, and free-floating records drift, so where
  // a record is drawn does not settle what a click there lands on: the scene's own answer does.
  async function pointerIsOn3d(page: Page, record: Record3d): Promise<boolean> {
    const canvas = page.getByTestId("graph-3d");
    // Off the record first, so the answer read is for this move and not a previous one.
    const box = (await canvas.boundingBox())!;
    await page.mouse.move(box.x + 3, box.y + box.height - 3);
    await page.mouse.move(record.x, record.y);
    await pointerResolved(canvas);
    return await page.locator(".hover-preview").count() === 1 && await page.locator(".hover-preview").textContent() === record.hover;
  }

  // The first of the given records that the pointer can be put on, with the pointer left on it.
  async function pointAtFirst3d(page: Page, records: Record3d[]): Promise<Record3d> {
    await cameraAtRest(page.getByTestId("graph-3d"));
    for (const record of records) {
      if (await pointerIsOn3d(page, record)) return record;
    }
    throw new Error("no record of the 3D scene could be put under the pointer");
  }

  // Puts the pointer on one record, reading afresh where it is drawn until the scene agrees.
  async function pointAt3d(page: Page, id: string): Promise<Record3d> {
    let found: Record3d | undefined;
    await expect(async () => {
      await cameraAtRest(page.getByTestId("graph-3d"));
      const record = (await recordsOnScreen3d(page)).find((entry) => entry.id === id)!;
      expect(await pointerIsOn3d(page, record)).toBe(true);
      found = record;
    }).toPass({ timeout: LAYOUT_TIMEOUT_MS });
    return found!;
  }

  // Selects a record with one click, lets the camera fly to it, then focuses on it with a
  // double-click and comes back: it is the same scene, with everything where it was. Records
  // that can be dragged drift a little whenever one is clicked, so "where it was" allows for
  // that; pinned records (ordered bands) must not move at all.
  async function roundTrip3d(page: Page, leave: (typeof LEAVE)[number], tolerance: number, whileFocused?: () => Promise<void>) {
    const canvas = page.getByTestId("graph-3d");
    await layoutSettled3d(page);
    await cameraAtRest(canvas);
    // The record nearest the middle that nothing stands in front of.
    const nearest = await pointAtFirst3d(page, await recordsOnScreen3d(page));
    await page.mouse.click(nearest.x, nearest.y);
    await expect(canvas).toHaveAttribute("data-selected-node", nearest.id);
    await mark3d(page);
    const before = await state3d(page);
    expect(before.selected).toBe(nearest.id);
    expect(before.ring).toBe(true);
    // The camera has flown to it, and it may have drifted: the pointer goes back on it, as the
    // scene sees it, before the double-click.
    const selected = await pointAt3d(page, nearest.id);
    const heading = fixtureSnapshot.nodes.find((node) => node.id === selected.record)!.label;
    await expect(selectionPanel(page).getByRole("heading", { name: heading })).toBeVisible();

    await page.mouse.dblclick(selected.x, selected.y);
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `${selected.model}:${selected.record}`);
    await expect(canvas).toBeHidden();
    await whileFocused?.();
    await leaveFocus(page, leave);
    await expect(canvas).toBeVisible();
    const after = await state3d(page);
    expect({ selected: after.selected, ring: after.ring, marked: after.marked }).toEqual({ selected: before.selected, ring: true, marked: true });
    expect(gap3d(after, before)).toBeLessThanOrEqual(tolerance);
    await expect(selectionPanel(page).getByRole("heading", { name: heading })).toBeVisible();
    return selected;
  }

  // How far a record that can be dragged may drift across a focus and back, in a scene some
  // hundreds of units across. A view that had been rebuilt would be laid out afresh.
  const DRIFT_3D = 12;
  // Free-floating records have no box to hold them, and drift further after a click.
  const FREE_DRIFT_3D = 60;

  const to3d = async (page: Page) => {
    await page.getByRole("group", { name: "View dimension" }).getByRole("button", { name: "3D" }).click();
    await layoutSettled3d(page);
  };

  test("3D force view: a double-click focuses even as the first click flies the camera away", async ({ page }) => {
    // The remembered 3D choices are set first, so the scene is laid out once, not twice.
    await page.evaluate(() => window.localStorage.setItem("grm-flight-deck.layout-3d.v1", "free"));
    await to3d(page);
    await expect(page.getByRole("group", { name: "3D layout" }).getByRole("button", { name: "Free" })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-box-count", "0");
    const canvas = page.getByTestId("graph-3d");
    await cameraAtRest(canvas);
    await mark3d(page);
    const settled = await state3d(page);

    // A record well away from the middle: the first click starts the camera flying to it, so
    // the second click, in the same place, no longer lands on it.
    const records = await recordsOnScreen3d(page);
    const rect = (await canvas.boundingBox())!;
    // The furthest such record that nothing stands in front of, with the pointer on it.
    const far = await pointAtFirst3d(page, [...records].reverse().filter((entry) =>
      entry.off > 60 && entry.x > rect.x + 40 && entry.x < rect.x + rect.width - 40 && entry.y > rect.y + 120 && entry.y < rect.y + rect.height - 60));
    await page.mouse.dblclick(far.x, far.y);
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `${far.model}:${far.record}`);
    await leaveFocus(page, "button");

    // Back in the same scene: it was not rebuilt, the record is selected and ringed, and the
    // camera has finished the flight the first click began, so it pivots on the record. (The
    // second click of a double-click would otherwise stop that flight part of the way.)
    const after = await state3d(page);
    expect({ selected: after.selected, ring: after.ring, marked: after.marked }).toEqual({ selected: far.id, ring: true, marked: true });
    const flown = after.nodes.find(([id]) => id === far.id)!;
    // (Stopped part of the way, the pivot would be hundreds of units off, far beyond the record.)
    expect(Math.hypot(after.target.x - flown[1], after.target.y - flown[2], after.target.z - flown[3])).toBeLessThan(FREE_DRIFT_3D);
    expect(after.nodes.map(([id]) => id)).toEqual(settled.nodes.map(([id]) => id));
  });

  test("3D force view returns as it was", async ({ page }) => {
    // The remembered 3D choices are set first, so the scene is laid out once, not twice.
    await page.evaluate(() => window.localStorage.setItem("grm-flight-deck.layout-3d.v1", "free"));
    await to3d(page);
    await expect(page.getByRole("group", { name: "3D layout" }).getByRole("button", { name: "Free" })).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-box-count", "0");
    await roundTrip3d(page, "escape", FREE_DRIFT_3D);
  });

  test("3D model boxes return as they were", async ({ page }) => {
    await to3d(page);
    await expect(page.getByTestId("graph-3d")).not.toHaveAttribute("data-box-count", "0");
    await expect(page.getByLabel("Group boxes by")).toHaveValue("model");
    await roundTrip3d(page, "button", DRIFT_3D);
  });

  test("3D workstream boxes with status floors return as they were", async ({ page }) => {
    // The remembered 3D choices are set first, so the scene is laid out once, not twice.
    await page.evaluate(() => window.localStorage.setItem("grm-flight-deck.layout-3d-boxes.v1", JSON.stringify({ grouping: "workstream", floors: "status" })));
    await to3d(page);
    await expect(page.getByLabel("Group boxes by")).toHaveValue("workstream");
    await expect(page.getByLabel("Floors")).toHaveValue("status");
    await roundTrip3d(page, "crumb", DRIFT_3D);
    await expect(page.getByLabel("Group boxes by")).toHaveValue("workstream");
    await expect(page.getByLabel("Floors")).toHaveValue("status");
  });

  test("3D ordered bands return as they were", async ({ page }) => {
    await openDesignMode(page);
    await designSpace(page).getByRole("region", { name: "Layout Mode" }).getByRole("button", { name: "Ordered bands" }).click();
    const bands = designSpace(page).getByRole("region", { name: "Ordered Bands" });
    await bands.getByLabel("Band model").selectOption("WorkSlice");
    await bands.getByLabel("Order bands by").selectOption("readiness");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await to3d(page);
    await expect(page.locator(".graph-toolbar .container-map-summary")).toContainText("by readiness");
    // Banded records are pinned: nothing may move at all, the camera included, even when the
    // panel is dragged wider while the scene is kept behind the focus view.
    const focused = await roundTrip3d(page, "button", 0.01, async () => {
      await focusAtRest(page);
      await sizeSettled(focusCanvas(page), () => dragPanelEdgeBy(page, -180));
    });
    await expect.poll(() => page.getByTestId("graph-3d").evaluate((element) => {
      const drawn = element.querySelector("canvas")!.getBoundingClientRect();
      return Math.round(drawn.width) === element.clientWidth && Math.round(drawn.height) === element.clientHeight;
    })).toBe(true);
    expect(focused.model).toBe("WorkSlice");
    await expect(page.locator(".graph-toolbar .container-map-summary")).toContainText("by readiness");
  });

  test("a selected link offers to focus on the record at either end", async ({ page }) => {
    const link = fixtureSnapshot.edges.find((edge) => edge.id === "2")!;
    await canvas2d(page).evaluate((element, id) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      const edge = cy.edges().filter((item) => String(item.data("sourceId") ?? item.id()) === id);
      edge.select();
      edge.emit("tap");
    }, link.id);
    const panel = selectionPanel(page);
    await expect(panel.getByRole("heading", { name: link.model })).toBeVisible();
    await expect(panel.locator(".kind")).toContainText("edge");
    const actions = panel.getByRole("group", { name: "Focus view" });
    await expect(actions.getByRole("button")).toHaveCount(4);
    const source = actions.getByRole("button", { name: `Focus on source: ${labelOf(link.from)}, links out and in`, exact: true });
    const target = actions.getByRole("button", { name: `Focus on target: ${labelOf(link.to)}, links out and in`, exact: true });
    await expect(source).toContainText(labelOf(link.from));
    await expect(target).toContainText(labelOf(link.to));
    await expect(actions.getByRole("button", { name: `Out only: focus on source ${labelOf(link.from)}`, exact: true })).toHaveText("Out only");
    await expect(actions.getByRole("button", { name: `Out only: focus on target ${labelOf(link.to)}`, exact: true })).toHaveText("Out only");
    const before = await arrangement2d(page);
    expect(before.selected).toHaveLength(1);

    await target.click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `WorkSlice:${link.to}`);
    await expect(panel.getByRole("heading", { name: labelOf(link.to) })).toBeVisible();
    await leaveFocus(page, "button");
    // Back on the link, which is still selected and still offers both ends.
    await expect(panel.getByRole("heading", { name: link.model })).toBeVisible();
    expect(await arrangement2d(page)).toEqual(before);

    await source.click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `RoadmapItem:${link.from}`);
    await leaveFocus(page, "escape");
    await expect(panel.getByRole("heading", { name: link.model })).toBeVisible();
  });

  test("the direction and depth last used open the next focus, here and after a reload", async ({ page }) => {
    const select = async (id: string) => {
      await canvas2d(page).evaluate((element, nodeId) => {
        const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
        cy.getElementById(nodeId).emit("tap");
      }, id);
      await expect(selectionPanel(page).getByRole("heading", { name: fixtureSnapshot.nodes.find((node) => node.id === id)!.label })).toBeVisible();
    };
    const depth = page.getByRole("group", { name: "Links out from the focused record" });
    const direction = page.getByRole("group", { name: "Link directions" });
    const actions = selectionPanel(page).getByRole("group", { name: "Focus view" });

    // To begin with: links out and in on the main action, links out only beside it.
    await select("14");
    await expect(actions.getByRole("button", { name: /^Focus on this record: .*, links out and in$/ })).toContainText("links out and in");
    await expect(actions.getByRole("button", { name: "Out only: focus on Deliver a secure typed API", exact: true })).toHaveText("Out only");
    await actions.getByText("Out only", { exact: true }).click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", "RoadmapItem:14");
    await expect(direction.getByRole("button", { name: "Out", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(depth.getByRole("button", { name: "2" })).toHaveAttribute("aria-pressed", "true");
    await expect(page.locator(".focus-summary")).toContainText("within 2 links, links out");
    await expect(page.locator(".focus-summary")).not.toContainText("links out and in");
    await depth.getByRole("button", { name: "3" }).click();
    await expect(depth.getByRole("button", { name: "3" })).toHaveAttribute("aria-pressed", "true");
    await leaveFocus(page, "button");

    // The main action now uses links out only, and the other direction is beside it.
    await select("15");
    await expect(actions.getByRole("button", { name: /^Focus on this record: .*, links out only$/ })).toContainText("links out only");
    await expect(actions.getByRole("button", { name: /^Out \+ in: focus on / })).toHaveText("Out + in");
    await actions.getByRole("button", { name: /^Focus on this record: .*, links out only$/ }).click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", "RoadmapItem:15");
    await expect(direction.getByRole("button", { name: "Out", exact: true })).toHaveAttribute("aria-pressed", "true");
    await expect(depth.getByRole("button", { name: "3" })).toHaveAttribute("aria-pressed", "true");
    // A direction chosen in the focus view is remembered as well.
    await direction.getByRole("button", { name: "Out + in" }).click();
    await expect(direction.getByRole("button", { name: "Out + in" })).toHaveAttribute("aria-pressed", "true");
    await depth.getByRole("button", { name: "1" }).click();
    await expect(depth.getByRole("button", { name: "1" })).toHaveAttribute("aria-pressed", "true");
    await leaveFocus(page, "button");
    expect(await page.evaluate(() => window.localStorage.getItem("grm-flight-deck.focus-bounds.v1"))).toBe(JSON.stringify({ depth: 1, incoming: true }));

    await page.reload();
    await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
    await renderedGraph(page);
    // Entering by model and id uses them too.
    const form = page.getByRole("form", { name: "Focus on a record" });
    await form.getByLabel("Focus model").selectOption("RoadmapItem");
    await form.getByLabel("Record id").fill("16");
    await form.getByRole("button", { name: "Focus" }).click();
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", "RoadmapItem:16");
    await expect(direction.getByRole("button", { name: "Out + in" })).toHaveAttribute("aria-pressed", "true");
    await expect(depth.getByRole("button", { name: "1" })).toHaveAttribute("aria-pressed", "true");
  });

  test("focus is reachable from the keyboard, and Escape leaves it except while typing", async ({ page }) => {
    await canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById("14").emit("tap");
    });
    const panel = selectionPanel(page);
    const primary = panel.getByRole("button", { name: "Focus on this record: Deliver a secure typed API, links out and in", exact: true });
    await expect(primary).toBeVisible();
    // Tab from the panel's first control reaches the focus actions in order.
    await panel.getByRole("button", { name: "Collapse selection details" }).focus();
    await page.keyboard.press("Tab");
    await expect(primary).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(panel.getByRole("button", { name: "Out only: focus on Deliver a secure typed API", exact: true })).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await page.keyboard.press("Enter");
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", "RoadmapItem:14");

    // The view behind the focus view cannot be tabbed into.
    expect(await page.locator(".graph-stage-layer.parked").evaluate((element) => element.matches("[inert]") && element.getAttribute("aria-hidden"))).toBe("true");

    // Escape in a field belongs to the field.
    await page.getByLabel("Search").focus();
    await page.keyboard.press("Escape");
    await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", "RoadmapItem:14");
    // And the connection dialog keeps it to itself.
    await page.getByRole("button", { name: "Change connection" }).click();
    await page.getByRole("dialog", { name: "Connection settings" }).getByRole("button", { name: "Save profile" }).focus();
    await page.keyboard.press("Escape");
    await expect(focusCanvas(page)).toHaveCount(1);
    await page.getByRole("button", { name: "Close connection settings" }).click();

    await page.getByRole("button", { name: "Fit", exact: true }).focus();
    await page.keyboard.press("Escape");
    await expect(focusCanvas(page)).toHaveCount(0);
    await expect(panel.getByRole("heading", { name: "Deliver a secure typed API" })).toBeVisible();
  });

  test("the focus actions fit the selection panel at 240px, with a wider font", async ({ page }) => {
    const narrow = async (label: string) => {
      const panel = selectionPanel(page);
      await expect(panel).toBeVisible();
      const fit = await panel.evaluate((element) => {
        const aside = element as HTMLElement;
        // CI's system font is wider than the one here.
        aside.style.letterSpacing = "0.08em";
        const edge = aside.getBoundingClientRect();
        const padding = Number.parseFloat(getComputedStyle(aside).paddingRight);
        const buttons = [...aside.querySelectorAll<HTMLElement>(".focus-actions button")].map((button) => {
          const box = button.getBoundingClientRect();
          return { text: button.textContent ?? "", left: box.left - edge.left, right: edge.right - box.right, clipped: button.scrollWidth > button.clientWidth + 1 };
        });
        // Each row: the main action, and the other direction beside or under it.
        const rows = [...aside.querySelectorAll<HTMLElement>(".focus-action")].map((row) => {
          const [main, other] = [...row.querySelectorAll<HTMLElement>("button")].map((button) => button.getBoundingClientRect());
          return { mainTop: main.top, mainHeight: main.height, otherTop: other.top, otherHeight: other.height, beside: other.top < main.bottom };
        });
        return { width: edge.width, overflow: aside.scrollWidth - aside.clientWidth, padding, buttons, rows };
      });
      expect(fit.width, label).toBe(SELECTION_PANEL_MIN_WIDTH);
      for (const row of fit.rows) {
        // The other direction keeps its own height: it does not stretch beside a wrapped label.
        expect(row.otherHeight, `${label}: the other direction's height`).toBeLessThanOrEqual(40);
        if (row.beside) expect(row.otherTop, `${label}: aligned to the top of its row`).toBeCloseTo(row.mainTop, 0);
      }
      expect(fit.overflow, `${label}: no sideways scroll`).toBeLessThanOrEqual(0);
      expect(fit.buttons.length, label).toBeGreaterThan(0);
      for (const button of fit.buttons) {
        expect(button.left, `${label}: "${button.text}" inside the left padding`).toBeGreaterThanOrEqual(fit.padding - 1);
        expect(button.right, `${label}: "${button.text}" inside the right padding`).toBeGreaterThanOrEqual(fit.padding - 1);
        expect(button.clipped, `${label}: "${button.text}" is not cut off`).toBe(false);
      }
    };
    await canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.getElementById("14").emit("tap");
    });
    // The panel at its narrowest.
    await setPanelWidth(page, SELECTION_PANEL_MIN_WIDTH);
    await narrow("a record");
    await canvas2d(page).evaluate((element) => {
      const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
      cy.edges().filter((item) => String(item.data("sourceId") ?? item.id()) === "work:572").emit("tap");
    });
    await expect(selectionPanel(page).getByRole("group", { name: "Focus view" }).getByRole("button")).toHaveCount(4);
    await narrow("a link");
    // At the default width a link's rows hold a wrapped label and the other direction beside it.
    await selectionPanel(page).evaluate((element) => { (element as HTMLElement).style.letterSpacing = ""; });
    await setPanelWidth(page, SELECTION_PANEL_DEFAULT_WIDTH);
    const rows = await selectionPanel(page).evaluate((element) => [...element.querySelectorAll<HTMLElement>(".focus-action")].map((row) => {
      const [main, other] = [...row.querySelectorAll<HTMLElement>("button")].map((button) => button.getBoundingClientRect());
      return { mainTop: Math.round(main.top), mainHeight: main.height, otherTop: Math.round(other.top), otherHeight: other.height };
    }));
    expect(rows).toHaveLength(2);
    for (const row of rows) {
      expect(row.otherTop).toBe(row.mainTop);
      expect(row.otherHeight).toBeLessThanOrEqual(40);
      expect(row.mainHeight).toBeGreaterThan(row.otherHeight);
    }
  });

  // The Schema view offers the same focus on a model: the model and the models it links to and
  // from, read from the loaded schema. It is a focus on the schema, and says so.
  test.describe("schema focus", () => {
    type FocusHost = HTMLElement & {
      __flightDeckFocus: { graph2ScreenCoords(x: number, y: number, z: number): { x: number; y: number } };
      __flightDeckFocusLayout: { boxes: { kind: string; recordId?: string; model: string; tag: string; title: string; x: number; y: number; z: number; h: number; repeat: boolean; color: string; status: string | null }[] };
    };
    const schemaId = (model: string) => `schema-node:${model}`;
    const edgesOf = (model: string) => fixtureSnapshot.schemaEdges!.filter((edge) => edge.fromModel === model || edge.toModel === model);
    // Any two linked models of the fixture's schema will do: nothing here depends on which.
    const link = fixtureSnapshot.schemaEdges![1];
    const [first, second] = [link.fromModel, link.toModel];

    async function selectModel(page: Page, model: string) {
      await canvas2d(page).evaluate((element, id) => {
        const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
        cy.elements().unselect();
        const node = cy.getElementById(id);
        node.select();
        node.emit("tap");
      }, schemaId(model));
      await expect(selectionPanel(page).locator(".selection-fields")).toContainText("node_model");
    }

    async function clickModelBox(page: Page, model: string, double = false) {
      const canvas = focusCanvas(page);
      await cameraAtRest(canvas, "__flightDeckFocus");
      const point = await canvas.evaluate((element, id) => {
        const host = element as FocusHost;
        const box = host.__flightDeckFocusLayout.boxes.find((entry) => entry.recordId === id && !entry.repeat)!;
        const screen = host.__flightDeckFocus.graph2ScreenCoords(box.x, box.y + box.h / 2, box.z);
        const rect = element.getBoundingClientRect();
        return { x: rect.left + screen.x, y: rect.top + screen.y };
      }, schemaId(model));
      await page.mouse.move(point.x, point.y);
      await pointerResolved(canvas);
      await page.mouse.click(point.x, point.y);
      if (double) await page.mouse.click(point.x, point.y);
    }

    const leaveSchemaFocus = async (page: Page, how: "button" | "escape" | "crumb") => {
      if (how === "button") await page.getByRole("button", { name: "Clear focus" }).click();
      else if (how === "escape") await page.keyboard.press("Escape");
      else await page.getByRole("navigation", { name: "Focus path" }).getByRole("button", { name: "Schema", exact: true }).click();
      await expect(focusCanvas(page)).toHaveCount(0);
    };

    test("focuses the Schema view on a model, bounds it, re-roots, and returns to the schema as it was", async ({ page }) => {
      const requests: string[] = [];
      page.on("request", (request) => { if (new URL(request.url()).pathname.startsWith("/api/")) requests.push(request.url()); });
      await openSchemaMode(page);
      await renderedGraph(page);
      await selectModel(page, first);
      const panel = selectionPanel(page);
      const actions = panel.getByRole("group", { name: "Schema focus" });
      // Models are not records, and the action says which it is.
      await expect(panel.getByRole("button", { name: "Focus on this record" })).toHaveCount(0);
      await expect(actions.getByRole("button", { name: /^Focus on this model: .*, links out and in$/ })).toContainText("links out and in");
      await expect(actions.getByRole("button", { name: /^Out only: focus on / })).toHaveText("Out only");
      const before = await arrangement2d(page);
      expect(before.selected).toEqual([schemaId(first)]);

      await actions.getByRole("button", { name: /^Focus on this model: / }).click();
      const canvas = focusCanvas(page);
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${first}`);
      const view = page.getByRole("region", { name: "Schema focus", exact: true });
      await expect(view).toHaveAttribute("data-focus-subject", "schema");
      // It says, wherever it names itself, that this is the schema and not records.
      const crumbs = page.getByRole("navigation", { name: "Focus path" });
      await expect(crumbs.locator("[aria-current=location]")).toHaveText(`Schema focus: ${first}`);
      await expect(crumbs.getByRole("button", { name: "All records" })).toHaveCount(0);
      await expect(page.locator(".focus-summary")).toContainText(`Schema focus: ${first}`);
      await expect(page.locator(".focus-summary")).toContainText("models (not records) within");
      await expect(page.getByRole("list", { name: "Model boxes and line arrows" })).toContainText("models have no status");
      await expect(page.getByRole("list", { name: "Status colours and line arrows" })).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Refresh focus" })).toHaveCount(0);
      await expect(panel.getByText("The schema focus is on this model.")).toBeVisible();
      // The Schema view is kept behind it.
      await expect(canvas2d(page)).toBeHidden();

      // Two links out and in, as last used: every model within two legal links.
      const depth = page.getByRole("group", { name: "Links out from the focused model" });
      const direction = page.getByRole("group", { name: "Link directions" });
      await expect(depth.getByRole("button", { name: "2" })).toHaveAttribute("aria-pressed", "true");
      await expect(direction.getByRole("button", { name: "Out + in" })).toHaveAttribute("aria-pressed", "true");
      // The distinct models within so many legal links, worked out from the fixture's schema.
      const within = (model: string, links: number, incoming: boolean) =>
        schemaFocusResponse(fixtureSnapshot, { model, id: "", depth: links, incoming })!.result.nodes.length;
      await expect(canvas).toHaveAttribute("data-record-count", String(within(first, 2, true)));
      await expect(page.locator(".focus-summary")).toContainText(`${within(first, 2, true)} models (not records) within 2 links, links out and in`);
      await depth.getByRole("button", { name: "1" }).click();
      await expect(canvas).toHaveAttribute("data-record-count", String(within(first, 1, true)));
      await direction.getByRole("button", { name: "Out", exact: true }).click();
      await expect(canvas).toHaveAttribute("data-record-count", String(within(first, 1, false)));
      expect(within(first, 1, false)).toBeLessThan(within(first, 1, true));
      await direction.getByRole("button", { name: "Out + in" }).click();
      await depth.getByRole("button", { name: "2" }).click();
      await expect(canvas).toHaveAttribute("data-record-count", String(within(first, 2, true)));

      // Model boxes have no status: a neutral face, named after the model.
      const boxes = await canvas.evaluate((element) => (element as FocusHost).__flightDeckFocusLayout.boxes);
      const models = boxes.filter((box) => box.kind !== "branch");
      expect(models.every((box) => box.status === null && box.color === models[0].color)).toBe(true);
      expect(models.find((box) => box.kind === "root")!.tag).toBe(first);
      expect(boxes.filter((box) => box.kind === "branch").map((box) => box.tag).sort()).toEqual(
        expect.arrayContaining(edgesOf(first).map((edge) => edge.model)));

      // Selecting a box shows that model's definition in the selection panel.
      await clickModelBox(page, second);
      await expect(canvas).toHaveAttribute("data-selected-node", schemaId(second));
      await expect(panel.locator(".kind")).toContainText("node");
      await expect(panel.locator(".selection-fields")).toContainText("node_model");
      await expect(actions.getByRole("button", { name: /^Focus on this model: / })).toBeVisible();
      // Double-click re-roots, and the breadcrumb keeps the way back.
      await clickModelBox(page, second, true);
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${second}`);
      await expect(crumbs.locator("[aria-current=location]")).toHaveText(`Schema focus: ${second}`);
      await crumbs.getByRole("button", { name: first, exact: true }).click();
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${first}`);
      await expect(crumbs.getByRole("button")).toHaveCount(1);
      // The selection panel's action re-roots too.
      await clickModelBox(page, second);
      await actions.getByRole("button", { name: /^Focus on this model: / }).click();
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${second}`);

      await leaveSchemaFocus(page, "crumb");
      // The Schema view as it was: same arrangement, same model selected, its definition shown.
      await expect(page.getByLabel("Workspace mode").getByRole("tab", { name: "Schema" })).toHaveAttribute("aria-selected", "true");
      expect(await arrangement2d(page)).toEqual(before);
      await expect(panel.locator(".selection-fields")).toContainText("node_model");
      await expect(actions.getByRole("button", { name: /^Focus on this model: / })).toBeVisible();
      // Nothing was asked of the gateway: the schema was already loaded.
      expect(requests).toEqual([]);
    });

    test("a double-click or a relationship's ends open it, and it stays apart from a record focus", async ({ page }) => {
      await openSchemaMode(page);
      await renderedGraph(page);
      const card = await pointOfNode2d(page, fixtureSnapshot.nodeModels.map(schemaId));
      const model = card.id.replace("schema-node:", "");
      await page.mouse.dblclick(card.x, card.y);
      const canvas = focusCanvas(page);
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${model}`);
      await leaveSchemaFocus(page, "escape");
      expect((await arrangement2d(page)).selected).toEqual([card.id]);

      // A legal direction of a relationship model offers the model at each end.
      const index = fixtureSnapshot.schemaEdges!.indexOf(link);
      await canvas2d(page).evaluate((element, id) => {
        const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
        cy.elements().unselect();
        const edge = cy.getElementById(id);
        edge.select();
        edge.emit("tap");
      }, `schema-edge:${link.model}:${index}`);
      const panel = selectionPanel(page);
      await expect(panel.locator(".selection-fields")).toContainText("edge_model");
      const actions = panel.getByRole("group", { name: "Schema focus" });
      await expect(actions.getByRole("button")).toHaveCount(4);
      await expect(actions.getByRole("button", { name: `Focus on source: ${first}, links out and in`, exact: true })).toBeVisible();
      await actions.getByRole("button", { name: `Focus on target: ${second}, links out and in`, exact: true }).click();
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${second}`);

      // The Data view does not show a schema focus, and a record focus there is its own.
      await page.getByRole("tab", { name: "Data", exact: true }).click();
      await expect(focusCanvas(page)).toHaveCount(0);
      await renderedGraph(page);
      const form = page.getByRole("form", { name: "Focus on a record" });
      await form.getByLabel("Focus model").selectOption("RoadmapItem");
      await form.getByLabel("Record id").fill("13");
      await form.getByRole("button", { name: "Focus" }).click();
      await expect(canvas).toHaveAttribute("data-focus-root", "RoadmapItem:13");
      await expect(page.getByRole("region", { name: "Focus view", exact: true })).toHaveAttribute("data-focus-subject", "records");
      await expect(page.getByRole("navigation", { name: "Focus path" }).getByRole("button", { name: "All records" })).toBeVisible();
      await expect(page.locator(".focus-summary")).not.toContainText("Schema focus");
      // Back in Schema, the schema focus is where it was left; clearing it returns to the link.
      await page.getByLabel("Workspace mode").getByRole("tab", { name: "Schema" }).click();
      await expect(canvas).toHaveAttribute("data-focus-root", `schema:${second}`);
      await leaveSchemaFocus(page, "button");
      await expect(graphCanvas(page)).toBeVisible();
    });

    test("a model is reached and focused on from the keyboard, through the schema catalogue", async ({ page }) => {
      await openSchemaMode(page);
      await renderedGraph(page);
      const catalogue = schemaPanel(page);
      const entries = catalogue.getByRole("button", { name: /.+/ }).filter({ has: page.locator(".model-swatch") });
      await expect(entries).toHaveCount(fixtureSnapshot.nodeModels.length);
      // Tab from the catalogue's own first control reaches its entries in order.
      await catalogue.getByRole("button", { name: "Collapse schema panel" }).focus();
      await page.keyboard.press("Tab");
      await expect(entries.nth(0)).toBeFocused();
      await page.keyboard.press("Tab");
      await expect(entries.nth(1)).toBeFocused();
      await expect(entries.nth(1)).toHaveAttribute("aria-pressed", "false");
      await page.keyboard.press("Enter");
      await expect(entries.nth(1)).toHaveAttribute("aria-pressed", "true");
      const model = fixtureSnapshot.nodeModels[1];
      const panel = selectionPanel(page);
      await expect(panel.locator(".selection-fields")).toContainText("node_model");
      const action = panel.getByRole("group", { name: "Schema focus" }).getByRole("button", { name: /^Focus on this model: / });
      await action.focus();
      await expect(action).toBeFocused();
      await page.keyboard.press("Enter");
      await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `schema:${model}`);
      await page.keyboard.press("Escape");
      await expect(focusCanvas(page)).toHaveCount(0);
      await expect(entries.nth(1)).toHaveAttribute("aria-pressed", "true");
    });

    test("the 3D Schema view focuses on a model by double-click and returns as it was", async ({ page }) => {
      await openSchemaMode(page);
      await to3d(page);
      const canvas = page.getByTestId("graph-3d");
      await cameraAtRest(canvas);
      await mark3d(page);
      const nearest = await pointAtFirst3d(page, await recordsOnScreen3d(page));
      await page.mouse.dblclick(nearest.x, nearest.y);
      await expect(focusCanvas(page)).toHaveAttribute("data-focus-root", `schema:${nearest.model}`);
      await expect(page.getByRole("navigation", { name: "Focus path" }).locator("[aria-current=location]")).toHaveText(`Schema focus: ${nearest.model}`);
      await expect(canvas).toBeHidden();
      await leaveSchemaFocus(page, "button");
      await expect(canvas).toBeVisible();
      const after = await state3d(page);
      expect({ selected: after.selected, marked: after.marked }).toEqual({ selected: nearest.id, marked: true });
      await expect(selectionPanel(page).locator(".selection-fields")).toContainText("node_model");
    });
  });
});

async function selectForGlow(page: Page, id: string) {
  await page.locator(".graph-canvas").evaluate((element, nodeId) => {
    const cy = (element as HTMLElement & { _cyreg: { cy: Core } })._cyreg.cy;
    cy.nodes().unselect();
    const node = cy.getElementById(nodeId);
    node.select();
    cy.zoom(node.isParent() ? 0.65 : 2);
    cy.center(node);
  }, id);
  await expect(page.locator(".selection-reticule")).toHaveCSS("opacity", "1");
}

async function selectionGlow(page: Page) {
  return page.locator(".selection-reticule").evaluate((element) => {
    const glow = element.querySelector(".selection-glow")!;
    const outer = getComputedStyle(glow);
    const inner = getComputedStyle(glow, "::before");
    const box = glow.getBoundingClientRect();
    return { shape: (element as HTMLElement).dataset.shape, radius: inner.borderRadius,
      innerClip: inner.clipPath, outerClip: outer.clipPath, blur: outer.filter, width: box.width, height: box.height };
  });
}

function collectUnexpectedBrowserErrors(page: Page) {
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

async function openSchemaMode(page: Page) {
  const workspaceMode = page.getByLabel("Workspace mode");
  await workspaceMode.getByRole("tab", { name: "Schema" }).click();
  await expect(workspaceMode.getByRole("tab", { name: "Schema" })).toHaveClass(/active/);
  await expect(schemaPanel(page)).toBeVisible();
  await expect(designSpace(page)).toHaveCount(0);
  await expect(graphCanvas(page)).toBeVisible();
}

async function openDesignMode(page: Page) {
  await page.getByRole("tab", { name: "Design", exact: true }).click();
  await expect(page.getByRole("tabpanel", { name: "Design", exact: true })).toBeVisible();
  await expect(designSpace(page)).toBeVisible();
  await expect(schemaPanel(page)).toHaveCount(0);
  await expect(graphCanvas(page)).toBeVisible();
}

// The 3D graph says when its force layout has stopped and the camera fit has started. Waiting
// for that, not for the "Rendering" overlay to be absent, cannot pass before the layout began.
async function layoutSettled3d(page: Page) {
  await expect(page.getByTestId("graph-3d")).toHaveAttribute("data-layout", "settled", { timeout: LAYOUT_TIMEOUT_MS });
  await expect(page.locator(".rendering-overlay")).toHaveCount(0);
}

// Does something that rebuilds the 3D scene, then waits for the rebuilt layout to settle.
async function layoutRebuilt3d(page: Page, change: () => Promise<unknown>) {
  const canvas = page.getByTestId("graph-3d");
  const before = Number(await canvas.getAttribute("data-layout-generation") ?? 0);
  await change();
  await expect.poll(async () => Number(await canvas.getAttribute("data-layout-generation") ?? 0), { timeout: LAYOUT_TIMEOUT_MS }).toBeGreaterThan(before);
  await layoutSettled3d(page);
}

// Resolves once the camera of a 3D view has not moved for several animation frames in a row.
// Camera moves are timed tweens started synchronously by the action that causes them, so this
// waits for exactly as long as the move takes, however slowly frames are being drawn.
async function cameraAtRest(canvas: Locator, hook: "__flightDeck3d" | "__flightDeckFocus" = "__flightDeck3d") {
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
async function sizeSettled(canvas: Locator, change: () => Promise<unknown>) {
  const before = Number(await canvas.getAttribute("data-size-generation") ?? 0);
  await change();
  await sizeAtRest(canvas);
  await expect.poll(async () => Number(await canvas.getAttribute("data-size-generation") ?? 0)).toBeGreaterThan(before);
}

// Waits out any change of size the canvas has still to answer. A ResizeObserver reports in the
// frame after the size changed, so two frames are let pass for the last report to be in.
async function sizeAtRest(canvas: Locator) {
  await canvas.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(canvas).not.toHaveAttribute("data-size", "settling");
}

// The focus view, with any size change answered and its camera no longer moving.
async function focusAtRest(page: Page) {
  const canvas = page.getByTestId("focus-3d");
  await sizeAtRest(canvas);
  await cameraAtRest(canvas, "__flightDeckFocus");
}

// The 3D views work out what is under the pointer on an animation frame, at most once every
// 50ms, and a click acts on whatever was found last. After moving the mouse, this waits until
// a frame later than that interval has been drawn, so the click lands on what is there now.
async function pointerResolved(canvas: Locator) {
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

function graphCanvas(page: Page): Locator {
  return page.locator(".graph-canvas canvas").first();
}

async function renderedGraph(page: Page) {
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

function schemaPanel(page: Page): Locator {
  return page.getByRole("complementary", { name: "Schema and projection" });
}

function designSpace(page: Page): Locator {
  return page.getByRole("region", { name: "Visual Design Space" });
}

async function makeNodeAndContainerOverride(page: Page, label: string) {
  const design = designSpace(page);
  const nodeSetup = design.getByRole("region", { name: "Node Setup" });
  const containers = design.getByRole("region", { name: "Containers" });
  const layoutMode = design.getByRole("region", { name: "Layout Mode" });

  await nodeSetup.getByLabel("Node model").selectOption("RoadmapItem");
  await nodeSetup.getByLabel("Display name").fill(label);
  await nodeSetup.getByLabel("Colour").selectOption("flight-deck-amber");
  await nodeSetup.getByLabel("Glyph / shape").selectOption("card");
  await nodeSetup.getByLabel("Visual role").selectOption("anchor");
  await containers.getByLabel("Containment source").selectOption("HAS_WORK_SLICE");
  await containers.getByLabel("Render as").selectOption("section");
  await containers.getByLabel("Collapse affordance").selectOption("expanded");
  await layoutMode.getByRole("button", { name: "Container/map" }).click();
}

async function makeNodeEdgeContainerAndLayoutOverrides(page: Page) {
  await makeNodeAndContainerOverride(page, "PM roadmap");
  const edgeLinks = designSpace(page).getByRole("region", { name: "Edge Links" });
  const layoutMode = designSpace(page).getByRole("region", { name: "Layout Mode" });
  await edgeLinks.getByLabel("Edge model").selectOption("HAS_WORK_SLICE");
  await edgeLinks.getByLabel("Link label").fill("contains work");
  await edgeLinks.getByLabel("Link style").selectOption("dependency");
  await edgeLinks.getByLabel("Direction emphasis").selectOption("strong");
  await edgeLinks.getByLabel("Line weight").selectOption("strong");
  await edgeLinks.getByLabel("Line style").selectOption("dashed");
  await edgeLinks.getByLabel("Label visibility").selectOption("always");
  await layoutMode.getByLabel("Layout style").selectOption("groups");
}

async function changeWorkspace(page: Page, workspace: string) {
  await page.getByRole("button", { name: "Change connection" }).click();
  const dialog = page.getByRole("dialog", { name: "Connection settings" });
  await dialog.getByRole("textbox", { name: "Workspace" }).fill(workspace);
  await dialog.getByRole("button", { name: "Save profile" }).click();
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
}

async function createProfile(page: Page, profileName: string, workspace: string) {
  await page.getByRole("button", { name: "Change connection" }).click();
  const dialog = page.getByRole("dialog", { name: "Connection settings" });
  await dialog.getByRole("button", { name: "New profile" }).click();
  await expect(page.getByRole("status").filter({ hasText: "New profile created" })).toBeVisible();
  await dialog.getByRole("textbox", { name: "Profile name" }).fill(profileName);
  await dialog.getByRole("textbox", { name: "Workspace" }).fill(workspace);
  await dialog.getByLabel("Fixture").check();
  await dialog.getByRole("button", { name: "Save profile" }).click();
  await expect(page.getByRole("status").filter({ hasText: "Profile saved" })).toBeVisible();
  await dialog.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText(/fixture snapshot:/i)).toBeVisible({ timeout: 15_000 });
}

function hasNoEffectiveOverrides(value: unknown): boolean {
  if (!value || typeof value !== "object") {
    return true;
  }
  const record = value as {
    nodeModels?: Record<string, unknown>;
    edgeModels?: Record<string, unknown>;
    containers?: Record<string, unknown>;
    layout?: Record<string, unknown>;
  };
  return Object.keys(record.nodeModels ?? {}).length === 0 &&
    Object.keys(record.edgeModels ?? {}).length === 0 &&
    Object.keys(record.containers ?? {}).length === 0 &&
    Object.keys(record.layout ?? {}).length === 0;
}
