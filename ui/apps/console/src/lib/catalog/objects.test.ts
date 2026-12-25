// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { addressName, addressOf, addressParts } from "./address.ts";
import {
  daysLeft,
  groupDropped,
  nameParts,
  purgeRefusal,
  undropRefusal,
  type DroppedObject,
  detailRows,
  droppedFilters,
  droppedSearch,
  withinName,
} from "./objects.ts";

const row = (id: string, name: string, dropped_at: string, within?: string): DroppedObject => ({
  id,
  kind: within ? "table" : "schema",
  name,
  dropped_at,
  purge_after: "2026-12-18T10:00:00Z",
  parent_id: within ?? null,
  parent_dropped: within !== undefined,
  within: within ?? null,
  children: 0,
  grants: 0,
  name_taken: false,
  purge_rows: 1,
  purge_bytes: 0,
});

describe("catalog addresses", () => {
  it("turns the segments after /catalog/ into a dotted name, quoting what SQL would", () => {
    expect(addressName(["samples", "tpch", "orders"])).toBe("samples.tpch.orders");
    expect(addressName(["acme", "sales q4"])).toBe("acme.`sales q4`");
    expect(addressName(["a`b"])).toBe("`a``b`");
  });
  it("has no name for the root, a console page, an empty part or more than three parts", () => {
    expect(addressName([])).toBeUndefined();
    expect(addressName(["__new-table"])).toBeUndefined();
    expect(addressName(["__deleted"])).toBeUndefined();
    expect(addressName(["a", ""])).toBeUndefined();
    expect(addressName(["a", "b", "c", "d"])).toBeUndefined();
  });
  it("encodes each part on its own, so a dot or slash in a name stays one segment", () => {
    expect(addressOf("acme", "a.b", "c/d")).toBe("/w/acme/catalog/a.b/c%2Fd");
  });
  it("reads the parts back from the address, a slash in a name and a workspace named catalog included", () => {
    for (const ws of ["acme", "catalog"])
      expect(addressParts(addressOf(ws, "main", "a.b", "c/d%"))).toEqual(["main", "a.b", "c/d%"]);
    expect(addressName(addressParts("/w/acme/catalog/main/%E0%A4%A"))).toBeUndefined();
    expect(addressParts("/w/acme/files/main/files/a%2Fb", "files")).toEqual(["main", "files", "a/b"]);
    for (const at of ["/w/acme/files", "/w/acme/files/", "/w/acme/catalog/main"]) {
      expect(addressName(addressParts(at, "files"))).toBeUndefined();
    }
  });
  it("splits a dotted name back into parts, a quoted part keeping its dots and backquotes", () => {
    expect(nameParts("main.sales.orders")).toEqual(["main", "sales", "orders"]);
    expect(nameParts("acme.`sales.q4`.`a``b`")).toEqual(["acme", "sales.q4", "a`b"]);
    for (const parts of [["samples", "tpch", "orders"], ["acme", "sales q4"], ["a`b"], ["x.y", "new-table"]]) {
      expect(nameParts(addressName(parts) ?? "")).toEqual(parts);
    }
  });
  it("keeps catalogs named like the console's old page names (no reserved names)", () => {
    expect(addressName(["deleted"])).toBe("deleted");
    expect(addressName(["new-table"])).toBe("`new-table`");
  });
});

