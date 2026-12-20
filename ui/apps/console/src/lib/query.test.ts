// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { ApiError } from "./api/client";
import { makeQueryClient, needsSecondFactor, refreshedBy } from "./frame-query";
import { keys } from "./query";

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
});

describe("refreshedBy", () => {
  const refreshed = (type: string, subject: string, root: readonly string[]) => {
    const client = makeQueryClient();
    const held = [keys.me(), keys.recent(), keys.myCredentials(), keys.mySessions(), keys.myTokens(), keys.people()];
    for (const key of held) client.setQueryData(key, {});
    for (const f of refreshedBy({ type, subject: { type: subject } }, root)) void client.invalidateQueries(f);
    return held.filter((key) => client.getQueryState(key)?.isInvalidated).map((key) => key.join("/"));
  };

  it("refreshes the event's subject, and what else the event ends", () => {
    expect(refreshed("credential.enrol", "credential", keys.me())).toEqual(["me/credential/list"]);
    expect(refreshed("credential.update", "credential", keys.me())).toEqual([
      "me/credential/list",
      "me/session/list",
      "me/token/list",
    ]);
    expect(refreshed("session.delete", "session", keys.me())).toEqual(["me/session/list"]);
    expect(refreshed("session.revoke_all", "session", keys.me())).toEqual(["me/session/list", "me/token/list"]);
    expect(refreshed("token.delete", "token", keys.me())).toEqual(["me/token/list"]);
  });

  it("refreshes only the caller for me.update, and the people for the organization's person events", () => {
    expect(refreshed("me.update", "person", keys.me())).toEqual(["me"]);
    expect(refreshed("person.update", "person", keys.org())).toEqual(["org/person/list"]);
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
    const refreshedOrg = (type: string, subject: string) => {
      for (const key of Object.values(held)) client.setQueryData(key, {});
      for (const f of refreshedBy({ type, subject: { type: subject } }, keys.org())) void client.invalidateQueries(f);
      return Object.entries(held).flatMap(([name, key]) => (client.getQueryState(key)?.isInvalidated ? [name] : []));
    };
    expect(refreshedOrg("team.member_add", "team_member")).toEqual(["people", "person", "teams", "team", "members"]);
    expect(refreshedOrg("team.member_remove", "team_member")).toEqual(["people", "person", "teams", "team", "members"]);
    expect(refreshedOrg("team.update", "team")).toEqual(["people", "person", "teams", "team"]);
    expect(refreshedOrg("person.update", "person")).toEqual(["people", "person", "members"]);
    expect(refreshedOrg("person.deactivate", "person")).toEqual(["people", "person", "members"]);
    expect(refreshedOrg("team.create", "team")).toEqual(["teams", "team"]);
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
    const after = (type: string, subject: string) => {
      for (const key of Object.values(held)) client.setQueryData(key, {});
      for (const f of refreshedBy({ type, subject: { type: subject } }, keys.workspace(ws)))
        void client.invalidateQueries(f);
      return Object.entries(held).flatMap(([name, key]) => (client.getQueryState(key)?.isInvalidated ? [name] : []));
    };
    expect(after("role_binding.set", "role_binding")).toEqual(["roles", "grants", "capabilities"]);
    const all = ["members", "roles", "grants", "capabilities"];
    expect(after("workspace.member_add", "workspace_member")).toEqual(all);
    expect(after("workspace.member_remove", "workspace_member")).toEqual(all);
    expect(after("grant.create", "grant")).toEqual(["grants"]);
  });

  it("takes an event named like an object's own member as any other", () => {
    expect(refreshedBy({ type: "constructor", subject: { type: "x" } }, keys.me())).toEqual([
      { queryKey: ["me", "x"] },
    ]);
  });

  it("refreshes nothing for an event without a subject", () => {
    expect(refreshedBy({ type: "x" }, keys.me())).toEqual([]);
  });
});
