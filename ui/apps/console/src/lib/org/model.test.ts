// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import {
  organizationNameProblem,
  stateTone,
  stateWord,
  type Workspace,
  workspaceNameProblem,
  workspaceNameRefusal,
} from "./model";

const refusal = (status: number, message: string) =>
  new ApiError(status, { code: "KRISHIV_X", class: "x", message } as never);

describe("a workspace's name", () => {
  it("begins with a letter and holds 1 to 63 letters, digits, - and _", () => {
    for (const ok of ["a", "Acme-2_b", " acme ", "a".repeat(63)]) expect(workspaceNameProblem(ok), ok).toBeUndefined();
    expect(workspaceNameProblem("  ")).toBe("Enter a name.");
    for (const bad of ["1st", "_a", "-a", "a b", "a.b", "café", "a/b", "a".repeat(64)])
      expect(workspaceNameProblem(bad), bad).toMatch(/^Use letters, digits/);
  });

  it("is refused in the page's words when taken, in the server's when it may not be used", () => {
    expect(workspaceNameRefusal(refusal(409, "x"), "beta")).toBe(
      "Another workspace is called beta. Choose another name.",
    );
    expect(workspaceNameRefusal(refusal(400, "`admin` is reserved"), "admin")).toBe("`admin` is reserved");
    expect(workspaceNameRefusal(refusal(500, "x"), "beta")).toBeUndefined();
    expect(workspaceNameRefusal(new Error("x"), "beta")).toBeUndefined();
  });
});

it("the organization's name is 1 to 100 characters, all of them visible", () => {
  for (const ok of ["Acme Data", "株式会社", "😀".repeat(100), ` ${"a".repeat(100)} `])
    expect(organizationNameProblem(ok), ok).toBeUndefined();
  expect(organizationNameProblem(" ")).toBe("Enter a name.");
  expect(organizationNameProblem("a".repeat(101))).toBe("Use at most 100 characters.");
  for (const bad of ["a\tb", "a\u200bb", "a\u202eb"])
    expect(organizationNameProblem(bad)).toMatch(/^The name has a character that cannot be seen/);
});

it("a state has its word and colour; one this console does not know is shown as it is", () => {
  expect((["creating", "active", "deleted"] as const).map((s) => [stateWord(s), stateTone(s)])).toEqual([
    ["Being created", "k-badge--info"],
    ["Active", "k-badge--ok"],
    ["Deleted", "k-badge--warn"],
  ]);
  const later = "archived" as Workspace["state"];
  expect([stateWord(later), stateTone(later)]).toEqual(["archived", ""]);
});
