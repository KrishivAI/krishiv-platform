// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { filterByName, nameProblem, nameRefusal } from "./model";

const sp = (name: string) => ({ id: name, name, deactivated: false, version: 1, created_at: "2026-11-28T12:00:00Z" });

describe("filterByName", () => {
  it("keeps the names that hold the text, in any case; an empty search keeps all", () => {
    const all = [sp("ci-deploy"), sp("superset")];
    expect(filterByName(all, "  CI ").map((s) => s.name)).toEqual(["ci-deploy"]);
    expect(filterByName(all, "  ")).toEqual(all);
  });
});

describe("a name", () => {
  it("is required", () => {
    expect(nameProblem("  ")).toBe("Give the service principal a name.");
    expect(nameProblem("ci")).toBeUndefined();
  });

  it("refused with a 409 is another's; any other error is the server's to say", () => {
    expect(nameRefusal(new ApiError(409, undefined, undefined), "ci")).toBe(
      "There is already a service principal named ci. Pick another name.",
    );
    expect(nameRefusal(new ApiError(400, undefined, undefined), "ci")).toBeUndefined();
    expect(nameRefusal(new Error("offline"), "ci")).toBeUndefined();
  });
});
