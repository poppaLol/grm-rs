import { expect, type Page, test } from "@playwright/test";
import { DRAWING_BUDGET_2D, DRAWING_BUDGET_3D } from "../src/drawingBudget";
import { fixtureSnapshot } from "../src/fixtures";
import { overviewFromSnapshot, summaryText, workspaceSummary } from "../src/workspaceSummary";
import {
  collectUnexpectedBrowserErrors,
  connectToLargeWorkspace,
  connectToSummary,
  drawn2d,
  LAYOUT_TIMEOUT_MS,
  openData,
  pageErrors,
  renderedGraph,
  summaryPage,
  TEST_3D_TIMEOUT_MS
} from "./flightDeckHelpers";

// A workspace far under either drawing budget, and one far over both.
const SMALL = 60;
const LARGE = Math.max(DRAWING_BUDGET_2D, DRAWING_BUDGET_3D) + 3000;
const VIEWPORTS = [{ width: 1440, height: 1000 }, { width: 390, height: 844 }];

/**
 * Every call the page makes to the gateway from now on, as the last part of its path
 * ("summary", "snapshot", "focus", ...), in the order made.
 */
function gatewayCalls(page: Page): string[] {
  const calls: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.startsWith("/api/")) calls.push(url.pathname.replace(/^\/api\/(workspaces\/[^/]+\/)?/, ""));
  });
  return calls;
}

/** The calls that bring records, or could: all the page may make before the Data tab is opened is the rest. */
const RECORD_CALLS = ["snapshot", "focus", "query"];
/** What connecting asks the gateway: who is connected, the model colours, and the schema and counts. */
const CONNECT_CALLS = ["security/audit/status", "security/status", "summary", "visual-projection"];

function selectedTab(page: Page) {
  return page.getByRole("tablist", { name: "Workspace mode" }).getByRole("tab", { selected: true });
}

/** The page's text as the summary model writes it: what is on screen is compared with this. */
function modelRows(page: Page) {
  return page.getByTestId("summary-models").locator("tbody tr").evaluateAll((rows) =>
    rows.map((row) => [row.getAttribute("data-model"), Number(row.getAttribute("data-count"))]));
}

function linkRows(page: Page) {
  return page.getByTestId("summary-links").locator("tbody tr").evaluateAll((rows) =>
    rows.map((row) => [row.getAttribute("data-from"), row.getAttribute("data-to"), row.getAttribute("data-link-model"), Number(row.getAttribute("data-count"))]));
}

