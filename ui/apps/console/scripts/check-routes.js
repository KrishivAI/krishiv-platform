// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA5.1: the console has no server at run time, so no `+page.server`, `+layout.server` or `+server` file, no form
// action (they need a `+page.server`) and no remote function (`*.remote.*`). adapter-static drops a `+server`
// route without a word, so this refuses the files instead.
import { readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { pathToFileURL } from "node:url";

const FORBIDDEN = [/^\+(page|layout)\.server\.[jt]s$/, /^\+server\.[jt]s$/, /\.remote\.[jt]s$/];

/** @param {string} dir @returns {string[]} the forbidden files under `dir`, relative to it */
export function forbiddenRouteFiles(dir) {
  /** @type {string[]} */
  const out = [];
  /** @param {string} d */
  const walk = (d) => {
    for (const n of readdirSync(d)) {
      const p = join(d, n);
      if (statSync(p).isDirectory()) walk(p);
      else if (FORBIDDEN.some((re) => re.test(n))) out.push(relative(dir, p));
    }
  };
  walk(dir);
  return out;
}

// Run directly (not imported by the test): compare as URLs, so a path with a space or `%` still matches.
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const bad = forbiddenRouteFiles(process.argv[2] ?? "src");
  if (bad.length) {
    console.error(`server-side files are not allowed in the console (TA5.1):\n${bad.join("\n")}`);
    process.exit(1);
  }
  console.log("routes: no server-side files");
}
