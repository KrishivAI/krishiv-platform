// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { branchesQuery, branchRefusal, createBody, ended, lifeOk, nameProblem, type Branch } from "./branches.ts";

const NOW = Date.parse("2026-12-13T12:00:00Z");

describe("nameProblem", () => {
  it.each(["dev", "fix-42", "A_b", "x".repeat(63), "tbl_short"])("takes %s", (name) => {
    expect(nameProblem(name)).toBeUndefined();
  });
  it.each(["", "4dev", "-a", "a b", "a@b", "a/b", "é", "x".repeat(64), "brn_01jde6x3rgf8xsrbaebxn7q34x"])(
    "refuses %j",
    (name) => {
      expect(nameProblem(name)).toBe("invalid");
    },
  );
  it("refuses a reserved name in any case", () => {
    expect(nameProblem("Main")).toBe("reserved");
  });
});

describe("createBody", () => {
  it("leaves the default life to the server", () => {
    expect(createBody("dev", 14, undefined, NOW)).toEqual({ name: "dev", scope: "workspace" });
  });
  it("names the table and the end", () => {
    expect(createBody("fix", 2, "tbl_1", NOW)).toEqual({
      name: "fix",
      scope: "table",
      table: "tbl_1",
      expires_at: "2026-12-15T12:00:00.000Z",
    });
  });
  it("keeps the longest life inside the server's limit", () => {
    expect(createBody("long", 90, undefined, NOW).expires_at).toBe("2027-03-13T11:59:00.000Z");
  });
});

it("a refusal is told by its status, then by the error's class and never by its code", () => {
  const error = (status: number, code: string, name?: string) =>
    new ApiError(status, { code, message: "m", support_id: "s", ...(name ? { class: name } : {}) });
  expect(branchRefusal(error(409, "conflict", "KRISHIV_BRANCH_EXISTS"))).toBe("exists");
  expect(branchRefusal(error(409, "conflict", "KRISHIV_TOO_MANY_BRANCHES"))).toBe("too_many");
  expect(branchRefusal(error(400, "invalid_request", "KRISHIV_NAME_RESERVED"))).toBe("reserved");
  expect(branchRefusal(error(409, "KRISHIV_BRANCH_EXISTS"))).toBe("other");
  expect(branchRefusal(error(403, "forbidden"))).toBe("forbidden");
  expect(branchRefusal(error(404, "not_found"))).toBe("gone");
  expect(branchRefusal(new Error("offline"))).toBe("other");
});

it("a branch has ended from its end on", () => {
  expect(ended({ expires_at: "2026-12-13T12:00:00Z" }, NOW)).toBe(true);
  expect(ended({ expires_at: "2026-12-13T12:00:01Z" }, NOW)).toBe(false);
});

it("lifeOk takes whole days from 1 to 90", () => {
  expect([0, 1, 1.5, 90, 91, NaN].map(lifeOk)).toEqual([false, true, false, true, false, false]);
});

it("reads the list again only while a discard runs", () => {
  const every = (...states: Branch["state"][]) =>
    branchesQuery("acme").refetchInterval({
      state: { data: { pages: [{ items: states.map((state) => ({ state }) as Branch) }] } },
    });
  expect(every("live")).toBe(false);
  expect(every("live", "discarding")).toBe(5000);
});
