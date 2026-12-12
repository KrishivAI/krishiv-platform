// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA6.19: the licence check of the npm dependencies, over `pnpm --recursive licenses list --json` (pnpm 12 lists
// only the current project without it) (no new dependency). The allow list is `allowed` in the root's licensing.toml
// (one list with deny.toml); a missing or empty list fails. A package whose licence is missing or not allowed fails
// (SPDX grouping kept: an `OR` passes when one side is allowed, an `AND` when both are); exceptions name the package
// and why.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";

/**
 * The `allowed = [...]` array of licensing.toml: quoted strings, `#` comments, any layout. Only this key is read, so
 * no TOML parser is needed (no new dependency); a missing key or an empty list throws.
 * @param {string} toml
 * @returns {Set<string>}
 */
export function allowList(toml) {
  const body = /^allowed\s*=\s*\[([^\]]*)\]/m.exec(
    toml.replace(/#.*$/gm, ""),
  )?.[1];
  if (body === undefined)
    throw new Error("licensing.toml has no `allowed` list");
  const names = [...body.matchAll(/"([^"]+)"/g)].map((m) => m[1] ?? "");
  if (names.length === 0)
    throw new Error("licensing.toml's `allowed` list is empty");
  return new Set(names);
}

const ALLOW = allowList(
  readFileSync(
    fileURLToPath(new URL("../../licensing.toml", import.meta.url)),
    "utf8",
  ),
);
/** @type {Record<string, { licence: string, why: string }>} */
const EXCEPTIONS = {
  argparse: {
    licence: "Python-2.0",
    why: "dev only: openapi-typescript's YAML reader",
  },
  minimatch: {
    licence: "BlueOak-1.0.0",
    why: "dev only: build and lint tooling; permissive",
  },
  "@isaacs/nonrecursive-glob-match": {
    licence: "BlueOak-1.0.0",
    why: "dev only: minimatch's helper; permissive",
  },
  "lru-cache": {
    licence: "BlueOak-1.0.0",
    why: "dev only: jsdom (view tests); permissive",
  },
};

/**
 * Whether an SPDX expression is allowed, with SPDX grouping: `AND` binds tighter than `OR`, parentheses group, an
 * `AND` needs both sides allowed and an `OR` either side. `X WITH exception` is one term, allowed only by name.
 * A malformed expression is not allowed.
 * @param {string} expr
 */
export function allowed(expr) {
  const tokens = expr.match(/\(|\)|[^\s()]+/g) ?? [];
  let i = 0;
  /** @returns {boolean} */
  const term = () => {
    const t = tokens[i++];
    if (t === "(") {
      const v = or();
      if (tokens[i++] !== ")") throw new Error("unbalanced");
      return v;
    }
    if (t === undefined || t === ")" || /^(AND|OR|WITH)$/i.test(t))
      throw new Error("operand expected");
    if (/^WITH$/i.test(tokens[i] ?? "")) {
      i++;
      const ex = tokens[i++];
      // The exception is a name: a parenthesis, an operator or the end is a malformed expression.
      if (
        ex === undefined ||
        ex === "(" ||
        ex === ")" ||
        /^(AND|OR|WITH)$/i.test(ex)
      )
        throw new Error("exception expected");
      return ALLOW.has(`${t} WITH ${ex}`);
    }
    return ALLOW.has(t);
  };
  /** @returns {boolean} */
  const and = () => {
    let v = term();
    while (/^AND$/i.test(tokens[i] ?? "")) {
      i++;
      v = term() && v;
    }
    return v;
  };
  /** @returns {boolean} */
  const or = () => {
    let v = and();
    while (/^OR$/i.test(tokens[i] ?? "")) {
      i++;
      v = and() || v;
    }
    return v;
  };
  try {
    const v = or();
    return i === tokens.length && v;
  } catch {
    return false;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href)
  main();

function main() {
  const raw = execFileSync(
    "pnpm",
    ["--recursive", "licenses", "list", "--json"],
    { encoding: "utf8" },
  );
  /** @type {Record<string, { name: string, versions: string[] }[]>} */
  const byLicence = JSON.parse(raw);
  const problems = [];
  let count = 0;
  for (const [licence, pkgs] of Object.entries(byLicence)) {
    for (const p of pkgs) {
      count++;
      if (!licence || licence === "Unknown")
        problems.push(`${p.name}@${p.versions.join(",")}: no licence`);
      else if (!allowed(licence) && EXCEPTIONS[p.name]?.licence !== licence)
        problems.push(
          `${p.name}@${p.versions.join(",")}: ${licence} is not allowed`,
        );
    }
  }
  if (count === 0)
    problems.push(
      "pnpm licenses list returned no packages: the check would pass without checking",
    );
  if (problems.length) {
    console.error(problems.join("\n"));
    process.exit(1);
  }
  console.log(`licences: ${count} packages allowed`);
}