test.describe("flight-deck Summary page", () => {
  test.describe.configure({ timeout: TEST_3D_TIMEOUT_MS });

  test.beforeEach(async ({ page }) => {
    collectUnexpectedBrowserErrors(page);
  });

  test.afterEach(async ({ page }) => {
    expect(pageErrors.get(page) ?? []).toEqual([]);
  });

  for (const size of [{ name: "small", records: SMALL }, { name: "large", records: LARGE }]) {
    for (const viewport of VIEWPORTS) {
      test(`a ${size.name} workspace opens on Summary and fetches no records until Data is opened, at ${viewport.width}px`, async ({ page }) => {
        await page.setViewportSize(viewport);
        const calls = gatewayCalls(page);
        const { full, limits } = await connectToLargeWorkspace(page, { records: size.records, limit: size.records, open: "summary" });
        const expected = workspaceSummary(overviewFromSnapshot(full), size.records);
        const summary = summaryPage(page);

        // Summary is where the workspace opens, whatever its size.
        await expect(selectedTab(page)).toHaveText("Summary");
        await expect(page.getByRole("tabpanel", { name: "Summary", exact: true })).toBeVisible();
        await expect(summary).toHaveAttribute("data-records", String(size.records));
        await expect(page.locator(".status-line")).toContainText("service summary:");

        // What it says is what the summary model says, in the model's order.
        await expect(summary.getByRole("heading", { name: full.workspace })).toBeVisible();
        await expect(page.getByTestId("summary-description")).toHaveText(expected.description.join(" "));
        const totals = await page.getByTestId("summary-totals").locator("[data-total]").evaluateAll((items) =>
          Object.fromEntries(items.map((item) => [item.getAttribute("data-total"), Number(item.getAttribute("data-value"))])));
        expect(totals).toEqual({ records: full.nodes.length, links: full.edges.length, models: 8, "link-models": 16 });
        expect(await modelRows(page)).toEqual(expected.models.map((model) => [model.name, model.records]));
        expect(await linkRows(page)).toEqual(expected.links.map((link) => [link.from, link.to, link.linkModel, link.links]));
        // Each model's id field and fields, compactly.
        const ticket = page.getByTestId("summary-models").locator('tr[data-model="Ticket"]');
        await expect(ticket.locator(".summary-fields li")).toHaveText(["ticketIdid", "titlestring", "status?string"]);
        await expect(page.getByTestId("summary-budget-note")).toHaveText(expected.budgetNote);

        if (size.records === SMALL) {
          // Figures written out here, so the page is not only compared with its own model.
          await expect(page.getByTestId("summary-description")).toContainText("This workspace holds 60 records in 8 models and 103 links in 16 link models.");
          await expect(page.getByTestId("summary-description")).toContainText("The largest model is Ticket with 21 records, 35.0% of all records.");
          expect((await modelRows(page)).slice(0, 3)).toEqual([["Ticket", 21], ["Commit", 13], ["Review", 9]]);
          await expect(page.getByTestId("summary-data-choice")).toHaveAttribute("data-over-budget", "none");
          await expect(page.getByTestId("summary-budget-note")).toHaveText("Data loads all 60 records, within the drawing budget of 5,000 records in 2D and 1,500 in 3D.");
        } else {
          await expect(page.getByTestId("summary-description")).toContainText("This workspace holds 8,000 records in 8 models and 13,760 links in 16 link models.");
          // Over the budget is said here, plainly, before anything is loaded.
          await expect(page.getByTestId("summary-data-choice")).toHaveAttribute("data-over-budget", "2d 3d");
          await expect(page.getByTestId("summary-budget-note")).toContainText("Data loads all 8,000 records. That is over the drawing budget of 5,000 records in 2D and 1,500 in 3D");
        }

        // The page fits its width: nothing in it scrolls sideways.
        const sizing = await page.evaluate(() => ({ width: document.documentElement.clientWidth, content: document.documentElement.scrollWidth }));
        expect(sizing.content).toBeLessThanOrEqual(sizing.width);
        const widest = await summary.locator(".summary-body > *, .summary-table, .summary-choice").evaluateAll((items) =>
          Math.max(...items.map((item) => item.getBoundingClientRect().right)));
        expect(widest).toBeLessThanOrEqual(viewport.width);
        await page.screenshot({ path: `test-results/summary-${size.name}-${viewport.width}.png`, fullPage: true });

        // All of that came from the schema and the counts: no call that brings records was made.
        expect([...new Set(calls)].sort()).toEqual(CONNECT_CALLS);
        expect(calls.filter((call) => call === "summary")).toHaveLength(1);
        expect(calls.filter((call) => RECORD_CALLS.includes(call))).toEqual([]);
        expect(limits).toEqual([]);

        // Data is one click away, and behaves as it did: the snapshot is loaded once, at the
        // connection's limit, and drawn or held against the drawing budget.
        await page.getByTestId("summary-open-data").click();
        await expect(selectedTab(page)).toHaveText("Data");
        await expect(page.locator(".status-line")).toContainText("service snapshot:", { timeout: 15_000 });
        expect(limits).toEqual([size.records]);
        expect(calls.filter((call) => call === "snapshot")).toHaveLength(1);
        if (size.records === SMALL) {
          await drawn2d(page, SMALL);
          await expect(page.getByTestId("drawing-budget")).toHaveCount(0);
        } else {
          await expect(page.getByTestId("drawing-budget")).toHaveAttribute("data-records", String(LARGE));
          await expect(page.locator(".graph-canvas")).toHaveCount(0);
        }

        // Going back to Summary and to Data again asks for nothing more.
        await page.getByRole("tab", { name: "Summary", exact: true }).click();
        await expect(summary).toHaveAttribute("data-state", "ready");
        await page.getByRole("tab", { name: "Data", exact: true }).click();
        await expect(page.getByTestId(size.records === SMALL ? "graph-2d" : "drawing-budget")).toBeVisible();
        expect(limits).toEqual([size.records]);
        expect(calls.filter((call) => call === "summary")).toHaveLength(1);
      });
    }
  }

  test("the built-in fixture opens on Summary too, and Data draws it when opened", async ({ page }) => {
    await page.goto("/");
    const summary = summaryPage(page);
    await expect(summary).toHaveAttribute("data-state", "ready", { timeout: 15_000 });
    await expect(selectedTab(page)).toHaveText("Summary");
    await expect(page.locator(".status-line")).toContainText("fixture summary:");
    await expect(page.locator(".graph-canvas")).toHaveCount(0);
    const expected = workspaceSummary(overviewFromSnapshot(fixtureSnapshot), 300);
    await expect(page.getByTestId("summary-description")).toHaveText(expected.description.join(" "));
    await expect(page.getByTestId("summary-description")).toContainText(`This workspace holds ${fixtureSnapshot.nodes.length} records in 5 models and ${fixtureSnapshot.edges.length} links in 4 link models.`);
    expect(await modelRows(page)).toEqual(expected.models.map((model) => [model.name, model.records]));

    await openData(page);
    expect((await renderedGraph(page)).nodes).toHaveLength(fixtureSnapshot.nodes.length);
  });

  test("empty models and unused link models are marked, and said in the description", async ({ page }) => {
    // Five records: two models hold them and six are empty.
    const { full } = await connectToLargeWorkspace(page, { records: 5, limit: 300, open: "summary" });
    const expected = workspaceSummary(overviewFromSnapshot(full), 300);
    await expect(page.getByTestId("summary-description")).toHaveText(expected.description.join(" "));
    await expect(page.getByTestId("summary-description")).toContainText("Six models are empty: Build, Person, Release, Review, Service and Team.");
    expect(await modelRows(page)).toEqual([["Ticket", 4], ["Commit", 1], ["Build", 0], ["Person", 0], ["Release", 0], ["Review", 0], ["Service", 0], ["Team", 0]]);
    const models = page.getByTestId("summary-models");
    await expect(models.locator("tbody tr.empty")).toHaveCount(6);
    await expect(models.locator('tr[data-model="Build"] td.number')).toHaveText("empty");
    const unused = expected.links.filter((link) => link.links === 0).length;
    expect(unused).toBeGreaterThan(0);
    await expect(page.getByTestId("summary-links").locator("tbody tr.empty")).toHaveCount(unused);
  });

  test("a focus from Summary fetches that record's tree and not the snapshot, which loads when the focus is cleared", async ({ page }) => {
    const calls = gatewayCalls(page);
    const { full, limits } = await connectToLargeWorkspace(page, { records: SMALL, limit: SMALL, open: "summary" });
    const ticket = full.nodes.find((node) => node.model === "Ticket")!;

    const form = page.getByRole("form", { name: "Focus on one record" });
    // The models that have records, largest first.
    await expect(form.getByLabel("Model")).toHaveValue("Ticket");
    await expect(form.getByRole("button", { name: "Focus" })).toBeDisabled();
    await form.getByLabel("Record id").fill(ticket.id);
    await form.getByRole("button", { name: "Focus" }).click();

    // The focus view stands in front of the Data view.
    await expect(selectedTab(page)).toHaveText("Data");
    await expect(page.getByTestId("focus-3d")).toHaveAttribute("data-focus-root", `Ticket:${ticket.id}`, { timeout: LAYOUT_TIMEOUT_MS });
    expect(calls.filter((call) => call === "focus")).toHaveLength(1);
    expect(limits).toEqual([]);
    expect(calls).not.toContain("snapshot");

    // Clearing the focus shows the Data view, which now loads its records.
    await page.getByRole("button", { name: "Clear focus" }).first().click();
    await expect(page.getByTestId("focus-3d")).toHaveCount(0);
    await drawn2d(page, SMALL);
    expect(limits).toEqual([SMALL]);
  });

  test("Schema opens from Summary and works from the schema alone", async ({ page }) => {
    const calls = gatewayCalls(page);
    const { limits } = await connectToLargeWorkspace(page, { records: LARGE, limit: LARGE, open: "summary" });
    await page.getByTestId("summary-open-schema").click();
    await expect(selectedTab(page)).toHaveText("Schema");
    const panel = page.getByRole("complementary", { name: "Schema and projection" });
    await expect(panel).toBeVisible();
    // The eight models are drawn, and one can be selected and read.
    expect((await renderedGraph(page)).nodes).toHaveLength(8);
    await panel.getByRole("button", { name: "Ticket", exact: true }).click();
    const details = page.getByRole("complementary", { name: "Selection" });
    await expect(details.getByRole("heading", { name: "Ticket" })).toBeVisible();
    await expect(details).toContainText("ticketId");
    // The schema filter narrows it, as it does with records loaded.
    await page.getByRole("textbox", { name: "Schema filter" }).fill("TEAM_LINKS_TICKET");
    await expect.poll(async () => (await renderedGraph(page)).nodes.length).toBe(2);

    expect(limits).toEqual([]);
    expect(calls.filter((call) => RECORD_CALLS.includes(call))).toEqual([]);
  });

  test("refreshing the summary reads the counts again, and a new connection lands on Summary again", async ({ page }) => {
    const calls = gatewayCalls(page);
    const { full, limits } = await connectToLargeWorkspace(page, { records: SMALL, limit: SMALL, open: "summary" });
    const summary = summaryPage(page);
    const first = await summary.innerText();

    // The workspace grows by one ticket; the page says so after a refresh, and not before.
    const counts = full.summary!.fullWorkspace;
    counts.nodeCount += 1;
    counts.nodeCounts.Ticket += 1;
    await expect(summary).toHaveAttribute("data-records", String(SMALL));
    const refresh = summary.getByRole("button", { name: "Refresh summary" });
    await refresh.click();
    await expect(summary).toHaveAttribute("data-records", String(SMALL + 1));
    await expect(refresh).toBeEnabled();
    await expect(page.getByTestId("summary-description")).toContainText("The largest model is Ticket with 22 records");
    expect(calls.filter((call) => call === "summary")).toHaveLength(2);
    expect(limits).toEqual([]);
    counts.nodeCount -= 1;
    counts.nodeCounts.Ticket -= 1;

    // Data, then a new connection: it lands on Summary again, and asks for the records again
    // only when Data is opened again.
    await openData(page);
    await drawn2d(page, SMALL);
    expect(limits).toEqual([SMALL]);
    await page.getByRole("button", { name: "Disconnect", exact: true }).click();
    await expect(page.getByText("Not connected.", { exact: true })).toBeVisible();
    await expect(selectedTab(page)).toHaveText("Data");
    await connectToSummary(page);
    await expect(selectedTab(page)).toHaveText("Summary");
    await expect(page.locator(".graph-canvas")).toHaveCount(0);
    expect(limits).toEqual([SMALL]);
    // The same schema and counts give the same page, to the letter.
    expect(await summary.innerText()).toBe(first);
    expect(first).toContain(summaryText(workspaceSummary(overviewFromSnapshot(full), SMALL)).split("\n")[2]);

    await openData(page);
    await drawn2d(page, SMALL);
    expect(limits).toEqual([SMALL, SMALL]);
  });

  test("records that fail to load leave the connection and the Summary page, and can be tried again", async ({ page }) => {
    const { limits } = await connectToLargeWorkspace(page, { records: SMALL, limit: SMALL, open: "summary" });
    let failures = 1;
    await page.route("**/api/workspaces/*/snapshot*", async (route) => {
      if (failures > 0) {
        failures -= 1;
        await route.fulfill({ status: 503, contentType: "text/plain", body: "Datasource unavailable" });
      } else {
        await route.fallback();
      }
    });
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    const pending = page.getByTestId("records-pending");
    await expect(pending).toHaveAttribute("data-status", "failed");
    await expect(pending.getByRole("alert")).toContainText("snapshot request failed: HTTP 503");
    await expect(page.getByRole("button", { name: "Disconnect", exact: true })).toHaveAttribute("aria-pressed", "true");
    // The browser reports the failed request on its console; nothing else went wrong.
    const errors = pageErrors.get(page) ?? [];
    expect(errors.every((message) => message.includes("503"))).toBeTruthy();
    errors.length = 0;

    // The Summary page is still there, and does not ask for the records again.
    await page.getByRole("tab", { name: "Summary", exact: true }).click();
    await expect(summaryPage(page)).toHaveAttribute("data-state", "ready");
    await page.getByRole("tab", { name: "Data", exact: true }).click();
    await expect(pending).toHaveAttribute("data-status", "failed");
    expect(limits).toEqual([]);

    await pending.getByRole("button", { name: "Try again" }).click();
    await drawn2d(page, SMALL);
    expect(limits).toEqual([SMALL]);
  });
});
