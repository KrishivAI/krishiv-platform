// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { QueryClient } from "@tanstack/svelte-query";
import { afterEach, expect, it, vi } from "vitest";
import { api, workspaceIds } from "./api/client";
import { workspaceIdQuery, workspacesQuery } from "./session";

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
