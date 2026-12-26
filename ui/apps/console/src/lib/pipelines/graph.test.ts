// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { catalogPath, graphOf, membersOf, nameParts } from "./graph.ts";
import type { PipelinePlan, PlannedDataset } from "./model.ts";

const dataset = (name: string, reads: string[] = [], over: Partial<PlannedDataset> = {}): PlannedDataset => ({
  name,
  kind: "materialized_view",
  change: "unchanged",
  reasons: [],
  warnings: [],
  reads,
  user_code: false,
  decisions: [],
  full_refresh_may_lose_data: false,
  ...over,
});
const plan = (...datasets: PlannedDataset[]): PipelinePlan => ({ version: 8, fingerprint: "f1", datasets });

describe("the parts of a name", () => {
  it("splits at the dots outside backquotes", () => {
    expect(nameParts("main.sales.orders")).toEqual(["main", "sales", "orders"]);
    expect(nameParts("main.`a.b`.`c``d`")).toEqual(["main", "a.b", "c`d"]);
    expect(nameParts("orders")).toEqual(["orders"]);
    expect(nameParts("")).toEqual([""]);
  });
});

describe("what reads what", () => {
  it("links the datasets and adds the tables from outside at the end", () => {
    const members = membersOf(
      plan(dataset("main.s.by_day", ["main.s.raw", "main.ref.days"]), dataset("main.s.raw", ["main.in.orders"])),
    );
    expect(members.map(({ name, title, reads, readBy }) => ({ name, title, reads, readBy }))).toEqual([
      { name: "main.s.by_day", title: "by_day", reads: ["main.s.raw", "main.ref.days"], readBy: [] },
      { name: "main.s.raw", title: "raw", reads: ["main.in.orders"], readBy: ["main.s.by_day"] },
      { name: "main.ref.days", title: "days", reads: [], readBy: ["main.s.by_day"] },
      { name: "main.in.orders", title: "orders", reads: [], readBy: ["main.s.raw"] },
    ]);
    expect(members.map((x) => x.dataset !== undefined)).toEqual([true, true, false, false]);
  });

  it("takes two spellings of a name as one, and leaves out a dataset that reads itself", () => {
    const members = membersOf(plan(dataset("main.s.a", ["Main.S.`A`", "main.s.t", "main.s.T"])));
    expect(members.map((x) => x.name)).toEqual(["main.s.a", "main.s.t"]);
    expect(members[0]?.reads).toEqual(["main.s.t"]);
    expect(members[1]?.readBy).toEqual(["main.s.a"]);
  });

  it("gives the whole name where two end the same", () => {
    const members = membersOf(plan(dataset("main.gold.orders", ["main.raw.orders", "main.raw.days"])));
    expect(members.map((x) => x.title)).toEqual(["main.gold.orders", "main.raw.orders", "days"]);
  });

  it("draws a line from what is read to its reader", () => {
    const { nodes, edges } = graphOf(membersOf(plan(dataset("a.b.c", ["a.b.d"]))), (x) => (x.dataset ? "in" : "out"));
    expect(nodes).toEqual([
      { id: "a.b.c", title: "c", under: "in" },
      { id: "a.b.d", title: "d", under: "out" },
    ]);
    expect(edges).toEqual([{ from: "a.b.d", to: "a.b.c" }]);
  });
});

describe("the catalog address", () => {
  const path = (name: string, over?: Partial<PlannedDataset>) =>
    catalogPath({ name, title: name, reads: [], readBy: [], dataset: over && dataset(name, [], over) });

  it("is there for a table that exists", () => {
    expect(path("main.sales.`a/b`")).toBe("main/sales/a%2Fb");
    expect(path("main.sales.orders", {})).toBe("main/sales/orders");
    expect(path("main.sales.orders", { change: "removed", kind: "streaming_table" })).toBe("main/sales/orders");
  });

  it("is not there for what no catalog holds", () => {
    expect(path("main.sales.orders", { change: "added" })).toBeUndefined();
    expect(path("main.sales.orders", { kind: "sink" })).toBeUndefined();
    expect(path("orders", { kind: "temporary_view" })).toBeUndefined();
    expect(path("sales.orders")).toBeUndefined();
  });
});
