// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The example pages of the shared parts (`src/parts`, one folder per part) are for tests: playwright.parts.config.ts
// builds them alone into `build-parts`. Every other build holds this plugin, which fails the build when a file of
// `src/parts` is in it, however it got there (an import, a glob, a changed routes folder).

/**
 * The example files among a chunk's module ids.
 * @param {Iterable<string>} ids
 * @returns {string[]}
 */
export function exampleFiles(ids) {
  return [...ids].filter((id) => /\/src\/parts\//.test(id.replaceAll("\\", "/")));
}

/** @returns {import("vite").Plugin} */
export function noExamples() {
  return {
    name: "no-part-examples",
    apply: "build",
    // Every module the build read, also one whose code was dropped from the chunks.
    buildEnd(error) {
      if (error) return;
      const found = exampleFiles(this.getModuleIds());
      if (found.length) this.error(`the examples of shared parts are only for test builds:\n${found.join("\n")}`);
    },
  };
}
