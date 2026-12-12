// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA5.1: the route check refuses every server-side file kind and passes a page and a universal load.
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { forbiddenRouteFiles } from "../../../scripts/check-routes.js";

describe("route check", () => {
  it("refuses server files, endpoints and remote functions", () => {
    const dir = mkdtempSync(join(tmpdir(), "routes-"));
    mkdirSync(join(dir, "w", "[ws]"), { recursive: true });
    for (const f of [
      "+page.svelte",
      "+layout.ts",
      "w/[ws]/+page.server.ts",
      "w/+layout.server.js",
      "w/[ws]/+server.ts",
      "w/data.remote.ts",
    ])
      writeFileSync(join(dir, f), "");
    expect(forbiddenRouteFiles(dir).sort()).toEqual([
      "w/+layout.server.js",
      "w/[ws]/+page.server.ts",
      "w/[ws]/+server.ts",
      "w/data.remote.ts",
    ]);
  });
});
