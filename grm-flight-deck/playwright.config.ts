import { existsSync } from "node:fs";
import { defineConfig, devices } from "@playwright/test";

// The port the tests start their own Vite server on. It is deliberately not 8081, where a
// developer's own flight deck (or a deployment) is likely to be listening. Set
// GRM_FLIGHT_DECK_E2E_PORT to move it.
const port = Number(process.env.GRM_FLIGHT_DECK_E2E_PORT ?? 18581);
const baseURL = `http://127.0.0.1:${port}`;

// By default the run fails if something already listens on the port (Vite runs with
// --strictPort), so the tests can never silently drive a server they did not start. Set
// GRM_FLIGHT_DECK_E2E_REUSE_SERVER=1 to use a dev server that is already on the port.
const reuseExistingServer = process.env.GRM_FLIGHT_DECK_E2E_REUSE_SERVER === "1";

// PLAYWRIGHT_CHROMIUM_EXECUTABLE names a Chromium to use. Without it, a snap-installed system
// Chromium is used where there is one, otherwise the Chromium that `npx playwright install`
// downloads (which the Playwright container image already has). CI always uses the downloaded
// one, so its browser version is the one package-lock.json pins.
const SNAP_CHROMIUM = "/snap/bin/chromium";
const executablePath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
  ?? (!process.env.CI && existsSync(SNAP_CHROMIUM) ? SNAP_CHROMIUM : undefined);

export default defineConfig({
  testDir: "./tests",
  testMatch: /.*\.visual\.spec\.ts/,
  fullyParallel: false,
  forbidOnly: Boolean(process.env.CI),
  reporter: [["list"], ["html", { outputFolder: "playwright-report", open: "never" }]],
  outputDir: "test-results",
  // WebGL is drawn in software where there is no GPU (CI, containers), which keeps the page
  // busy: give assertions longer than the 5s default to see what they are waiting for.
  expect: { timeout: 10_000 },
  use: {
    baseURL,
    trace: "retain-on-failure",
    screenshot: "only-on-failure"
  },
  webServer: {
    command: `npx vite --host 127.0.0.1 --port ${port} --strictPort`,
    url: baseURL,
    reuseExistingServer,
    timeout: 120_000
  },
  projects: [
    {
      name: "chromium-system",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: { executablePath },
        viewport: { width: 1440, height: 1000 }
      }
    }
  ]
});
