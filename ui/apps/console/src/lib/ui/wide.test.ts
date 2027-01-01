// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// `.wide` takes a column out of a list below 1280 px (`ui.css`). A cell that goes without its heading leaves every
// later cell under the wrong one, so a table written by hand marks both.
import { expect, test } from "vitest";

const files = import.meta.glob<string>("/src/**/*.svelte", { query: "?raw", import: "default", eager: true });
const wide = (table: string, tag: "th" | "td"): number =>
  [...table.matchAll(new RegExp(`<${tag}\\b[^>]*\\bclass="([^"]*)"`, "g"))].filter((m) =>
    m[1]!.split(/\s+/).includes("wide"),
  ).length;
const tables = Object.entries(files).flatMap(([file, text]) =>
  [...text.matchAll(/<table\b[\s\S]*?<\/table>/g)].map((m) => ({ file, table: m[0] })),
);

test("a column left out where the room is short loses its heading too", () => {
  expect(tables.filter((t) => wide(t.table, "td") > 0).length).toBeGreaterThan(5);
  const uneven = tables.filter((t) => wide(t.table, "th") !== wide(t.table, "td")).map((t) => t.file);
  expect(uneven).toEqual([]);
});
