// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// U6 "no inline styles" and TA5.12 rule 2 over the built files: no `style=` in markup or in a template a script clones, no
// style attribute set from script, no <style> element in markup or made at run time, no handler attribute, and no script
// made from text. ESLint (svelte/no-inline-styles) covers the sources; this covers what dependencies ship.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

const RULES = [
  [/<[a-z][^<>]*\sstyle\s*=/i, "a style= attribute in markup"],
  [/setAttribute\(\s*["'`]style["'`]/, 'setAttribute("style")'],
  [/createElement\(\s*["'`]style["'`]/, "a <style> element made at run time"],
  [/<style[\s>/]/i, "a <style> element in markup or in a string a script inserts"],
  [/<[a-z][^<>]*\son[a-z]+\s*=/i, "an inline handler"],
  [/\bnew\s+Function\s*\(|\beval\s*\(/, "a script made from text"],
  [/\bset(Timeout|Interval)\(\s*["'`]/, "a timer made from text"],
];

/** @param {string} dir @returns {string[]} */
function walk(dir) {
  return readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
}
const problems = [];
for (const file of walk(process.argv[2] ?? "build").filter((f) => /\.(html|js)$/.test(f))) {
  const text = readFileSync(file, "utf8");
  for (const [re, what] of RULES) {
    const m = text.match(re);
    if (m) problems.push(`${file}: ${what}: …${text.slice(Math.max(0, (m.index ?? 0) - 40), (m.index ?? 0) + 80)}…`);
  }
}
if (problems.length) {
  console.error(problems.join("\n"));
  process.exit(1);
}
console.log("built files: no inline style, handler or text-made script");
