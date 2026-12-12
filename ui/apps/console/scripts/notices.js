// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// Third-party notices of the console bundle (0.1 release checklist B14): a Vite plugin that writes
// `THIRD-PARTY-NOTICES.txt` beside `fallback.html` in the client build, so platformd embeds it and serves it at
// `/THIRD-PARTY-NOTICES.txt`. It names every npm package with code in a shipped chunk (a module whose rendered
// length is above zero; tree-shaken packages are left out), its version and licence, and copies its licence file
// and its NOTICE file when it has one (Apache-2.0 section 4(d)). The fonts the bundle ships (the Red Hat fonts of
// `src/lib/ui/fonts`, SIL OFL 1.1, which wants its copyright and licence with every copy) are not modules, so they
// are taken from the bundle's font assets, each with the licence file beside its source. A shipped package without
// a licence field or a licence file, or a shipped font without a licence file, fails the build. The text holds no
// path, and packages are sorted, so two builds at two paths stay identical (check-reproducible.sh). No new
// dependency.
import { readdirSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, dirname, join, resolve } from "node:path";

export const FILE = "THIRD-PARTY-NOTICES.txt";

/**
 * The package a module id belongs to: the directory after its last `node_modules/` segment (one level, or two for a
 * `@scope/`), or undefined for our own code. Virtual ids (`\0…`) and query suffixes are allowed.
 * @param {string} id
 * @returns {string | undefined} the package's directory
 */
