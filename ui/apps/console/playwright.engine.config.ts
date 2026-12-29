// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console on a real platformd and a real engine, with nothing stubbed. `crates/platformd/tests/console_on_engine.rs`
// starts both and runs this through scripts/e2e-container.sh with the one-time setup link of its install.
import { defineConfig, devices } from "@playwright/test";

const link = process.env.KRISHIV_E2E_SETUP_LINK;
if (!link) throw new Error("KRISHIV_E2E_SETUP_LINK is not set: run crates/platformd/tests/console_on_engine.rs");

export default defineConfig({
  testDir: "tests-engine",
  outputDir: "test-results/engine",
  forbidOnly: !!process.env.CI,
  // One install, used once: a second try would find its setup link spent.
  retries: 0,
  workers: 1,
  reporter: "list",
  // The first query may wait for the compute's first start.
  timeout: 240_000,
  use: {
    ...devices["Desktop Chrome"],
    baseURL: new URL(link).origin,
    timezoneId: "UTC",
    screenshot: "only-on-failure",
  },
});
