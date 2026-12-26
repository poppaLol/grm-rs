import { defineConfig, devices } from "@playwright/test";

// The dev server port. Set GRM_FLIGHT_DECK_E2E_PORT to run beside something already on 8081:
// with the default, a server found on 8081 is reused, whatever it is serving.
const port = Number(process.env.GRM_FLIGHT_DECK_E2E_PORT ?? 8081);
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "./tests",
  testMatch: /.*\.visual\.spec\.ts/,
  fullyParallel: false,
  reporter: [["list"], ["html", { outputFolder: "playwright-report", open: "never" }]],
  outputDir: "test-results",
  use: {
    baseURL,
    trace: "retain-on-failure",
    screenshot: "only-on-failure"
  },
  webServer: {
    command: `npx vite --host 127.0.0.1 --port ${port} --strictPort`,
    url: baseURL,
    reuseExistingServer: !process.env.CI,
    timeout: 120_000
  },
  projects: [
    {
      name: "chromium-system",
      use: {
        ...devices["Desktop Chrome"],
        launchOptions: {
          executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ?? "/snap/bin/chromium"
        },
        viewport: { width: 1440, height: 1000 }
      }
    }
  ]
});