export function packageDir(id) {
  const path = id
    .replace(/^\0/, "")
    .replace(/[?#].*$/, "")
    .replaceAll("\\", "/");
  const at = path.lastIndexOf("/node_modules/");
  if (at < 0) return undefined;
  const rest = path.slice(at + "/node_modules/".length).split("/");
  const depth = rest[0]?.startsWith("@") ? 2 : 1;
  if (rest.length <= depth || rest.slice(0, depth).some((s) => s === "" || s === ".pnpm")) return undefined;
  return path.slice(0, at + "/node_modules/".length) + rest.slice(0, depth).join("/");
}

/**
 * The bundler's own virtual modules that put code in a chunk, by id prefix, with the package that ships them. Any
 * other virtual id with code fails the build, so a new one is named here before it ships unlisted.
 * @type {Record<string, string[]>} prefix -> the resolution chain from this file (`rolldown` through `vite`)
 */
export const VIRTUAL = { "\0vite/": ["vite"], "\0rolldown/": ["vite", "rolldown"] };

/**
 * The package directory at the end of a resolution chain: each name is resolved from the one before it.
 * @param {string[]} chain
 */
function resolveChain(chain) {
  let from = import.meta.url;
  for (const name of chain) from = createRequire(from).resolve(name);
  const dir = packageDir(from);
  if (!dir) throw new Error(`${chain.join(" -> ")} resolved outside node_modules: ${from}`);
  return dir;
}

/**
 * The licence file of a package directory's listing: `LICENSE`, `LICENCE`, `COPYING` with any extension, case
 * ignored; the shortest name first (so `LICENSE` before `LICENSE-APACHE`), undefined if none.
 * @param {string[]} names
 */
export function licenceFile(names) {
  return names
    .filter((n) => /^(licen[cs]e|copying)([.-].*)?$/i.test(n))
    .sort((a, b) => a.length - b.length || (a < b ? -1 : 1))[0];
}

/**
 * The NOTICE file of a package directory's listing (`NOTICE`, `NOTICE.txt`, `NOTICE.md`, case ignored), undefined if
 * none.
 * @param {string[]} names
 */
export function noticeFile(names) {
  return names.filter((n) => /^notice(\.[a-z]+)?$/i.test(n)).sort((a, b) => a.length - b.length || (a < b ? -1 : 1))[0];
}

/** A shipped font asset's extensions. */
const FONT = /\.(woff2?|ttf|otf)$/i;

/**
 * @typedef {{ name: string, version: string, licence: string, text: string, notice?: string }} Notice
 * @typedef {{ files: string[], text: string }} Fonts the font files of one folder and that folder's licence text
 */

/**
 * The notices text: a header, then one block per package, sorted by name and version.
 * @param {Notice[]} notices
 * @param {Fonts[]} [fonts]
 */
export function render(notices, fonts = []) {
  const rule = "-".repeat(78);
  const sorted = [...notices].sort((a, b) =>
    a.name === b.name ? (a.version < b.version ? -1 : 1) : a.name < b.name ? -1 : 1,
  );
  const head = [
    "Krishiv platform console: third-party notices",
    "",
    "The console's built files include code from the npm packages below and the font files after them.",
    "Each package is listed with its version, its licence, the licence text it ships and its NOTICE",
    "file when it has one; each set of fonts with the licence text beside it. The console itself is",
    "under the GNU Affero General Public License version 3; see LICENSE and NOTICE in the Krishiv",
    "platform's source.",
    "",
    `${sorted.length} packages:`,
    ...sorted.map((n) => `  ${n.name} ${n.version} (${n.licence})`),
    ...(fonts.length ? ["", "Fonts:", ...fonts.flatMap((f) => f.files.map((file) => `  ${file}`))] : []),
  ];
  const clean = (/** @type {string} */ t) => t.replace(/\r\n?/g, "\n").trimEnd();
  const blocks = sorted.map((n) =>
    [
      rule,
      `${n.name} ${n.version}`,
      `License: ${n.licence}`,
      "",
      clean(n.text),
      ...(n.notice ? ["", "NOTICE:", "", clean(n.notice)] : []),
    ].join("\n"),
  );
  const fontBlocks = fonts.map((f) => [rule, `Fonts: ${f.files.join(", ")}`, "", clean(f.text)].join("\n"));
  return `${[head.join("\n"), ...blocks, ...fontBlocks].join("\n\n")}\n`;
}

/**
 * Reads a package directory's notice, or the reason it has none.
 * @param {string} dir
 * @returns {Notice | string}
 */
function read(dir) {
  /** @type {{ name?: string, version?: string, license?: unknown }} */
  const pkg = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  const label = `${pkg.name ?? dir} ${pkg.version ?? ""}`.trim();
  if (typeof pkg.license !== "string" || !pkg.license) return `${label}: no licence field`;
  const names = readdirSync(dir);
  const file = licenceFile(names);
  if (!file) return `${label}: no licence file`;
  const notice = noticeFile(names);
  return {
    name: pkg.name ?? dir,
    version: pkg.version ?? "",
    licence: pkg.license,
    text: readFileSync(join(dir, file), "utf8"),
    ...(notice ? { notice: readFileSync(join(dir, notice), "utf8") } : {}),
  };
}

/**
 * What a client bundle ships that the notices name: its npm packages' notices, its fonts (by folder, with that
 * folder's licence text), and what is missing. `root` is the build's root, which font assets' source names are
 * relative to.
 * @param {Record<string, any>} bundle the `generateBundle` bundle
 * @param {string} root
 * @returns {{ notices: Notice[], fonts: Fonts[], problems: string[] }}
 */
export function collect(bundle, root) {
  /** @type {Set<string>} */
  const dirs = new Set();
  /** @type {Map<string, Set<string>>} folder -> font file names */
  const fontDirs = new Map();
  const problems = [];
  for (const out of Object.values(bundle)) {
    if (out.type === "asset") {
      if (!FONT.test(out.fileName)) continue;
      const sources = out.originalFileNames ?? [];
      if (sources.length === 0) problems.push(`font ${out.fileName}: no source file to find its licence by`);
      for (const source of sources) {
        const file = resolve(root, source);
        const set = fontDirs.get(dirname(file)) ?? new Set();
        set.add(basename(file));
        fontDirs.set(dirname(file), set);
      }
      continue;
    }
    if (out.type !== "chunk") continue;
    for (const [id, m] of Object.entries(out.modules)) {
      if (m.renderedLength === 0) continue;
      const dir = packageDir(id);
      if (dir) dirs.add(dir);
      else if (id.startsWith("\0")) {
        const prefix = Object.keys(VIRTUAL).find((p) => id.startsWith(p));
        if (!prefix) problems.push(`unknown virtual module ${JSON.stringify(id)} has code`);
        else dirs.add(resolveChain(VIRTUAL[prefix] ?? []));
      }
    }
  }
  /** @type {Map<string, Notice>} */
  const notices = new Map();
  for (const dir of dirs) {
    const n = read(dir);
    if (typeof n === "string") problems.push(n);
    else notices.set(`${n.name}@${n.version}`, n);
  }
  /** @type {Fonts[]} */
  const fonts = [];
  for (const [dir, files] of [...fontDirs].sort(([a], [b]) => (a < b ? -1 : 1))) {
    const names = [...files].sort();
    const file = licenceFile(readdirSync(dir));
    if (!file) problems.push(`fonts ${names.join(", ")}: no licence file beside them`);
    else fonts.push({ files: names, text: readFileSync(join(dir, file), "utf8") });
  }
  return { notices: [...notices.values()], fonts, problems: problems.sort() };
}

/**
 * The plugin. Only the client build's chunks are shipped (adapter-static copies `.svelte-kit/output/client`), so
 * the server build is skipped.
 * @returns {import("vite").Plugin}
 */
export function thirdPartyNotices() {
  return {
    name: "krishiv-third-party-notices",
    apply: "build",
    generateBundle(_options, bundle) {
      if (this.environment.name !== "client") return;
      const { notices, fonts, problems } = collect(bundle, this.environment.config.root);
      if (problems.length) this.error(`third-party notices incomplete:\n${problems.join("\n")}`);
      if (notices.length === 0) this.error("third-party notices: no npm package found in the bundle");
      this.emitFile({ type: "asset", fileName: FILE, source: render(notices, fonts) });
    },
  };
}
