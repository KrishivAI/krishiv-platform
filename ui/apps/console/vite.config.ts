// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console is a single-page application: adapter-static with one fallback page and nothing
// prerendered. The fallback page's start script is hashed into the production policy header.
import adapter from "@sveltejs/adapter-static";
import { sveltekit } from "@sveltejs/kit/vite";
import { vitePreprocess } from "@sveltejs/vite-plugin-svelte";
import { defineConfig } from "vite";
import { thirdPartyNotices } from "./scripts/notices.js";
import { noExamples } from "./scripts/parts.js";

// playwright.git.config.ts only: a build of its own with the Git panel on, for its tests. Never a release.
const testGit = process.env.KRISHIV_TEST_GIT_SERVED === "1";
// playwright.parts.config.ts only: the example pages of the shared parts (src/parts) in place of the console's pages.
const testParts = process.env.KRISHIV_TEST_PARTS === "1";
const out = testParts ? "build-parts" : testGit ? "build-git" : "build";

export default defineConfig({
  plugins: [
    testGit && {
      name: "git-served-for-tests",
      enforce: "pre",
      load: (id) => (id.endsWith("/src/lib/notebooks/served.ts") ? "export const GIT_SERVED = true;" : undefined),
    },
    !testParts && noExamples(),
    sveltekit({
      ...(testParts && { files: { routes: "src/parts" }, outDir: ".svelte-kit-parts" }),
      preprocess: vitePreprocess(),
      // The class that scopes a component's styles, shorter than Svelte's own: it is in every one of their selectors.
      compilerOptions: { cssHash: ({ hash, css }) => `s-${hash(css).slice(0, 4)}` },
      adapter: adapter({ pages: out, assets: out, fallback: "fallback.html", strict: true }),
      // TA5.3: the console's version is the platform's release, so the new-release check can say "reload".
      version: { name: process.env.KRISHIV_PLATFORM_VERSION ?? "0.0.0-dev", pollInterval: 3_600_000 },
    }),
    // B14: THIRD-PARTY-NOTICES.txt of the npm packages in the shipped chunks (scripts/notices.js).
    thirdPartyNotices(),
  ],
  // The browser build puts the modules every page loads into a few files instead of about forty small
  // ones, which compress worse: `frame` is what the frame itself imports, `page` what every page adds.
  // A group also takes everything its modules import. Modules that both use are named in `frame`, because
  // otherwise `page` takes them and the frame has to load `page`; the route budgets then count less.
  // `start` holds what Kit's start file imports before it hands over the release and the base path. With
  // them in `frame`, `$app/env` and `$app/paths` would run too early and read neither.
  // Only the browser build: the server build has other entries and must not run browser code.
  environments: {
    client: {
      build: {
        rolldownOptions: {
          output: {
            codeSplitting: {
              groups: [
                {
                  name: "start",
                  priority: 3,
                  test: /vite[\\/]preload-helper\.js$|[\\/]runtime[\\/]client[\\/]payload\.js$/,
                },
                {
                  name: "frame",
                  priority: 2,
                  test: /[\\/](kit[\\/]src[\\/]runtime[\\/](client[\\/]client|app[\\/](state|paths|env)[\\/]index)\.js|svelte-query[\\/]dist[\\/]context\.js|lib[\\/](frame-query|frame[\\/]several\.svelte|nav|prefs|api[\\/]client|i18n[\\/]runtime\.svelte)\.ts)$/,
                },
                { name: "page", priority: 1, test: /[\\/](ErrorState\.svelte|createQuery\.js)$/ },
                // The styles inside the pages' components in one sheet: apart, most were a few hundred bytes and
                // compressed badly. They are scoped to their component, so loading them all changes no other page.
                {
                  name: "scoped",
                  test: /[\\/]src[\\/](routes[\\/].*\+page|lib[\\/](?!ui[\\/](?!flow|Com))[^\\/]+[\\/].*)\.svelte\?.*lang\.css$/,
                },
              ],
            },
          },
        },
      },
    },
  },
  // In development `vite dev` proxies the API to a running platformd; the gates never use it.
  server: { proxy: { "/api": process.env.KRISHIV_PLATFORMD_URL ?? "http://127.0.0.1:8088" } },
});
