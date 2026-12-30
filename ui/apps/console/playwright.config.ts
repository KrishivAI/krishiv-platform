// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The U6 run: always against the built files served with the production header, never `vite dev`.
import { defineConfig, devices } from "@playwright/test";

const port = Number(process.env.PORT ?? 4173);

export default defineConfig({
  testDir: "tests",
  snapshotPathTemplate: "{testDir}/screens/{arg}{ext}",
  forbidOnly: !!process.env.CI,
  retries: 0,
  // The CI runner is a shared self-hosted host (load 20-40 on 12 cores). At the default half-the-cores (6) workers
  // the browsers starve each other: 6-21 of 62 sign-in/frame tests missed their 5 s waits per run, 0 at 2 workers,
  // whose runs were no slower (3.3-3.7 min against 3.9-6.9 min). Waits and assertions are unchanged.
  workers: process.env.CI ? 2 : undefined,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  // UTC whatever the machine's zone: a date, and "Today" or "Yesterday" for a last sign-in, read the same everywhere.
  use: { baseURL: `http://127.0.0.1:${port}`, timezoneId: "UTC" },
  webServer: {
    command: "node scripts/serve.js build",
    url: `http://127.0.0.1:${port}/`,
    // Never a server already on the port (a `vite dev` would be tested instead of the built files): fail instead.
    reuseExistingServer: false,
    // The upload tests' object store (tests/volume-files.spec.ts routes it): its origin joins `connect-src`.
    env: { PORT: String(port), KRISHIV_OBJECT_STORE_PUBLIC_URL: "http://store.test:9000" },
  },
  projects: [
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
      testIgnore: ["timing.spec.ts", "**/tests/parts/**", "**/tests/live/**"],
    },
    // U5 timing checks: one worker, after the rest, so other tests do not share the CPU with the page measured.
    {
      name: "timing",
      use: { ...devices["Desktop Chrome"] },
      testMatch: "timing.spec.ts",
      dependencies: ["chromium"],
      fullyParallel: false,
    },
  ],
});
