// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, test } from "vitest";
import { exampleFiles } from "./parts.js";

test("a file of src/parts is an example, on either kind of path and with a query", () => {
  const found = [
    "/w/ui/apps/console/src/parts/icons/+page.svelte",
    "C:\\w\\console\\src\\parts\\+layout.ts",
    "/w/ui/apps/console/src/parts/icons/+page.svelte?svelte&type=style&lang.css",
  ];
  expect(exampleFiles(found)).toEqual(found);
});

test("other files are not", () => {
  expect(
    exampleFiles([
      "/w/ui/apps/console/src/routes/+layout.svelte",
      "/w/ui/apps/console/src/lib/ui/parts.ts",
      "/w/ui/node_modules/some/parts/index.js",
      "\0virtual:parts",
    ]),
  ).toEqual([]);
});