describe("Recently deleted", () => {
  it("puts what a schema drop took under the schema, newest drop first", () => {
    const groups = groupDropped([
      row("tbl_1", "main.sales.orders", "2026-12-11T09:00:00Z", "sch_1"),
      row("sch_2", "main.old", "2026-12-10T09:00:00Z"),
      row("sch_1", "main.sales", "2026-12-11T09:00:00Z"),
      row("tbl_9", "main.gone.t", "2026-12-11T08:00:00Z", "sch_purged"),
    ]);
    expect(groups.map((g) => g.item.id)).toEqual(["sch_1", "tbl_9", "sch_2"]);
    expect(groups[0]?.children.map((c) => c.id)).toEqual(["tbl_1"]);
  });
  it("counts whole days to the purge and never below zero", () => {
    const now = Date.parse("2026-12-11T10:00:00Z");
    expect(daysLeft("2026-12-18T10:00:00Z", now)).toBe(7);
    expect(daysLeft("2026-12-11T20:00:00Z", now)).toBe(0);
    expect(daysLeft("2026-12-01T00:00:00Z", now)).toBe(0);
    expect(daysLeft("soon", now)).toBe(0);
  });
  it("tells a taken name from a parent still in the trash, both 409", () => {
    expect(undropRefusal({ status: 409, code: "conflict" })).toBe("name_taken");
    expect(undropRefusal({ status: 409, code: "not_ready" })).toBe("parent_dropped");
    expect(undropRefusal({ status: 404, code: "not_found" })).toBe("gone");
    expect(undropRefusal({ status: 403, code: "permission_denied" })).toBe("forbidden");
    expect(undropRefusal({ status: 403, code: "quota_exceeded" })).toBe("other");
    expect(undropRefusal({ status: 500, code: "internal" })).toBe("other");
  });
  it("tells a purge past the safety stop from another 409 by its class", () => {
    expect(purgeRefusal({ status: 409, errorClass: "KRISHIV_PURGE_TOO_LARGE" })).toBe("too_large");
    expect(purgeRefusal({ status: 409, errorClass: "conflict" })).toBe("other");
    expect(purgeRefusal({ status: 404, errorClass: "not_found" })).toBe("gone");
    expect(purgeRefusal({ status: 403, errorClass: "permission_denied" })).toBe("forbidden");
    expect(purgeRefusal({ status: 500, errorClass: "internal" })).toBe("other");
  });
});

describe("detailRows", () => {
  const bytes = (n: number) => `${n} B`;
  it("puts the known fields first in their order, then the rest by name, and drops nulls", () => {
    const rows = detailRows({ zeta: 1, location: "s3://b/t", format: "iceberg", owner_note: null, alpha: "x" }, bytes);
    expect(rows.map((r) => r.key)).toEqual(["format", "location", "alpha", "zeta"]);
  });
  it("writes byte counts through the formatter, nested values as JSON and booleans as text", () => {
    const rows = detailRows({ size_bytes: 10, managed: false, properties: { a: 1 } }, bytes);
    expect(rows).toEqual([
      { key: "managed", value: "false" },
      { key: "size_bytes", value: "10 B" },
      { key: "properties", value: '{"a":1}' },
    ]);
  });
});

describe("Recently deleted filters", () => {
  it("reads kind and within from the address, ignoring an unknown kind and a name without within", () => {
    expect(droppedFilters(new URLSearchParams("kind=table&within=sch_1&name=main.sales"))).toEqual({
      kind: "table",
      within: "sch_1",
      name: "main.sales",
    });
    expect(droppedFilters(new URLSearchParams("kind=tables&name=main.sales"))).toEqual({});
    expect(droppedFilters(new URLSearchParams("within=%20"))).toEqual({});
  });
  it("reads parent (a live folder's own rows) beside within, the name kept for either", () => {
    expect(droppedFilters(new URLSearchParams("parent=sch_1&name=main.sales"))).toEqual({
      parent: "sch_1",
      name: "main.sales",
    });
    expect(droppedFilters(new URLSearchParams("parent=%20&name=main"))).toEqual({});
  });
  it("writes them back in a fixed order, nothing for no filter", () => {
    expect(droppedSearch({})).toBe("");
    expect(droppedSearch({ kind: "view" })).toBe("?kind=view");
    expect(droppedSearch({ within: "sch_1", name: "main.`a b`" })).toBe("?within=sch_1&name=main.%60a+b%60");
    expect(droppedSearch({ name: "main" })).toBe("");
    const all = { kind: "volume", within: "cat_1", name: "main" } as const;
    expect(droppedFilters(new URLSearchParams(droppedSearch(all)))).toEqual(all);
    expect(droppedSearch({ parent: "sch_1", name: "main.sales" })).toBe("?parent=sch_1&name=main.sales");
    const mine = { kind: "table", parent: "sch_1", name: "main.sales" } as const;
    expect(droppedFilters(new URLSearchParams(droppedSearch(mine)))).toEqual(mine);
  });
  it("names the folder only when every row listed is under it", () => {
    const rows = [{ name: "main.sales.orders" }, { name: "main.sales.items" }];
    expect(withinName("main.sales", rows)).toBe("main.sales");
    expect(withinName("main.sal", rows)).toBeUndefined();
    expect(withinName("main.sales", [...rows, { name: "prod.x.y" }])).toBeUndefined();
    expect(withinName("main", [])).toBe("main");
    expect(withinName(undefined, rows)).toBeUndefined();
  });
});
