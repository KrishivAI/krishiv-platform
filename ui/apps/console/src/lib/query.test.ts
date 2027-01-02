// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { api, ApiError } from "./api/client";
import { makeQueryClient, needsSecondFactor, refreshedBy } from "./frame-query";
import { keys } from "./query";
import { meQuery } from "./session";
import { personIs, samePerson, sameSession } from "./person.ts";

const err = (status: number, code: string) => new ApiError(status, { code, message: "x", support_id: "s-1" });
const errWithClass = (status: number, code: string, cls: string) =>
  new ApiError(status, { code, class: cls, message: "x", support_id: "s-1" });

describe("needsSecondFactor", () => {
  it("is the frame's 403 permission_denied whose class is KRISHIV_SECOND_FACTOR_REQUIRED", () => {
    expect(needsSecondFactor(errWithClass(403, "permission_denied", "KRISHIV_SECOND_FACTOR_REQUIRED"))).toBe(true);
    expect(needsSecondFactor(errWithClass(401, "unauthenticated", "KRISHIV_SECOND_FACTOR_REQUIRED"))).toBe(false);
  });

  it("is a 403 whose code is second_factor_required", () => {
    expect(needsSecondFactor(err(403, "second_factor_required"))).toBe(true);
    expect(needsSecondFactor(err(403, "KRISHIV_SECOND_FACTOR_REQUIRED"))).toBe(true);
  });
  it("is not another 403, nor that code on another status", () => {
    expect(needsSecondFactor(err(403, "permission_denied"))).toBe(false);
    expect(needsSecondFactor(errWithClass(403, "permission_denied", "KRISHIV_PERMISSION_DENIED"))).toBe(false);
    expect(needsSecondFactor(err(401, "second_factor_required"))).toBe(false);
    expect(needsSecondFactor(new Error("second_factor_required"))).toBe(false);
  });
});

describe("makeQueryClient", () => {
  it("sends a 401 to sign-in and a restricted session's 403 to enrolment, a query's or a mutation's", async () => {
    const onUnauthenticated = vi.fn();
    const onSecondFactor = vi.fn();
    const client = makeQueryClient(onUnauthenticated, onSecondFactor);
    const fail = (e: unknown) => () => Promise.reject(e);
    await client.fetchQuery({ queryKey: ["a"], queryFn: fail(err(401, "unauthenticated")) }).catch(() => {});
    await client.fetchQuery({ queryKey: ["b"], queryFn: fail(err(403, "second_factor_required")) }).catch(() => {});
    await client.fetchQuery({ queryKey: ["c"], queryFn: fail(err(403, "permission_denied")) }).catch(() => {});
    await client
      .getMutationCache()
      .build(client, { mutationFn: fail(err(403, "second_factor_required")) })
      .execute(undefined)
      .catch(() => {});
    expect(onUnauthenticated).toHaveBeenCalledOnce();
    expect(onSecondFactor).toHaveBeenCalledTimes(2);
  });

  it("reads who is signed in anew for work of more than one request", async () => {
    const client = makeQueryClient();
    let id = "asha";
    const get = vi.spyOn(api, "GET").mockImplementation((() => Promise.resolve({ data: { id } })) as never);
    await client.fetchQuery(meQuery());
    const same = sameSession();
    await same();
    // Another tab of the browser signed in as somebody else.
    id = "ben";
    await expect(same()).rejects.toThrow("The session ended.");
    expect(client.getQueryData(keys.me())).toEqual({ id: "ben" });
    get.mockRestore();
  });

  it("goes on when the read was ended because a newer one named the same person", async () => {
    const client = makeQueryClient();
    client.setQueryData(keys.me(), { id: "asha" });
    const get = vi.spyOn(api, "GET").mockImplementation((() => new Promise(() => {})) as never);
    const same = sameSession()();
    // As the cover of the signed-in pages does it with its own answer.
    await client.cancelQueries({ queryKey: keys.me(), exact: true });
    client.setQueryData(keys.me(), { id: "asha" });
    await same;
    expect(get).toHaveBeenCalledOnce();
    get.mockRestore();
  });

  it("knows the person also from an answer that did not come from the read of it", async () => {
    // A page just loaded: nobody is known yet.
    vi.resetModules();
    const [fresh, { api: calls }, person] = await Promise.all([
      import("./frame-query"),
      import("./api/client"),
      import("./person.ts"),
    ]);
    const client = fresh.makeQueryClient();
    const get = vi.spyOn(calls, "GET").mockImplementation((() => Promise.resolve({ data: { id: "ben" } })) as never);
    const typed = person.samePerson();
    fresh.knowMe(client, { id: "asha" } as never);
    const [page, save] = [person.samePerson(), person.sameSession()];
    await expect(save()).rejects.toThrow("The session ended.");
    await expect(page()).rejects.toThrow("Another person is signed in.");
    expect(get).toHaveBeenCalledOnce();
    await expect(typed()).rejects.toThrow("Another person is signed in."); // asha was the first known, so it is hers
    get.mockRestore();
  });

  it("asks who is signed in also when nothing is held any more", async () => {
    const client = makeQueryClient();
    let id = "asha";
    const get = vi.spyOn(api, "GET").mockImplementation((() => Promise.resolve({ data: { id } })) as never);
    await client.fetchQuery(meQuery());
    const same = samePerson();
    // A sign-out in this tab.
    client.clear();
    await same();
    client.clear();
    id = "ben";
    await expect(same()).rejects.toThrow("Another person is signed in.");
    expect(get).toHaveBeenCalledTimes(3);
    get.mockRestore();
  });

  it("drops what it holds for one person when another one signs in, but not who that is", () => {
    const client = makeQueryClient();
    personIs({ id: "asha" });
    const theirs = [keys.mySessions(), keys.myTokens(), keys.org(), keys.capabilities("w1")];
    for (const key of [keys.me(), keys.version(), ...theirs]) client.setQueryData(key, { id: "asha" });
    personIs({ id: "ben" });
    for (const key of theirs) expect(client.getQueryData(key)).toBeUndefined();
    for (const key of [keys.me(), keys.version()]) expect(client.getQueryData(key)).toEqual({ id: "asha" });
  });
});

