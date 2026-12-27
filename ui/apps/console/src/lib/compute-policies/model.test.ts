// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { type Draft, draftOf, limitsOf, problems, refusal } from "./draft.ts";
import { breakWord, notDone, type Policy, profilesOffered, rules, sizesLeft } from "./model.ts";

const ORDER = ["XS", "S", "M", "L"];
const POLICY: Policy = {
  id: "cpl_1",
  subject: "team_1",
  sizes_allowed: ["S", "XS"],
  idle_min: 300,
  idle_max: 3600,
  never_allowed: false,
  max_computes: 5,
  profiles_allowed: ["sql", "notebook"],
  version: 3,
};
const draft = (over: Partial<Draft> = {}): Draft => ({ ...draftOf(), ...over });
const failure = (status: number) => new ApiError(status, { code: "x", message: "no such size", support_id: "s" });

describe("the form", () => {
  it("opens with the policy's limits and sends the same ones back", () => {
    expect(draftOf(POLICY)).toMatchObject({ onlySizes: true, idleMin: "5", idleMax: "60", count: "5", maxSize: "" });
    expect(limitsOf(draftOf(POLICY))).toEqual({
      sizes_allowed: ["S", "XS"],
      max_size: null,
      idle_min: 300,
      idle_max: 3600,
      never_allowed: false,
      max_computes: 5,
      profiles_allowed: ["sql", "notebook"],
    });
  });

  it("keeps an idle limit that is no whole number of minutes", () => {
    for (const idle_min of [1, 10, 90, 301]) {
      expect(limitsOf(draftOf({ ...POLICY, idle_min })).idle_min).toBe(idle_min);
    }
  });

  it("sends null for every limit that is not set, so that a change takes it away", () => {
    expect(limitsOf(draft({ sizes: ["S"], profiles: ["sql"] }))).toEqual({
      sizes_allowed: null,
      max_size: null,
      idle_min: null,
      idle_max: null,
      never_allowed: false,
      max_computes: null,
      profiles_allowed: null,
    });
  });

  it("names each field that is wrong", () => {
    expect(problems(draft())).toEqual({});
    expect(problems(draftOf(POLICY))).toEqual({});
    const wrong = draft({ onlySizes: true, onlyProfiles: true, idleMin: "0", idleMax: "soon", count: "1.5" });
    expect(Object.keys(problems(wrong)).sort()).toEqual(["count", "idleMax", "idleMin", "profiles", "sizes"]);
    expect(Object.keys(problems(draft({ idleMin: "60", idleMax: "5" })))).toEqual(["idleMax"]);
    expect(Object.keys(problems(draft({ count: "9999999999", idleMin: "99999999999" }))).sort()).toEqual([
      "count",
      "idleMin",
    ]);
    expect(problems(draft({ count: "0", idleMin: "5", idleMax: "5" }))).toEqual({});
  });

  it("offers a kind of work the policy holds and this console does not know", () => {
    expect(profilesOffered({ profiles_allowed: ["sql", "ml"] })).toEqual([
      "sql",
      "notebook",
      "batch",
      "pipeline",
      "agent",
      "ml",
    ]);
  });
});

describe("what a policy allows", () => {
  it("says one line for each limit, sizes smallest first", () => {
    expect(rules(POLICY, ORDER, "en")).toEqual([
      "Sizes: XS and S",
      "Idle stop from 5 minutes to 1 hour",
      "Must have an idle stop",
      "5 computes at a time",
      "Only for: SQL and Notebooks",
    ]);
  });

  it("says that nothing is limited", () => {
    expect(rules({ never_allowed: true }, ORDER, "en")).toEqual([
      "Any size",
      "Any idle stop",
      "May never stop when idle",
      "Any number of computes",
      "Any kind of work",
    ]);
  });

  it("takes both the list and the largest size into account", () => {
    expect(sizesLeft({}, ORDER)).toBeUndefined();
    expect(sizesLeft({ max_size: "M" }, ORDER)).toEqual(["XS", "S", "M"]);
    expect(sizesLeft({ sizes_allowed: ["L", "S"], max_size: "M" }, ORDER)).toEqual(["S"]);
    expect(rules({ sizes_allowed: ["L"], max_size: "S" }, ORDER, "en")[0]).toBe("No size, so no compute can be made");
  });

  it("says that a largest size the install does not have allows no size", () => {
    const none = "No size, so no compute can be made";
    expect(rules({ max_size: "XXL" }, ORDER, "en")[0]).toBe(none);
    expect(rules({ sizes_allowed: ["S"], max_size: "XXL" }, ORDER, "en")[0]).toBe(none);
  });

  it("says what the policy holds while the install's sizes are not known", () => {
    expect(rules({ max_size: "M" }, [], "en")[0]).toBe("Any size up to M");
    expect(rules({ sizes_allowed: ["S"], max_size: "M" }, [], "en")[0]).toBe("Sizes: S");
  });

  it("says what a compute breaks, also in a word it does not know", () => {
    expect(breakWord("never_stops")).toBe("It never stops when idle");
    expect(breakWord("region")).toBe("Another limit: region");
  });
});

describe("the server's refusals", () => {
  it("offers the current version only for a policy that changed meanwhile", () => {
    expect(refusal(failure(412), false, "analytics").stale).toBe(true);
    for (const status of [400, 403, 404, 409, 503]) {
      expect(refusal(failure(status), false, "analytics").stale).toBe(false);
    }
  });

  it("says who already has a policy", () => {
    expect(refusal(failure(409), true, "analytics").text).toContain("analytics already has a compute policy");
    expect(refusal(failure(400), true, "analytics").text).toBe("The policy was not saved. no such size");
  });

  it("does not call a lost answer a failure", () => {
    expect(refusal(new TypeError("network"), true, "analytics").text).toContain("may have been made");
    expect(refusal(failure(502), false, "analytics").text).toContain("may have changed");
    expect(notDone(new TypeError("network"), "analytics")).toContain("may have changed");
    expect(notDone(failure(412), "analytics")).toContain("nothing was done");
  });
});
