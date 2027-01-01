// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { foundItems } from "./namesearch.ts";

describe("found names", () => {
  it("lead to their pages, with the kind in words and the ids of the loaded rows", () => {
    const items = foundItems(
      "acme",
      [
        { id: "c1", kind: "catalog", full_name: "main" },
        { id: "c2", kind: "catalog", full_name: "crm" },
        { id: "s1", kind: "schema", full_name: "main.sales" },
        { id: "t1", kind: "table", full_name: "main.sales.`odd.name`" },
      ],
      ["crm"],
    );
    expect(items.map((i) => [i.id, i.kind, i.path])).toEqual([
      ["catalog:c1", "Catalog", "/w/acme/catalog/main"],
      ["catalog:c2", "External database", "/w/acme/catalog/__database/crm"],
      ["schema:s1", "Schema", "/w/acme/catalog/main/sales"],
      ["object:t1", "Table", "/w/acme/catalog/main/sales/odd.name"],
    ]);
  });
});
