// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it } from "vitest";
import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
import { accessTab } from "#lib/access/tabs.ts";
import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
import { kindWord, type Member } from "./members";
import { addable, listRows, type RoleBinding, roleWord, rows, strongest } from "./model";
import { chainText, objectRef, objectWord, parentRef, sourceWord, verbWord, warningText } from "./objects";

const member = (id: string, name: string, kind = "person"): Member =>
  ({ id, name, principal: { id, kind }, added_at: "2026-11-01T09:00:00Z", email: `${id}@acme.com` }) as Member;
const binding = (id: string, name: string, roles: string[]): RoleBinding =>
  ({ id, name, principal: { id, kind: "person" }, roles }) as RoleBinding;

describe("member rows", () => {
  it("join each member with the strongest role bound to it, by name, then those with a role and no membership", () => {
    const got = rows(
      [member("u2", "Zoe"), member("u1", "Asha"), member("t1", "data", "team")],
      [binding("u1", "Asha", ["viewer", "admin"]), binding("u9", "Dana", ["org_admin"]), binding("u8", "Gone", [])],
    );
    expect(got.map((r) => r.also)).toEqual([["viewer"], [], [], []]);
    expect(got.map((r) => [r.name, r.role, r.member, r.orgAdmin])).toEqual([
      ["Asha", "admin", true, false],
      ["data", "", true, false],
      ["Zoe", "", true, false],
      ["Dana", "", false, true],
    ]);
  });

  it("keep a role word the console does not know, and not org_admin, as the role here", () => {
    expect(strongest(["org_admin", "auditor"])).toBe("auditor");
    expect(strongest(["operator", "viewer"])).toBe("operator");
    expect(strongest(["org_admin"])).toBe("");
    expect(roleWord("auditor")).toBe("auditor");
    expect(roleWord("")).toBe("Member, no role");
  });

  it("are split into people (service principals and agents too) and groups", () => {
    const all = [member("u1", "Asha"), member("t1", "data", "team"), member("s1", "ci", "service_principal")];
    expect(listRows("people", all, [], true, "").map((r) => r.name)).toEqual(["Asha", "ci"]);
    expect(listRows("groups", all, [], true, "").map((r) => r.name)).toEqual(["data"]);
  });

  it("name who has a role and no membership only once every page is read, and by the start of the name", () => {
    const roles = [binding("u9", "Dana", ["org_admin"]), binding("u2", "Zoe", ["viewer"])];
    const names = (complete: boolean, search: string) =>
      listRows("people", [member("u1", "Asha")], roles, complete, search).map((r) => r.name);
    expect(names(false, "")).toEqual(["Asha"]);
    expect(names(true, "")).toEqual(["Asha", "Dana", "Zoe"]);
    // The members are the server's answer to the search: they are not filtered again.
    expect(names(true, " DA ")).toEqual(["Asha", "Dana"]);
    expect(names(true, "ana")).toEqual(["Asha"]);
  });

  it("offer for adding only who is not a member yet, in the server's order", () => {
    const all = [
      { id: "u2", name: "Zoe" },
      { id: "u1", name: "Asha" },
      { id: "t1", name: "data" },
    ];
    expect(addable(all, [member("u1", "Asha")]).map((p) => p.name)).toEqual(["Zoe", "data"]);
  });

  it("give who is in only through groups the strongest role of those groups, and no role of its own", () => {
    const team = (id: string, name?: string) => ({ id, kind: "team", ...(name ? { name } : {}) });
    const ravi = { ...member("u5", "Ravi"), through: [team("t1", "bi"), team("t2")] } as Member;
    const got = rows(
      [ravi, member("t1", "bi", "team")],
      [binding("t1", "bi", ["viewer"]), binding("t2", "data", ["operator"]), binding("u5", "Ravi", ["admin"])],
    );
    expect(got.map((r) => [r.name, r.role, r.through, r.also, r.member])).toEqual([
      ["bi", "viewer", [], [], true],
      ["Ravi", "operator", ["bi", "t2"], [], true],
      ["data", "operator", [], [], false],
    ]);
    // They may still be given a membership of their own.
    expect(addable([{ id: "u5" }, { id: "t1" }], [ravi, member("t1", "bi", "team")])).toEqual([{ id: "u5" }]);
  });

  it("name a kind, an unknown one as the server wrote it", () => {
    expect(["person", "team", "service_principal", "agent", "robot"].map(kindWord)).toEqual([
      "Person",
      "Team",
      "Service principal",
      "Agent",
      "robot",
    ]);
  });
});

