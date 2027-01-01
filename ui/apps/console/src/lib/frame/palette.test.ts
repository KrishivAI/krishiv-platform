// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { describe, expect, it } from "vitest";
import { catalogKeys } from "#lib/catalog/keys.ts";
import { frameKeys } from "#lib/frame-query.ts";
import type { QueryRecord } from "#lib/queries/model.ts";
import {
  entriesFor,
  type Found,
  type Item,
  loadedItems,
  noteFor,
  OBJECTS_SHOWN,
  RECENT_SHOWN,
  recentItems,
} from "./palette.ts";

const record = (id: string, statement_text: string | null, submitted_at: string) =>
  ({ id: `cmp/s/${id}`, query_id: id, statement_text, submitted_at }) as QueryRecord;
const pages = (...items: unknown[]) => ({ pages: [{ items }], pageParams: [undefined] });
const item = (label: string): Item => ({ id: label, label, kind: "Table", path: `/${label}` });
const none = () => undefined;

describe("recent queries", () => {
  it("are newest first, a text once, none without a text, and lead to the query's page", () => {
    const items = recentItems("acme", [
      record("q1", "SELECT 1", "2026-12-01T10:00:00Z"),
      record("q2", "\n  -- late devices\nSELECT 2", "2026-12-01T12:00:00Z"),
      record("q3", "SELECT 1", "2026-12-01T11:00:00Z"),
      record("q4", null, "2026-12-01T13:00:00Z"),
    ]);
    expect(items.map((i) => [i.label, i.path])).toEqual([
      ["-- late devices", "/w/acme/queries/q2"],
      ["SELECT 1", "/w/acme/queries/q3"],
    ]);
  });
  it("are a few", () => {
    const many = Array.from({ length: 12 }, (_, i) => record(`q${i}`, `SELECT ${i}`, "2026-12-01T10:00:00Z"));
    expect(recentItems("acme", many)).toHaveLength(RECENT_SHOWN);
  });
});

describe("loaded objects", () => {
  const client = new QueryClient();
  const set = (key: readonly unknown[], data: unknown) => client.setQueryData(key, data);
  set(
    catalogKeys.catalogs("acme"),
    pages({ id: "c1", name: "main", kind: "managed" }, { id: "c2", name: "crm", kind: "foreign" }),
  );
  set(
    catalogKeys.schemas("acme", "c1"),
    pages({ id: "s1", catalog_id: "c1", name: "sales" }, { id: "s9", catalog_id: "gone", name: "lost" }),
  );
  set(
    catalogKeys.objects("acme", "s1"),
    pages(
      { id: "o1", kind: "table", name: "a/b.c", full_name: "main.sales.`a/b.c`" },
      { id: "o2", kind: "hologram", name: "h", full_name: "main.sales.h" },
    ),
  );
  set(catalogKeys.foreign("acme", "c2"), pages({ id: "public", name: "public" }));
  set(catalogKeys.foreign("acme", "c2", "public"), pages({ id: "leads", name: "leads" }));
  set(catalogKeys.foreign("acme", "c2", "public", "leads"), { name: "leads", columns: [] });
  set(["w", "acme", "dashboard", "list", { mine: true }], pages({ id: "d1", name: "ops", title: "Operations" }));
  set(["w", "acme", "dashboard", "list", { mine: false }], pages({ id: "d1", name: "ops", title: "Operations" }));
  set(["w", "acme", "alert", "list", { mine: true }], pages({ id: "a1", name: "late", document: {} }));
  set(frameKeys.computes("acme"), { items: [{ id: "k1", name: "etl m" }] });
  set(frameKeys.usableComputes("acme"), { items: [{ id: "k1", name: "etl m" }] });
  set(frameKeys.computes("other"), { items: [{ id: "k2", name: "not this workspace's" }] });

  it("are what the cache of this workspace holds, each once, with the address of its page", () => {
    expect(loadedItems(client, "acme").map((i) => [i.label, i.kind, i.path])).toEqual([
      ["main", "Catalog", "/w/acme/catalog/main"],
      ["crm", "External database", "/w/acme/catalog/__database/crm"],
      ["main.sales", "Schema", "/w/acme/catalog/main/sales"],
      ["main.sales.`a/b.c`", "Table", "/w/acme/catalog/main/sales/a%2Fb.c"],
      ["main.sales.h", "hologram", "/w/acme/catalog/main/sales/h"],
      ["crm.public", "Schema", "/w/acme/catalog/__database/crm/public"],
      ["crm.public.leads", "Table", "/w/acme/catalog/__database/crm/public/leads"],
      ["Operations", "Dashboard", "/w/acme/dashboards/d1"],
      ["late", "Alert", "/w/acme/alerts/a1"],
      ["etl m", "Compute", "/w/acme/computes/etl%20m"],
    ]);
  });
  it("are none in an empty cache, and a list still loading is passed over", () => {
    expect(loadedItems(new QueryClient(), "acme")).toEqual([]);
    expect(loadedItems({ getQueriesData: ({ queryKey }) => [[queryKey, undefined]] }, "acme")).toEqual([]);
  });
});

