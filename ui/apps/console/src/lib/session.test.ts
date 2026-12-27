// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { afterEach, expect, it, vi } from "vitest";
import { api, workspaceIds } from "./api/client";
import { capabilitiesOf, workspaceIdQuery, workspacesQuery } from "./session";

const X = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const Y = "ws_01jde6x3rgf8xsrbaebxn7q37c";

afterEach(() => {
  vi.restoreAllMocks();
  workspaceIds.forget();
});

it("reading the workspaces looks a held name up again: it may be another workspace's by now", async () => {
  let items = [{ id: X, name: "acme" }];
  vi.spyOn(api, "GET").mockImplementation((async () => ({ data: { items }, response: new Response() })) as never);
  const client = new QueryClient();
  expect(await client.fetchQuery(workspaceIdQuery("acme"))).toBe(X);
  // Elsewhere: X is renamed, and Y takes the name.
  items = [
    { id: X, name: "acme-old" },
    { id: Y, name: "acme" },
  ];
  expect(await workspaceIds.idOf("acme")).toBe(X);
  await client.fetchQuery(workspacesQuery());
  expect(await workspaceIds.idOf("acme")).toBe(Y);
  expect(await client.fetchQuery(workspaceIdQuery("acme"))).toBe(Y);
});

it("the capability report gives the menu its pages and the New menu the kinds with CREATE", () => {
  const closed = [{ page: "jobs", reason: "phase" }];
  const verbs = { compute: ["CREATE"], table: ["MANAGE"] };
  expect(capabilitiesOf({ verbs, pages: ["home", "sql"], closed })).toEqual({
    menu: ["home", "sql"],
    create: ["query", "compute"],
    refused: ["table"],
  });
});

it("whoever may open the catalog may start to load a table, unless the report names tables itself", () => {
  const pages = ["home", "catalog"];
  expect(capabilitiesOf({ verbs: {}, pages, closed: [] }).create).toEqual(["table"]);
  expect(capabilitiesOf({ verbs: { table: ["CREATE"] }, pages, closed: [] }).create).toEqual(["table"]);
  expect(capabilitiesOf({ verbs: { table: [] }, pages, closed: [] }).create).toEqual([]);
});

it("without the SQL page there is no new query, and the monitored computes are passed on", () => {
  expect(capabilitiesOf({ verbs: {}, pages: ["home"], closed: [], monitor: ["etl-m"] })).toEqual({
    menu: ["home"],
    create: [],
    refused: [],
    monitor: ["etl-m"],
  });
});
