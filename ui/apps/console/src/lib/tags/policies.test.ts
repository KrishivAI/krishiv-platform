// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  createRefusal,
  deleteRefusal,
  EXCEPT_MAX,
  EXPRESSION_MAX,
  foundWrong,
  kindText,
  nameOf,
  policyBody,
  type PolicyDraft,
  policyProblems,
} from "./policies.ts";

const draft = (d: Partial<PolicyDraft> = {}): PolicyDraft => ({
  kind: "mask",
  value: "",
  expression: "'***'",
  except: [],
  ...d,
});
const refusal = (status: number, details?: unknown) =>
  new ApiError(status, { code: "x", message: "the server's words", request_id: "req_1", details } as never);

describe("a policy's words", () => {
  it("names the kinds, and shows one it does not know as sent", () => {
    expect(["mask", "row_filter", "sampling"].map(kindText)).toEqual(["Column mask", "Row filter", "sampling"]);
  });
  it("names a policy by its kind and the start of its expression", () => {
    expect(nameOf({ kind: "mask", expression: " left(col,\n 2) " })).toBe("Column mask left(col, 2)");
    expect(nameOf({ kind: "row_filter", expression: "é".repeat(41) })).toBe(`Row filter ${"é".repeat(40)}…`);
  });
});

describe("the form", () => {
  it("wants an expression, of at most the server's characters", () => {
    expect(policyProblems(draft())).toEqual({});
    expect(policyProblems(draft({ expression: " \n" })).expression).toBe("Write the SQL expression.");
    expect(policyProblems(draft({ expression: "😀".repeat(EXPRESSION_MAX) }))).toEqual({});
    expect(policyProblems(draft({ expression: "a".repeat(EXPRESSION_MAX + 1) })).expression).toContain("4,000");
  });
  it("takes at most the server's number of teams", () => {
    const teams = (n: number) => Array.from({ length: n }, (_, i) => `team_${i}`);
    expect(policyProblems(draft({ except: teams(EXCEPT_MAX) }))).toEqual({});
    expect(policyProblems(draft({ except: teams(EXCEPT_MAX + 1) })).except).toContain("100");
  });
  it("sends the expression as typed, and leaves out what was not chosen", () => {
    const tag = { allowed_values: ["internal"] };
    expect(policyBody(draft({ expression: " col " }), tag)).toEqual({ kind: "mask", expression: " col " });
    expect(policyBody(draft({ value: "internal", except: ["team_a"] }), tag)).toEqual({
      kind: "mask",
      expression: "'***'",
      value: "internal",
      except_teams: ["team_a"],
    });
    expect(policyBody(draft({ value: "internal" }), { allowed_values: [] })).not.toHaveProperty("value");
  });
});

describe("a refusal", () => {
  it("puts the server's problems at their fields, the first of each", () => {
    const error = refusal(400, [
      { field: "expression", problem: "at character 3: why" },
      { field: "expression", problem: "another" },
      { field: "except_teams", problem: "holds a team that is not there" },
    ]);
    expect(foundWrong(error)).toEqual({
      expression: "at character 3: why",
      except: "holds a team that is not there",
    });
    expect(createRefusal(error, "level")).toBe("");
  });
  it("ignores details of another shape", () => {
    for (const details of [
      undefined,
      "x",
      { field: "value" },
      [null, 1, { field: "value" }, { field: "z", problem: "p" }],
    ])
      expect(foundWrong(refusal(400, details))).toEqual({});
    expect(foundWrong(new Error("no answer"))).toEqual({});
  });
  it("says what else stopped the policy", () => {
    expect(createRefusal(new TypeError("network"), "level")).toContain("may have been created");
    expect(createRefusal(refusal(502), "level")).toContain("may have been created");
    expect(createRefusal(refusal(403), "level")).toContain("MANAGE");
    expect(createRefusal(refusal(404), "level")).toBe("The tag level no longer exists.");
    expect(createRefusal(refusal(409), "level")).toBe("The policy was not created: the server's words");
  });
  it("says why a policy is still there", () => {
    expect(deleteRefusal(refusal(503), "level")).toContain("may have been deleted");
    expect(deleteRefusal(refusal(403), "level")).toContain("MANAGE");
    expect(deleteRefusal(refusal(409), "level")).toBe("The policy was not deleted: the server's words");
  });
});
