// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Tests against a running install, its own console and computes, with nothing stubbed: tests/live/. Run by
// deploy/compose/first-query-check.sh, which sets KRISHIV_LIVE_URL and KRISHIV_LIVE_SESSION.
import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "tests/live",
  outputDir: process.env.KRISHIV_LIVE_OUTPUT ?? "test-results/live",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  timeout: 120_000,
  reporter: "list",
  use: { baseURL: process.env.KRISHIV_LIVE_URL, timezoneId: "UTC" },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