describe("the tab an address opens", () => {
  it("is the one named, the new place of an old name, else People", () => {
    expect([null, "people", "groups", "requests", "reach", "members", "grants", "explain", "x"].map(accessTab)).toEqual(
      [
        "people",
        "people",
        "groups",
        ACCESS_REQUESTS_SERVED ? "requests" : "people",
        "reach",
        "people",
        "reach",
        "reach",
        "people",
      ],
    );
  });
});

describe("grants", () => {
  it("take an object as kind/id, or as a name whose parts say the kind", () => {
    expect(objectRef(" table/main.ops.readings ")).toBe("table/main.ops.readings");
    expect(objectRef("view/main.ops.daily")).toBe("view/main.ops.daily");
    expect(objectRef(" main.ops.readings ")).toBe("table/main.ops.readings");
    expect(objectRef("main.ops")).toBe("schema/main.ops");
    expect(objectRef("main")).toBe("catalog/main");
    expect(objectRef("connection/Shop DB")).toBe("connection/Shop DB");
    expect(objectRef("main.ops.`Q1.report 2026`")).toBe("table/main.ops.`Q1.report 2026`");
    expect(objectRef("`a/b`")).toBe("catalog/`a/b`");
    expect(objectRef("`it``s`.ops")).toBe("schema/`it``s`.ops");
    for (const bad of [
      "",
      "main.",
      "main..readings",
      "main ops",
      "table/",
      "table/ ",
      "/x",
      "a b/c",
      "main.`ops",
      "``",
    ])
      expect(objectRef(bad)).toBeUndefined();
  });

  it("say an object in words, and what it is in", () => {
    expect(objectWord("table/main.ops.readings")).toBe("table main.ops.readings");
    expect(objectWord("service_principal/sp_1")).toBe("service principal sp_1");
    expect(objectWord("later")).toBe("later");
    expect(parentRef("table/main.ops.readings")).toBe("schema/main.ops");
    expect(parentRef("schema/main.ops")).toBe("catalog/main");
    expect(parentRef("table/main.`a.b`.readings")).toBe("schema/main.`a.b`");
    for (const none of ["catalog/main", "table/tbl_order", "compute/c1", "later"])
      expect(parentRef(none)).toBeUndefined();
  });

  it("say the verb with the kind CREATE makes, and the source", () => {
    expect(verbWord("CREATE", "table")).toBe("create table");
    expect(verbWord("READ", "")).toBe("read");
    expect(sourceWord("direct")).toBe("This object");
    expect(sourceWord({ inherited_from: "schema/main.ops" })).toBe("Inherited from schema main.ops");
    expect(sourceWord({ role: "viewer" })).toBe("Role Viewer");
    expect(sourceWord("later" as never)).toBe("Another source");
  });

  it("say a warning about a grantee, by name or id", () => {
    const grantee = { id: "u1", kind: "person", name: "Asha" } as const;
    const parent = { code: "parent_not_visible", grantee } as const;
    expect(warningText(parent, "table/main.ops.readings")).toContain("use on schema main.ops and on its catalog");
    expect(warningText(parent, "schema/main.ops")).toBe("Asha also needs use on catalog main for this grant to work.");
    expect(warningText(parent, "table/tbl_order")).toContain("Asha also needs use on what this object is in");
    const inherited = { code: "already_inherited", grantee: { id: "u1", kind: "person" } } as const;
    expect(warningText(inherited, "schema/main.ops")).toContain("u1");
    expect(warningText({ code: "newer" as never, grantee }, "schema/main.ops")).toContain("may not work for Asha");
  });
});

describe("an explanation's chain", () => {
  it("says how each link is held, an unknown word as the server wrote it", () => {
    const link = (held_by: string, through?: string) =>
      chainText({ object: "schema/main.ops", verb: "READ", held_by, ...(through ? { through } : {}) });
    expect([
      link("direct"),
      link("team", "analytics"),
      link("role", "viewer"),
      link("owner"),
      link("missing"),
      link("x"),
    ]).toEqual([
      "read on schema main.ops, granted directly",
      "read on schema main.ops, through team analytics",
      "read on schema main.ops, through role viewer",
      "read on schema main.ops, as the owner",
      "read on schema main.ops is missing",
      "read on schema main.ops (x)",
    ]);
  });

  it("says until when a link with an end holds", () => {
    setTimeZone("UTC");
    const link = { object: "schema/main.ops", verb: "READ", held_by: "team", through: "analytics" };
    const text = chainText({ ...link, expires_at: "2026-12-31T17:00:00Z" });
    expect(text).toMatch(/^read on schema main\.ops, through team analytics, until .*2026/);
  });
  afterEach(() => setTimeZone(undefined));
});
