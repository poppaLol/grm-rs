import { defineConfig } from "@playwright/test";
import base from "./playwright.config";

// Runs the drawing-budget measurement (tests/drawingBudget.measure.ts) with the same browser
// and server as the test suite. It is a measurement, not a test: nothing here runs in CI.
export default defineConfig({
  ...base,
  testMatch: /drawingBudget\.measure\.ts/,
  reporter: [["list"]],
  outputDir: "test-results/measure",
  workers: 1,
  retries: 0
});
