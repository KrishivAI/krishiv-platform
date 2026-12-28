// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import type { Person } from "#lib/people/model.ts";
import {
  addable,
  filterTeams,
  kindWord,
  type Member,
  nameProblem,
  nameRefusal,
  type Team,
  workspaceRoles,
} from "./model";

const team = (name: string, workspaces: Team["workspaces"] = []): Team => ({
  id: `team_${name}`,
  name,
  member_count: 0,
  workspaces,
  version: 1,
  created_at: "2026-11-01T09:00:00Z",
});

const person = (id: string, name: string, state: string): Person =>
  ({
    id,
    name,
    email: `${id}@acme.com`,
    state,
    needs_reset: false,
    version: 1,
    created_at: "2026-11-01T09:00:00Z",
    teams: [],
    workspaces: [],
  }) as Person;

const member = (id: string): Member => ({
  id,
  principal: { id, kind: "person", name: id },
  name: id,
  added_at: "2026-11-02T09:00:00Z",
});

describe("filterTeams", () => {
  const TEAMS = [team("data-eng"), team("Analytics"), team("on-call")];
  it("keeps every team for an empty or blank search", () => {
    expect(filterTeams(TEAMS, "").map((t) => t.name)).toEqual(["data-eng", "Analytics", "on-call"]);
    expect(filterTeams(TEAMS, "   ")).toHaveLength(3);
  });
  it("matches part of the name in any case, ends trimmed", () => {
    expect(filterTeams(TEAMS, " ANALY ").map((t) => t.name)).toEqual(["Analytics"]);
    expect(filterTeams(TEAMS, "-").map((t) => t.name)).toEqual(["data-eng", "on-call"]);
    expect(filterTeams(TEAMS, "nobody")).toEqual([]);
  });
});

describe("workspaceRoles", () => {
  it("names each workspace with the team's role, by workspace name", () => {
    const t = team("data-eng", [
      { id: "ws_2", name: "prod", role: "operator" },
      { id: "ws_1", name: "dev", role: "admin" },
    ]);
    expect(workspaceRoles(t)).toEqual([
      { id: "ws_1", text: "dev: Admin" },
      { id: "ws_2", text: "prod: Operator" },
    ]);
  });
  it("without names is the roles alone, two alike told apart by the workspace's id", () => {
    const t = team("data-eng", [
      { id: "ws_2", name: "prod", role: "admin" },
      { id: "ws_1", name: "dev", role: "admin" },
    ]);
    expect(workspaceRoles(t, false)).toEqual([
      { id: "ws_1", text: "Admin" },
      { id: "ws_2", text: "Admin" },
    ]);
  });
  it("is empty for a team in no workspace", () => {
    expect(workspaceRoles(team("x"))).toEqual([]);
  });
});

describe("kindWord", () => {
  it("says the four kinds and passes an unknown one through", () => {
    expect(kindWord("team")).toBe("Team");
    expect(kindWord("agent")).toBe("Agent");
    expect(kindWord("person")).toBe("Person");
    expect(kindWord("service_principal")).toBe("Service principal");
    expect(kindWord("robot")).toBe("robot");
  });
});

describe("addable", () => {
  it("offers active and invited people not yet members, by name", () => {
    const people = [
      person("p3", "Priya", "active"),
      person("p1", "Meera", "pending"),
      person("p2", "Lena", "deactivated"),
      person("p4", "Arjun", "active"),
    ];
    expect(addable(people, [member("p4")]).map((p) => p.name)).toEqual(["Meera", "Priya"]);
  });
  it("is empty when everyone is in", () => {
    expect(addable([person("p1", "A", "active")], [member("p1")])).toEqual([]);
  });
});

describe("nameProblem and nameRefusal", () => {
  it("asks for a name that is blank", () => {
    expect(nameProblem("  ")).toBe("Enter a name for the team.");
    expect(nameProblem(" ok ")).toBeUndefined();
  });
  it("reads a 409 as a name another team has, and nothing else", () => {
    expect(nameRefusal(new ApiError(409, { code: "conflict", message: "taken", support_id: "s-1" }), "ops")).toBe(
      "There is already a team named ops. Pick another name.",
    );
    expect(
      nameRefusal(new ApiError(400, { code: "invalid_request", message: "bad", support_id: "s-2" }), "ops"),
    ).toBeUndefined();
    expect(nameRefusal(new Error("network"), "ops")).toBeUndefined();
  });
});
