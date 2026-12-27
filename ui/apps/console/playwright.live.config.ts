// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Tests against a running install, its own console and computes, with nothing stubbed: tests/live/. Run by
// deploy/compose/first-query-check.sh, which sets KRISHIV_LIVE_SESSION.
import { readFileSync } from "node:fs";
import { defineConfig, devices } from "@playwright/test";

// The console's own origin, not another address of the same port: a change from any other origin is refused.
const session = JSON.parse(readFileSync(process.env.KRISHIV_LIVE_SESSION ?? "", "utf8")) as { origin: string };

export default defineConfig({
  testDir: "tests/live",
  outputDir: process.env.KRISHIV_LIVE_OUTPUT ?? "test-results/live",
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  timeout: 120_000,
  reporter: "list",
  use: { baseURL: session.origin, timezoneId: "UTC" },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
