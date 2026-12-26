// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The shared parts' tests, on a build that holds only their example pages (`src/parts`; vite.config.ts).
import { defineConfig, devices } from "@playwright/test";
import base from "./playwright.config";

const port = Number(process.env.PORT ?? 4173);

export default defineConfig({
  ...base,
  testDir: "tests/parts",
  webServer: {
    command:
      "node scripts/gen-messages.js --check && node_modules/.bin/svelte-kit sync && node_modules/.bin/vite build && " +
      "node scripts/csp-hash.js build-parts && node scripts/serve.js build-parts",
    url: `http://127.0.0.1:${port}/`,
    reuseExistingServer: false,
    timeout: 180_000,
    env: { PORT: String(port), KRISHIV_TEST_PARTS: "1" },
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
