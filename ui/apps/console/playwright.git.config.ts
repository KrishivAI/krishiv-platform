// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Git panel's tests while releases keep it off (`GIT_SERVED` false): the same built-file run, on a build of its own
// with the panel on (vite.config.ts). Remove with the switch, when the server answers the git-copies routes.
import { defineConfig, devices } from "@playwright/test";
import base from "./playwright.config";

process.env.KRISHIV_TEST_GIT_SERVED = "1";
const port = Number(process.env.PORT ?? 4173);

export default defineConfig({
  ...base,
  testMatch: "notebook-git.spec.ts",
  webServer: {
    command:
      "node scripts/gen-messages.js --check && node_modules/.bin/svelte-kit sync && node_modules/.bin/vite build && " +
      "node scripts/csp-hash.js build-git && node scripts/serve.js build-git",
    url: `http://127.0.0.1:${port}/`,
    reuseExistingServer: false,
    timeout: 180_000,
    env: { PORT: String(port), KRISHIV_TEST_GIT_SERVED: "1" },
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
