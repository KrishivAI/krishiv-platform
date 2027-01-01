// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { makeClient } from "./client";
import { type Named, WorkspaceIds } from "./workspace-ids";

const ACME = { id: "ws_01jde6x3rgf8xsrbaebxn7q37a", name: "acme" };
const BETA = { id: "ws_01jde6x3rgf8xsrbaebxn7q37c", name: "beta" };

/** Ids over `lists`, one per read (the last again and again), and the clock. */
function over(...lists: Named[][]) {
  let at = 0;
  const read = vi.fn(async () => (lists.length > 1 ? (lists.shift() ?? []) : (lists[0] ?? [])));
  return { read, ids: new WorkspaceIds(read, () => at), later: (ms: number) => (at += ms) };
}

describe("a workspace's id", () => {
  it("is read once for all names, however many ask at once", async () => {
    const { ids, read } = over([ACME, BETA]);
    expect(await Promise.all([ids.idOf("acme"), ids.idOf("beta"), ids.idOf("acme")])).toEqual([
      ACME.id,
      BETA.id,
      ACME.id,
    ]);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("passes as it is, with no read; a name that only starts like one is looked up", async () => {
    const { ids, read } = over([{ id: BETA.id, name: "ws_team" }]);
    expect(await ids.idOf(ACME.id)).toBe(ACME.id);
    expect(read).not.toHaveBeenCalled();
    expect(await ids.idOf("ws_team")).toBe(BETA.id);
  });

  it("keeps each workspace a name has stood for, also when a list asked for earlier comes last", async () => {
    const lists: ((w: Named[]) => void)[] = [];
    const ids = new WorkspaceIds(() => new Promise((answer) => lists.push(answer)));
    expect([ids.stoodFor("acme", ACME.id), ids.stoodFor(ACME.id, ACME.id)]).toEqual([false, true]);
    const old = ids.idOf("acme");
    ids.forget();
    const now = ids.idOf("acme");
    lists[1]?.([{ ...BETA, name: "acme" }]);
    expect(await now).toBe(BETA.id);
    lists[0]?.([ACME]);
    expect(await old).toBe(ACME.id);
    expect([ids.stoodFor("acme", ACME.id), ids.stoodFor("acme", BETA.id)]).toEqual([true, true]);
    expect([ids.stoodFor("beta", BETA.id), ids.stoodFor(BETA.id, ACME.id)]).toEqual([false, false]);
  });

  it("is read again for a name the held list does not have, once for those that miss together", async () => {
    const { ids, read } = over([ACME], [ACME, BETA]);
    await ids.idOf("acme");
    expect(await Promise.all([ids.idOf("beta"), ids.idOf("beta")])).toEqual([BETA.id, BETA.id]);
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("is the name itself when no list has it: the server answers its 404", async () => {
    const { ids, read } = over([ACME]);
    expect(await ids.idOf("gamma")).toBe("gamma");
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("does not keep a failed read", async () => {
    const read = vi.fn<() => Promise<Named[]>>().mockRejectedValueOnce(new Error("down")).mockResolvedValue([ACME]);
    const ids = new WorkspaceIds(read);
    await expect(ids.idOf("acme")).rejects.toThrow("down");
    expect(await ids.idOf("acme")).toBe(ACME.id);
  });

  it("is read again after a 404 only when the list is old", async () => {
    const { ids, read, later } = over([ACME], [{ ...BETA, name: "acme" }]);
    await ids.idOf("acme");
    ids.notFound();
    expect(await ids.idOf("acme")).toBe(ACME.id);
    later(30_000);
    ids.notFound();
    expect(await ids.idOf("acme")).toBe(BETA.id);
    expect(read).toHaveBeenCalledTimes(2);
  });
});

describe("a path", () => {
  it.each([
    ["/api/v1/w/acme/computes", `/api/v1/w/${ACME.id}/computes`],
    ["/api/v1/w/acme/events?topics=a%2Cb", `/api/v1/w/${ACME.id}/events?topics=a%2Cb`],
    ["/api/v1/org/workspaces/acme", `/api/v1/org/workspaces/${ACME.id}`],
    ["/api/v1/org/workspaces/acme:restore", `/api/v1/org/workspaces/${ACME.id}:restore`],
    ["/api/v1/org/workspaces", "/api/v1/org/workspaces"],
    ["/api/v1/me", "/api/v1/me"],
    ["/api/v1/w/no%2Fsuch/x", "/api/v1/w/no%2Fsuch/x"],
  ])("%s", async (path, expected) => {
    expect(await over([ACME]).ids.inPath(path)).toBe(expected);
  });
});

/** A server that takes ids only, as the real one does, with one workspace a page. */
function server(seen: { method: string; path: string; body: string; key: string | null }[]) {
  return async (input: RequestInfo | URL) => {
    const request = input as Request;
    const url = new URL(request.url);
    seen.push({
      method: request.method,
      path: url.pathname,
      body: await request.text(),
      key: request.headers.get("Idempotency-Key"),
    });
    if (url.pathname === "/api/v1/org/workspaces")
      return Response.json(
        url.searchParams.get("page_token") === "2" ? { items: [BETA] } : { items: [ACME], next_page_token: "2" },
      );
    const found = [ACME.id, BETA.id].some((id) => url.pathname.split("/").includes(id));
    return found
      ? Response.json({ items: [] })
      : Response.json({ error: { code: "not_found", message: "" } }, { status: 404 });
  };
}

describe("the client", () => {
  it("asks for a named workspace by id, from any page of the list, and keeps the body and the headers", async () => {
    const seen: Parameters<typeof server>[0] = [];
    const client = makeClient({ baseUrl: "http://console.test", fetch: server(seen) });
    const params = { path: { ws: "beta" } };
    await client.POST("/api/v1/w/{ws}/members", { params, body: { principal: "usr_1" } });
    expect(seen.map((s) => s.path)).toEqual([
      "/api/v1/org/workspaces",
      "/api/v1/org/workspaces",
      `/api/v1/w/${BETA.id}/members`,
    ]);
    expect(seen[2]).toMatchObject({ method: "POST", body: '{"principal":"usr_1"}' });
    expect(seen[2]?.key).toMatch(/^[0-9a-f-]{36}$/);
  });

  it("sends the Idempotency-Key a caller gives, so a retry repeats its first try's key", async () => {
    const seen: Parameters<typeof server>[0] = [];
    const client = makeClient({ baseUrl: "http://console.test", fetch: server(seen) });
    const params = { path: { ws: "acme" } };
    const headers = { "Idempotency-Key": "k-1" };
    await client.POST("/api/v1/w/{ws}/members", { params, body: { principal: "usr_1" }, headers });
    await client.POST("/api/v1/w/{ws}/members", { params, body: { principal: "usr_1" }, headers });
    expect(seen.filter((s) => s.method === "POST").map((s) => s.key)).toEqual(["k-1", "k-1"]);
  });

  it("keeps the caller's way to give up on the request it builds anew", async () => {
    let sent: Request | undefined;
    const fetch = async (input: RequestInfo | URL) => {
      sent = input as Request;
      return Response.json({ items: [ACME] });
    };
    const abort = new AbortController();
    const params = { path: { ws: "acme" } };
    const client = makeClient({ baseUrl: "http://console.test", fetch });
    await client.GET("/api/v1/w/{ws}/computes", { params, signal: abort.signal });
    expect(sent?.signal.aborted).toBe(false);
    abort.abort();
    expect(sent?.signal.aborted).toBe(true);
  });

  it.each([
    ["a 401", "/api/v1/me", 401],
    ["a rename", "/api/v1/org/workspaces/{ws}", 200],
  ] as const)("looks names up again after %s", async (_, path, status) => {
    let lists = 0;
    const client = makeClient({
      baseUrl: "http://console.test",
      fetch: async (input) => {
        const { pathname } = new URL((input as Request).url);
        if (pathname === "/api/v1/org/workspaces") lists++;
        if (pathname === "/api/v1/org/workspaces") return Response.json({ items: [ACME] });
        if (pathname.includes("/w/")) return Response.json({ items: [] });
        return Response.json({}, { status });
      },
    });
    const read = () => client.GET("/api/v1/w/{ws}/computes", { params: { path: { ws: "acme" } } });
    await read();
    if (path === "/api/v1/me") await client.GET(path).catch(() => undefined);
    else
      await client.PATCH(path, {
        params: { path: { ws: ACME.id }, header: { "If-Match": '"1"' } },
        body: { name: "acme-2" },
      });
    await read();
    expect(lists).toBe(2);
  });
});
