// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { allowed, currentEntry, ORG_MENU, streamOf, WORKSPACE_MENU, workspaceBase } from "./menu";

describe("the workspace menu", () => {
  it("shows only what the capability report names, in menu order (X8)", () => {
    const ids = allowed(WORKSPACE_MENU, ["audit", "home", "sql", "unknown-entry"], (e) => e.id).map((e) => e.id);
    expect(ids).toEqual(["home", "sql", "audit"]);
  });
  it("shows nothing before the report arrives", () => {
    expect(allowed(WORKSPACE_MENU, undefined, (e) => e.id)).toEqual([]);
  });
  it("marks the entry a path is under", () => {
    const base = workspaceBase("acme");
    expect(currentEntry("/w/acme", base, WORKSPACE_MENU)).toBe("home");
    expect(currentEntry("/w/acme/", base, WORKSPACE_MENU)).toBe("home");
    expect(currentEntry("/w/acme/sql/f1", base, WORKSPACE_MENU)).toBe("sql");
    expect(currentEntry("/w/acme/sqlx", base, WORKSPACE_MENU)).toBeUndefined();
    expect(currentEntry("/w/other/sql", base, WORKSPACE_MENU)).toBeUndefined();
    expect(currentEntry("/w/acmeco/sql", base, WORKSPACE_MENU)).toBeUndefined();
  });
  it("encodes the workspace name in its base", () => {
    expect(workspaceBase("a b/c")).toBe("/w/a%20b%2Fc");
  });
});

describe("the organization menu", () => {
  it("marks the entry a path is under, and none at the organization root", () => {
    expect(currentEntry("/org/people", "/org", ORG_MENU)).toBe("people");
    expect(currentEntry("/org/people/p1", "/org", ORG_MENU)).toBe("people");
    expect(currentEntry("/org/service-principals/sp1/tokens", "/org", ORG_MENU)).toBe("service-principals");
    expect(currentEntry("/org", "/org", ORG_MENU)).toBeUndefined();
    expect(currentEntry("/organization/people", "/org", ORG_MENU)).toBeUndefined();
    expect(currentEntry("/me", "/org", ORG_MENU)).toBeUndefined();
  });
});

describe("the stream of an area", () => {
  it("is the workspace's, the organization's or the person's, each under its own key root", () => {
    expect(streamOf({ kind: "workspace", ws: "me" })).toEqual({ path: "/api/v1/w/me/events", keyRoot: ["w", "me"] });
    expect(streamOf({ kind: "org" })).toEqual({ path: "/api/v1/org/events", keyRoot: ["org"] });
    expect(streamOf({ kind: "me" })).toEqual({ path: "/api/v1/me/events", keyRoot: ["me"] });
  });
});
