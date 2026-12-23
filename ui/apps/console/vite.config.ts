// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console is a single-page application: adapter-static with one fallback page and nothing
// prerendered. The fallback page's start script is hashed into the production policy header.
import adapter from "@sveltejs/adapter-static";
import { sveltekit } from "@sveltejs/kit/vite";
import { vitePreprocess } from "@sveltejs/vite-plugin-svelte";
import { defineConfig } from "vite";
import { thirdPartyNotices } from "./scripts/notices.js";

// playwright.git.config.ts only: a build of its own with the Git panel on, for its tests. Never a release.
const testGit = process.env.KRISHIV_TEST_GIT_SERVED === "1";
const out = testGit ? "build-git" : "build";

export default defineConfig({
  plugins: [
    testGit && {
      name: "git-served-for-tests",
      enforce: "pre",
      load: (id) => (id.endsWith("/src/lib/notebooks/served.ts") ? "export const GIT_SERVED = true;" : undefined),
    },
    sveltekit({
      preprocess: vitePreprocess(),
      adapter: adapter({ pages: out, assets: out, fallback: "fallback.html", strict: true }),
      // TA5.3: the console's version is the platform's release, so the new-release check can say "reload".
      version: { name: process.env.KRISHIV_PLATFORM_VERSION ?? "0.0.0-dev", pollInterval: 3_600_000 },
    }),
    // B14: THIRD-PARTY-NOTICES.txt of the npm packages in the shipped chunks (scripts/notices.js).
    thirdPartyNotices(),
  ],
  // In development `vite dev` proxies the API to a running platformd; the gates never use it.
  server: { proxy: { "/api": process.env.KRISHIV_PLATFORMD_URL ?? "http://127.0.0.1:8088" } },
});