describe("the rows for what is typed", () => {
  const commands = [
    { id: "go:sql", label: "Go to SQL", run: none },
    { id: "theme:dark", label: "Theme: Dark", run: none },
  ];
  const from = { commands, recent: [item("SELECT 1")], objects: [item("main.sales.orders")] };
  const shown = (typed: string, f: Parameters<typeof entriesFor>[1] = from) =>
    entriesFor(typed, f, none).map((e) => [e.group, e.label]);

  it("nothing typed: recent, pages and commands, no objects", () => {
    expect(shown(" ")).toEqual([
      ["recent", "SELECT 1"],
      ["pages", "Go to SQL"],
      ["commands", "Theme: Dark"],
    ]);
  });
  it("typed: every group is filtered, whatever the case", () => {
    expect(shown("ORD")).toEqual([["objects", "main.sales.orders"]]);
    expect(shown("zzz")).toEqual([]);
  });
  it("puts names whose last part starts with it first, and stops at the cap", () => {
    const names = ["main.orders.x", "orders", "main.sales.orders", "orders_db.a", "main.late_orders"];
    expect(shown("orders", { ...from, objects: names.map(item) }).map(([, l]) => l)).toEqual([
      "main.sales.orders",
      "orders",
      "orders_db.a",
      "main.late_orders",
      "main.orders.x",
    ]);
    const many = Array.from({ length: OBJECTS_SHOWN + 5 }, (_, i) => item(`t${i}`));
    expect(shown("t", { ...from, commands: [], recent: [], objects: many })).toHaveLength(OBJECTS_SHOWN);
  });
  const answer = (q: string, labels: string[], rest: Partial<Found> = {}): Found => ({
    q,
    items: labels.map(item),
    more: false,
    state: "done",
    ...rest,
  });
  it("shows the server's names for this very text as they are, beside what is loaded, each once", () => {
    const found = answer("sales.ord", ["main.sales_eu.orders", "main.sales.orders"]);
    const labels = shown("sales.ord", { ...from, found }).map(([, l]) => l);
    expect(labels.sort()).toEqual(["main.sales.orders", "main.sales_eu.orders"]);
  });
  it("narrows the names of an earlier text until the next answer", () => {
    const found = answer("ord", ["a.b.orders", "a.b.ordinal"]);
    expect(shown("order", { ...from, objects: [], found })).toEqual([["objects", "a.b.orders"]]);
    expect(noteFor("order", { ...from, found })).toBe("Searching…");
  });
  it("says that more match or that the search failed, and nothing otherwise", () => {
    expect(noteFor("ord", { ...from, found: answer("ord", ["a.orders"]) })).toBeUndefined();
    expect(noteFor("ord", { ...from, found: answer("ord", ["a.orders"], { more: true }) })).toMatch(/^More names/);
    expect(noteFor("ord", { ...from, found: answer("ord", [], { state: "failed" }) })).toMatch(/could not/);
    expect(noteFor(" ", { ...from, found: answer("ord", [], { more: true }) })).toBeUndefined();
  });
  it("running an item opens its path", () => {
    const opened: string[] = [];
    entriesFor("orders", from, (p) => opened.push(p))[0]?.run();
    expect(opened).toEqual(["/main.sales.orders"]);
  });
});
