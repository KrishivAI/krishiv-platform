// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A part of a page whose code is loaded when it is opened says so when that code does not load: every
// `{#await import(...)}` or `{#await loader()}` over a dynamic import has a `{:catch}`, or goes through Lazy.svelte.
import { expect, test } from "vitest";

const sources = import.meta.glob<string>("/src/**/*.svelte", { query: "?raw", import: "default", eager: true });

/** The `{#await}` blocks over an import that show nothing when it fails. */
function silent(source: string): string[] {
  const loaders = [...source.matchAll(/(?:const|let) (\w+)\b[^=\n]*= (?:async )?\(\)[^=\n]*=>\s*import\(/g)].map(
    (m) => m[1],
  );
  const found: string[] = [];
  const open: { head: string; caught: boolean }[] = [];
  for (const m of source.matchAll(/\{#await (?=([^\n]*))|\{:catch\b|\{\/await\}/g)) {
    if (m[1] !== undefined) open.push({ head: m[1], caught: false });
    else if (m[0] === "{/await}") {
      const block = open.pop();
      if (
        block &&
        !block.caught &&
        (/\bimport\(/.test(block.head) || loaders.some((l) => new RegExp(`\\b${l}\\b`).test(block.head)))
      )
        found.push(block.head);
    } else {
      const block = open.at(-1);
      if (block) block.caught = true;
    }
  }
  return found;
}

test("the check finds a block with no error branch, and only that", () => {
  expect(silent('{#await import("./A.svelte") then { default: A }}<A />{/await}')).toHaveLength(1);
  expect(
    silent('const a = () => import("./A.svelte");\n{#await a()}\n<Loading />\n{:then A}<A />{/await}'),
  ).toHaveLength(1);
  expect(
    silent('let a: Load = () => import("./A.svelte");\n{#await loadPart(a)}\n{:then A}<A />{/await}'),
  ).toHaveLength(1);
  expect(silent('{#await import("./A.svelte")}\n{:then A}<A />\n{:catch e}<E {e} />{/await}')).toEqual([]);
  expect(silent("{#await saved}\n{:then}ok{/await}")).toEqual([]);
});

test("every part loaded when it is opened says when it does not load", () => {
  expect(Object.keys(sources).length).toBeGreaterThan(50);
  const bad = Object.entries(sources).flatMap(([file, source]) =>
    silent(source).map((head) => `${file}: ${/"([^"]+)"/.exec(head)?.[1] ?? head}`),
  );
  expect(bad).toEqual([]);
});
