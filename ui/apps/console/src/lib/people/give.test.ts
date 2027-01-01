// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { api } from "#lib/api/client.ts";
import { canWord, endOf, getsText, giftLevels, giveData, reachQuery, type Target } from "./give.ts";

const TRADES: Target = { id: "table/t1", kind: "table", name: "main.market.trades" };
const NOW = Date.parse("2026-12-31T09:00:00Z");

type Held = { object: string; verb: string; expires_at?: string; source?: string };
let held: Held[] = [];
let managed: string[] = [];
let sent: { object: string; verbs: string[]; expires_at: string | null }[] = [];

beforeEach(() => {
  vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
  [held, managed, sent] = [[], ["table/t1", "schema/s1", "catalog/c1"], []];
  const ids: Record<string, object> = {
    "main.market": { id: "s1", kind: "schema", full_name: "main.market" },
    main: { id: "c1", kind: "catalog", full_name: "main" },
  };
  vi.spyOn(api, "GET").mockImplementation(((
    path: string,
    { params }: { params: { query: Record<string, string> } },
  ) => {
    if (path.endsWith("/lookup")) return Promise.resolve({ data: { items: [ids[params.query["name"] ?? ""]] } });
    const items = held
      .filter((g) => g.object === params.query["object"])
      .map((g) => ({ source: "direct", ...g, grantee: { id: params.query["grantee"] } }));
    return Promise.resolve({ data: { items } });
  }) as never);
  vi.spyOn(api, "POST").mockImplementation(((path: string, { body }: { body: (typeof sent)[number] }) => {
    if (path.endsWith(":explain")) return Promise.resolve({ data: { allowed: managed.includes(body.object) } });
    sent.push({ object: body.object, verbs: body.verbs, expires_at: body.expires_at });
    return Promise.resolve({ data: { items: [] } });
  }) as never);
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

const give = (level: "view" | "edit" | "manage", days = 0, isNew = false) =>
  giveData(new QueryClient(), "acme", { target: TRADES, level, days }, "usr_1", isNew);

it("offers what a kind can be given, and an agent only reading", () => {
  expect(giftLevels("table")).toEqual(["view", "edit", "manage"]);
  expect(giftLevels("view")).toEqual(["view", "manage"]);
  expect(giftLevels("table", true)).toEqual(["view"]);
});

it("says what a schema gives: all of it, also what comes later", () => {
  expect(getsText({ kind: "schema", name: "main.market" }, "view")).toEqual({
    text: "Read everything in main.market",
    line: "Also what is added later",
  });
  expect(getsText(TRADES, "view").text).toBe("Read main.market.trades");
});

it("says that SQL can read a table, and that a dashboard is opened", () => {
  const line = (kind: string) => getsText({ kind, name: "x" }, "view").line;
  for (const kind of ["table", "streaming_table", "view", "metric_view", "materialized_view"])
    expect(line(kind)).toBe("Query it in SQL, notebooks and dashboards");
  for (const kind of ["dashboard", "notebook", "saved_query", "file", "job", "volume"])
    expect(line(kind)).toBe("Open it, without changing it");
});

it("gives the data and opens what holds it, the outermost first, all until the same moment", async () => {
  await give("view", 7, true);
  const expires_at = "2027-01-07T09:00:00.000Z";
  expect(sent).toEqual([
    { object: "table/t1", verbs: ["READ"], expires_at },
    { object: "catalog/c1", verbs: ["USE"], expires_at },
    { object: "schema/s1", verbs: ["USE"], expires_at },
  ]);
});

it("does not open again what is open, and says what somebody else has to open", async () => {
  held = [{ object: "schema/s1", verb: "USE" }];
  managed = ["table/t1", "schema/s1"];
  const reach = await new QueryClient().fetchQuery(reachQuery(new QueryClient(), "acme", TRADES, "usr_1"));
  expect(reach.open).toEqual([]);
  expect(reach.closed.map((p) => p.name)).toEqual(["main"]);
  await give("view");
  expect(sent).toEqual([{ object: "table/t1", verbs: ["READ"], expires_at: null }]);
});

it("never shortens access that lasts longer, and extends what ends sooner", async () => {
  managed = ["table/t1"];
  held = [
    { object: "table/t1", verb: "READ" },
    { object: "table/t1", verb: "WRITE", expires_at: "2027-01-01T09:00:00Z" },
  ];
  await give("edit", 7);
  expect(sent).toEqual([{ object: "table/t1", verbs: ["WRITE"], expires_at: "2027-01-07T09:00:00.000Z" }]);
});

it("opens again for as long as the data what closes sooner", async () => {
  managed = ["table/t1", "schema/s1", "catalog/c1"];
  held = [
    { object: "schema/s1", verb: "USE", expires_at: "2027-01-01T09:00:00Z" },
    { object: "catalog/c1", verb: "USE", expires_at: "2027-03-01T09:00:00Z" },
  ];
  await give("view", 30);
  const expires_at = "2027-01-30T09:00:00.000Z";
  expect(sent).toEqual([
    { object: "table/t1", verbs: ["READ"], expires_at },
    { object: "schema/s1", verbs: ["USE"], expires_at },
  ]);
  sent.length = 0;
  await give("view");
  expect(sent.map((s) => s.object)).toEqual(["table/t1", "catalog/c1", "schema/s1"]);
});

it("has words for using alone", () => {
  expect(canWord("use")).toBe("Use");
  expect(getsText({ kind: "tag", name: "pii" }, "use").text).toBe("Use pii");
});

it("counts access through a team as not their own", async () => {
  managed = ["table/t1"];
  held = [{ object: "table/t1", verb: "READ", source: "team" }];
  await give("view");
  expect(sent).toHaveLength(1);
});

it("gives managing without an end, which the server does not take", async () => {
  managed = ["table/t1"];
  await give("manage", 30, true);
  expect(sent).toEqual([{ object: "table/t1", verbs: ["READ", "WRITE", "MANAGE"], expires_at: null }]);
  expect(endOf(0, NOW)).toBeNull();
});
