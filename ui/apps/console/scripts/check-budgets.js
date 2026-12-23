// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// U6's bundle-budget gate over the built output: the frame's JavaScript (start, app, root layout and what they
// import statically), each route's own JavaScript beyond the frame (its page and layouts' static imports),
// the frame as Home's first load has it, and all stylesheets, in gzip bytes, against budgets.json (U5). Prints a table per chunk so a PR shows the diff.
// Also fails on a route that budgets.json does not name, so a new page picks its U5 class.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { runInNewContext } from "node:vm";
import { gzipSync } from "node:zlib";

const out = ".svelte-kit/output/client";
const manifest = JSON.parse(readFileSync(`${out}/.vite/manifest.json`, "utf8"));
const budgets = JSON.parse(readFileSync("budgets.json", "utf8"));
const app = readFileSync(".svelte-kit/generated/build/client-optimized/app.js", "utf8");
// SvelteKit writes `route: [leaf, [layouts], [errors]]` with holes for missing levels and `~` before a node with a
// server load: an object literal, not JSON, so it is evaluated in an empty context. A format change fails here.
const literal = app.match(/export const dictionary = (\{[\s\S]*?\});/)?.[1];
if (!literal) throw new Error("SvelteKit's route dictionary not found in app.js: re-check the budget gate");
/** @type {Record<string, unknown[]>} */
const dictionary = runInNewContext(`(${literal})`, Object.create(null));
/** @param {string} d @returns {number} */
const countPages = (d) =>
  readdirSync(d).reduce((n, f) => {
    const p = join(d, f);
    return n + (statSync(p).isDirectory() ? countPages(p) : f === "+page.svelte" ? 1 : 0);
  }, 0);
const pages = countPages("src/routes");
if (Object.keys(dictionary).length !== pages)
  throw new Error(`the dictionary has ${Object.keys(dictionary).length} routes, src/routes ${pages} pages`);
/** @param {unknown} v @returns {number} */
const nodeIndex = (v) => Number(String(v).replace("~", ""));

/** @type {Map<string, number>} */
const sizes = new Map();
/** @param {string} file */
function gz(file) {
  let s = sizes.get(file);
  if (s === undefined) {
    s = gzipSync(readFileSync(`${out}/${file}`), { level: 9 }).length;
    sizes.set(file, s);
  }
  return s;
}
/** @param {(key: string) => boolean} pick */
function keyOf(pick) {
  const k = Object.keys(manifest).find(pick);
  if (!k) throw new Error("manifest entry not found");
  return k;
}
/** Static closure of manifest keys, as output file names. @param {string[]} roots */
function closure(roots) {
  const seen = new Set();
  const files = new Set();
  const stack = [...roots];
  while (stack.length) {
    const k = stack.pop();
    if (!k || seen.has(k)) continue;
    seen.add(k);
    const e = manifest[k];
    files.add(e.file);
    for (const i of e.imports ?? []) stack.push(i);
  }
  return files;
}
const node = (/** @type {number} */ n) => keyOf((k) => k.endsWith(`client-optimized/nodes/${n}.js`));
const sum = (/** @type {Iterable<string>} */ fs) => [...fs].reduce((a, f) => a + gz(f), 0);

const frame = closure([
  keyOf((k) => k.endsWith("runtime/client/entry.js")),
  keyOf((k) => k.endsWith("runtime/client/client-entry.js")), // start imports it at once
  keyOf((k) => k.endsWith("client-optimized/app.js")),
  node(0),
]);
const problems = [];
const rows = [];
const frameBytes = sum(frame);
rows.push(`frame\t${frameBytes}\t${budgets.frameJs}`);
if (frameBytes > budgets.frameJs) problems.push(`frame JS ${frameBytes} B over ${budgets.frameJs} B`);

for (const [route, nodes] of Object.entries(dictionary)) {
  const cls = budgets.routes[route];
  if (!cls) {
    problems.push(`route ${route} has no U5 class in budgets.json`);
    continue;
  }
  const [leaf, layouts = []] = nodes;
  const layoutNodes = /** @type {unknown[]} */ (layouts).filter((l) => l !== undefined && l !== "").map(nodeIndex);
  const own = [...closure([node(nodeIndex(leaf)), ...layoutNodes.map(node)])].filter((f) => !frame.has(f));
  const bytes = sum(own);
  const limit = budgets.classes[cls];
  rows.push(`${route}\t${bytes}\t${limit}\t(${cls}: ${own.join(" ")})`);
  // Home's content is loaded on demand, so what is left here is the frame around a workspace's page: U5's frame line.
  if (route === "/(app)/w/[ws]" && frameBytes + bytes > budgets.frameJs)
    problems.push(`a workspace's frame: ${frameBytes + bytes} B over ${budgets.frameJs} B`);
  // A class missing from `classes` would compare with undefined and pass unchecked.
  if (typeof limit !== "number") problems.push(`route ${route}: class ${cls} has no limit in budgets.json`);
  else if (bytes > limit) problems.push(`route ${route}: ${bytes} B beyond the frame, over ${limit} B (${cls})`);
}

const css = Object.values(manifest).flatMap((e) => e.css ?? []);
const cssBytes = sum(new Set(css));
rows.push(`css\t${cssBytes}\t${budgets.stylesheet}`);
if (cssBytes > budgets.stylesheet) problems.push(`stylesheets ${cssBytes} B over ${budgets.stylesheet} B`);

console.log(`what\tgzip B\tbudget\n${rows.join("\n")}`);
if (problems.length) {
  console.error(problems.join("\n"));
  process.exit(1);
}
