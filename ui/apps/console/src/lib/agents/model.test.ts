// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  filterAgents,
  isNameTaken,
  nameProblem,
  ownerOf,
  purposeProblem,
  reasonProblem,
  softwareProblem,
  stateTone,
  stateWord,
} from "./model";
import { type Agent, ownerName } from "#lib/agents/queries.ts";

const agent = (name: string, more: Partial<Agent> = {}): Agent => ({
  id: `sp_${name}`,
  name,
  owner: { kind: "person", id: "usr_1", name: "Asha Rao" },
  purpose: "Answers questions",
  state: "active",
  created_at: "2026-11-28T12:00:00Z",
  version: 1,
  ...more,
});
const refused = (status: number, errorClass: string) =>
  new ApiError(status, { code: "conflict", class: errorClass, message: "no", support_id: "s" }, undefined);

describe("filterAgents", () => {
  const all = [
    agent("sales-helper"),
    agent("triage", { purpose: "Sorts tickets", state: "suspended" }),
    agent("loader", { owner: { kind: "team", id: "team_1", name: "data-eng" } }),
  ];
  const names = (search: string, state: "all" | "active" | "suspended") =>
    filterAgents(all, search, state).map((a) => a.name);

  it("looks in the name, the purpose and the owner, in any case", () => {
    expect(names("  SALES ", "all")).toEqual(["sales-helper"]);
    expect(names("tickets", "all")).toEqual(["triage"]);
    expect(names("Data-Eng", "all")).toEqual(["loader"]);
    expect(names(" ", "all")).toHaveLength(3);
  });

  it("keeps one state, together with the search", () => {
    expect(names("", "suspended")).toEqual(["triage"]);
    expect(names("triage", "active")).toEqual([]);
  });
});

describe("what is typed", () => {
  it("a name and a purpose are required; software and a reason are not", () => {
    expect(nameProblem("  ")).toBe("Enter a name.");
    expect(purposeProblem("")).toBe("Say what the agent is for.");
    expect(softwareProblem("")).toBeUndefined();
    expect(reasonProblem(" ")).toBeUndefined();
  });

  it("is one line, at most as long as the server takes, counted in characters and not in UTF-16 units", () => {
    expect(purposeProblem("one\ntwo")).toBe("Write it on one line.");
    expect(softwareProblem("a".repeat(200))).toBeUndefined();
    expect(softwareProblem("a".repeat(201))).toBe("At most 200 characters.");
    expect(reasonProblem("🌾".repeat(500))).toBeUndefined();
    expect(reasonProblem("🌾".repeat(501))).toBe("At most 500 characters.");
  });
});

describe("the owner", () => {
  it("is read from the picked option", () => {
    expect(ownerOf("person:usr_1")).toEqual({ kind: "person", id: "usr_1" });
    expect(ownerOf("team:team_1")).toEqual({ kind: "team", id: "team_1" });
    expect(ownerOf("")).toBeUndefined();
    expect(ownerOf("robot:1")).toBeUndefined();
  });

  it("without a name is shown by its id", () => {
    expect(ownerName(agent("a"))).toBe("Asha Rao");
    expect(ownerName(agent("a", { owner: { kind: "team", id: "team_1" } }))).toBe("team_1");
  });
});

it("only the server's own class says that a name is taken", () => {
  expect(isNameTaken(refused(409, "KRISHIV_AGENT_NAME_TAKEN"))).toBe(true);
  expect(isNameTaken(refused(409, "KRISHIV_AGENT_NO_OWNER"))).toBe(false);
  expect(isNameTaken(new Error("offline"))).toBe(false);
});

it("a state this console does not know is shown as it is, without a colour", () => {
  expect(stateWord("active")).toBe("Active");
  expect(stateWord("suspended")).toBe("Suspended");
  expect(stateWord("resting")).toBe("resting");
  expect(stateTone("resting")).toBe("nodot");
});
