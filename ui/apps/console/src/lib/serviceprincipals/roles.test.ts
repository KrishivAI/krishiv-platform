// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "#lib/api/client.ts";
import { servicePrincipalPlacesQuery, servicePrincipalRolesQuery } from "./roles";

const NAMES = Array.from({ length: 8 }, (_, i) => `ws-${i}`);
type Init = { params: { path?: { ws: string }; query: { page_token?: string; include?: string; kind?: string } } };

/** A server with eight workspaces, listed five at a time; `roles` is what each one binds. */
function serve(roles: (ws: string) => { id: string; roles: string[] }[]) {
  const seen = { pages: [] as (string | undefined)[], asked: [] as string[], most: 0 };
  let open = 0;
  const get = async (path: string, { params }: Init) => {
    const response = new Response();
    if (path === "/api/v1/org/workspaces") {
      const token = params.query.page_token;
      seen.pages.push(token);
      const names = token ? NAMES.slice(5) : NAMES.slice(0, 5);
      return { data: { items: names.map((name) => ({ name })), ...(!token && { next_page_token: "p2" }) }, response };
    }
    const ws = params.path?.ws ?? "";
    seen.asked.push(ws);
    seen.most = Math.max(seen.most, ++open);
    await new Promise((done) => setTimeout(done, 1));
    open -= 1;
    return { data: { items: roles(ws) }, response };
  };
  vi.spyOn(api, "GET").mockImplementation(get as unknown as typeof api.GET);
  return seen;
}

afterEach(() => vi.restoreAllMocks());

describe("where a service principal holds a role", () => {
  it("reads every page of workspaces and keeps those with a role of its own, in the server's order", async () => {
    const seen = serve((ws) => [
      { id: "sp_other", roles: ["admin"] },
      ...(ws === "ws-1" || ws === "ws-7" ? [{ id: "sp_ci", roles: ["member", ws] }] : []),
      ...(ws === "ws-3" ? [{ id: "sp_ci", roles: [] }] : []),
    ]);
    const found = await servicePrincipalRolesQuery("sp_ci").queryFn();
    expect(found.map((w) => [w.workspace.name, w.roles])).toEqual([
      ["ws-1", ["member", "ws-1"]],
      ["ws-7", ["member", "ws-7"]],
    ]);
    expect(seen.pages).toEqual([undefined, "p2"]);
    expect(seen.asked).toEqual(NAMES);
  });

  it("asks for the roles of six workspaces at a time", async () => {
    const seen = serve(() => []);
    expect(await servicePrincipalRolesQuery("sp_ci").queryFn()).toEqual([]);
    expect(seen.most).toBe(6);
  });

  it("fails when one workspace's roles cannot be read, so that no role is left out unsaid", async () => {
    serve((ws) => {
      if (ws === "ws-7") throw new Error("offline");
      return [];
    });
    await expect(servicePrincipalRolesQuery("sp_ci").queryFn()).rejects.toThrow("offline");
  });
});

describe("where a service principal can use something", () => {
  /** Three workspaces: `bound` and `listed` name those that bind it a role and those that list it as a member, which
   * is on the second page of members. */
  function places(bound: string[], listed: string[], refused?: string) {
    const asked: unknown[] = [];
    const get = async (path: string, { params }: Init) => {
      const response = new Response();
      const ws = params.path?.ws ?? "";
      if (path === "/api/v1/org/workspaces")
        return { data: { items: ["a", "b", "c"].map((name) => ({ name })) }, response };
      if (path === "/api/v1/w/{ws}/role-bindings")
        return { data: { items: bound.includes(ws) ? [{ id: "sp_ci", roles: ["viewer"] }] : [] }, response };
      if (ws === refused) throw new Error("offline");
      const { page_token, include, kind } = params.query;
      asked.push([ws, include, kind]);
      const second = listed.includes(ws) ? [{ principal: { id: "sp_ci" } }] : [];
      const data = page_token ? { items: second } : { items: [{ principal: { id: "sp_x" } }], next_page_token: "p2" };
      return { data, response };
    };
    vi.spyOn(api, "GET").mockImplementation(get as unknown as typeof api.GET);
    return asked;
  }

  it("is where it has a role or is a member, also through a team, and says which of them list it", async () => {
    const asked = places(["a"], ["c"]);
    const found = await servicePrincipalPlacesQuery("sp_ci").queryFn();
    expect(found).toEqual([
      { workspace: { name: "a" }, member: false },
      { workspace: { name: "c" }, member: true },
    ]);
    expect(asked).toContainEqual(["c", "team_members", "service_principal"]);
  });

  it("fails when one workspace's members cannot be read, so that none is left out unsaid", async () => {
    places([], [], "b");
    await expect(servicePrincipalPlacesQuery("sp_ci").queryFn()).rejects.toThrow("offline");
  });
});