describe("refreshedBy", () => {
  const refreshed = (type: string, root: readonly string[]) => {
    const client = makeQueryClient();
    const held = [keys.me(), keys.myCredentials(), keys.mySessions(), keys.myTokens(), keys.people()];
    for (const key of held) client.setQueryData(key, {});
    for (const f of refreshedBy(type, root)) void client.invalidateQueries(f);
    return held.filter((key) => client.getQueryState(key)?.isInvalidated).map((key) => key.join("/"));
  };

  it("refreshes the event's subject, and what else the event ends", () => {
    expect(refreshed("credential.enrol", keys.me())).toEqual(["me/credential/list"]);
    expect(refreshed("credential.update", keys.me())).toEqual([
      "me/credential/list",
      "me/session/list",
      "me/token/list",
    ]);
    expect(refreshed("session.delete", keys.me())).toEqual(["me/session/list"]);
    expect(refreshed("session.revoke_all", keys.me())).toEqual(["me/session/list", "me/token/list"]);
    expect(refreshed("token.delete", keys.me())).toEqual(["me/token/list"]);
  });

  it("refreshes only the caller for me.update, and the people for the organization's person events", () => {
    expect(refreshed("me.update", keys.me())).toEqual(["me"]);
    expect(refreshed("person.update", keys.org())).toEqual(["org/person/list"]);
  });

  it("refreshes the teams and people a team's members change, and the member lists a person's change", () => {
    const client = makeQueryClient();
    const held = {
      people: keys.people(),
      person: keys.person("p1"),
      teams: keys.teams(),
      team: keys.team("t1"),
      members: keys.teamMembers("t1"),
      principals: keys.servicePrincipals(),
    };
    const refreshedOrg = (type: string) => {
      for (const key of Object.values(held)) client.setQueryData(key, {});
      for (const f of refreshedBy(type, keys.org())) void client.invalidateQueries(f);
      return Object.entries(held).flatMap(([name, key]) => (client.getQueryState(key)?.isInvalidated ? [name] : []));
    };
    expect(refreshedOrg("team.member_add")).toEqual(["people", "person", "teams", "team", "members"]);
    expect(refreshedOrg("team.member_remove")).toEqual(["people", "person", "teams", "team", "members"]);
    expect(refreshedOrg("team.update")).toEqual(["people", "person", "teams", "team"]);
    expect(refreshedOrg("person.update")).toEqual(["people", "person", "members"]);
    expect(refreshedOrg("person.deactivate")).toEqual(["people", "person", "members"]);
    expect(refreshedOrg("team.create")).toEqual(["teams", "team"]);
  });

  it("refreshes what a role or a membership changes in the workspace, and nothing else of it", () => {
    const ws = "acme";
    const client = makeQueryClient();
    const held = {
      members: keys.accessMembers(ws),
      roles: keys.accessRoles(ws),
      grants: keys.grants(ws, "table/a", ""),
      capabilities: keys.capabilities(ws),
      settings: keys.settings(ws),
    };
    const after = (type: string) => {
      for (const key of Object.values(held)) client.setQueryData(key, {});
      for (const f of refreshedBy(type, keys.workspace(ws))) void client.invalidateQueries(f);
      return Object.entries(held).flatMap(([name, key]) => (client.getQueryState(key)?.isInvalidated ? [name] : []));
    };
    expect(after("role_binding.set")).toEqual(["roles", "grants", "capabilities"]);
    const all = ["members", "roles", "grants", "capabilities"];
    expect(after("workspace.member_add")).toEqual(all);
    expect(after("workspace.member_remove")).toEqual(all);
    expect(after("grant.create")).toEqual(["grants"]);
  });
});
