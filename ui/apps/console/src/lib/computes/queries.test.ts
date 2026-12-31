// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, expect, it, vi } from "vitest";
import { api, workspaceIds } from "#lib/api/client.ts";
import { usableComputesQuery } from "./queries";
import { addressOf, usableComputesNow } from "./at-save";
import { savingIn, savingTo } from "./saving";

const X = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const Y = "ws_01jde6x3rgf8xsrbaebxn7q37b";

afterEach(() => {
  vi.restoreAllMocks();
  workspaceIds.forget();
});

it("a save reads the computes by the workspace's id, and an older read does not come back after it", async () => {
  vi.spyOn(workspaceIds, "idOf").mockResolvedValue(X);
  const asked: { ws: string; answer: (name: string) => void }[] = [];
  vi.spyOn(api, "GET").mockImplementation(
    ((_: string, { params }: { params: { path: { ws: string } } }) =>
      new Promise((done) =>
        asked.push({
          ws: params.path.ws,
          answer: (name) =>
            done({ data: { items: [{ name, kind: "shared", privileges: ["USE"] }] }, response: new Response() }),
        }),
      )) as never,
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const query = usableComputesQuery("acme");
  const stop = new QueryObserver(client, query).subscribe(() => undefined);
  const shown = () => client.getQueryData<{ items: { name: string }[] }>(query.queryKey)?.items.map((c) => c.name);
  await vi.waitFor(() => expect(asked).toHaveLength(1));

  const now = usableComputesNow(client, "acme", X);
  await vi.waitFor(() => expect(asked).toHaveLength(2));
  asked[1]?.answer("bi");
  expect(await now).toMatchObject([{ name: "bi" }]);
  expect(asked[1]?.ws).toBe(X);

  // The page's own list is read again, and the answer of its first read is not taken.
  await vi.waitFor(() => expect(asked).toHaveLength(3));
  asked[0]?.answer("gone");
  await new Promise((done) => setTimeout(done, 10));
  expect(shown()).toBeUndefined();
  asked[2]?.answer("bi");
  await vi.waitFor(() => expect(shown()).toEqual(["bi"]));
  stop();
});

it("the address after a save has the name only while it is this workspace's", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockResolvedValue(X);
  expect(await addressOf("acme", X)).toBe("acme");
  idOf.mockResolvedValue("ws_other");
  expect(await addressOf("acme", X)).toBe(X);
  idOf.mockRejectedValue(new Error("offline"));
  expect(await addressOf("acme", X)).toBe(X);
});

it("a save to a name that no workspace has fails", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockResolvedValue("acme");
  await expect(savingIn("acme")).rejects.toMatchObject({ status: 404 });
  idOf.mockResolvedValue(X);
  expect(await savingIn("acme")).toBe(X);
});

it("a draft keeps the workspace it was begun in, and looks it up again only after a failure", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockRejectedValueOnce(new Error("offline")).mockResolvedValue(X);
  const idIn = savingTo();
  await expect(idIn("acme")).rejects.toThrow("offline");
  expect(await idIn("acme")).toBe(X);
  idOf.mockResolvedValue(Y);
  expect(await idIn("acme")).toBe(X);
  expect(await idIn("beta")).toBe(Y);
  expect(await savingTo()("acme")).toBe(Y);
});

it("the address after a save is not taken from the names held before it", async () => {
  let id = X;
  vi.spyOn(api, "GET").mockImplementation((() =>
    Promise.resolve({ data: { items: [{ id, name: "acme" }] }, response: new Response() })) as never);
  expect(await savingIn("acme")).toBe(X);
  id = Y;
  expect(await addressOf("acme", X)).toBe(X);
  expect(await addressOf("acme", Y)).toBe("acme");
});

it("a draft is offered the computes of its own workspace, also when another one has the name by now", async () => {
  const idOf = vi.spyOn(workspaceIds, "idOf").mockResolvedValue(X);
  const get = vi.spyOn(api, "GET").mockResolvedValue({ data: { items: [] }, response: new Response() } as never);
  const client = new QueryClient();
  const idIn = savingTo();
  await client.fetchQuery(usableComputesQuery("acme", idIn));
  idOf.mockResolvedValue(Y);
  await client.fetchQuery(usableComputesQuery("acme", idIn));
  await client.fetchQuery(usableComputesQuery("acme", savingTo()));
  const calls = get.mock.calls as unknown as [string, { params: { path: { ws: string } } }][];
  expect(calls.map(([, o]) => o.params.path.ws)).toEqual([X, X, Y]);
});
