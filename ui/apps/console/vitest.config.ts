// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Two projects (U6 "Vitest + Testing Library"): `unit` in Node for modules, `view` in jsdom for components
// (`*.svelte.test.ts`). The Svelte plugin compiles runes in `.svelte.ts` modules and components.
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [svelte()],
  // Kit's virtual modules exist only under its plugin; tests get a stand-in.
  resolve: { alias: { "$app/paths": fileURLToPath(new URL("src/lib/test/app-paths.ts", import.meta.url)) } },
  test: {
    projects: [
      {
        extends: true,
        test: {
          name: "unit",
          include: ["src/**/*.test.ts", "scripts/**/*.test.ts"],
          exclude: ["src/**/*.svelte.test.ts"],
          environment: "node",
        },
      },
      {
        extends: true,
        resolve: { conditions: ["browser"] },
        test: { name: "view", include: ["src/**/*.svelte.test.ts"], environment: "jsdom" },
      },
    ],
  },
});
