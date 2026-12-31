// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the settings: one for the workspace and the installation, or two, by the number of workspaces.
import { describe, expect, it } from "vitest";
import { ORG_MENU, orgMenu } from "./admin.ts";
import { adminCurrent, adminEntries, adminLabel, adminMenu, groupName } from "./admin-area.ts";
import { workspaceBase } from "./menu.ts";

const ADMIN = ["home", "computes", "access", "usage", "audit", "settings"];
const ids = (menu: readonly { id: string }[]) => menu.map((e) => e.id);
const menu = (org: boolean, several: boolean | undefined, pages: readonly string[] | undefined = ADMIN) =>
  adminMenu({ ws: "acme", ids: pages, org, several });

describe("the Admin area with one workspace", () => {
  it("holds the workspace's pages and the installation's, each page once", () => {
    const all = ids(menu(true, false));
    expect(new Set(all).size).toBe(all.length);
    for (const e of [...ids(orgMenu(false)), "access", "usage", "audit", "settings"]) expect(all).toContain(e);
    expect(all).not.toContain("workspaces");
  });
  it("shows a workspace admin who does not administer the organization the workspace's pages only", () => {
    expect(ids(menu(false, false))).toEqual(["access", "computes", "usage", "audit", "settings"]);
  });
  it("shows a member who administers the organization only the installation's pages", () => {
    const only = menu(true, false, ["home"]);
    expect(ids(only)).not.toContain("access");
    expect(only.every((e) => e.root === "/org")).toBe(true);
  });
  it("is empty for a member", () => {
    expect(menu(false, false, ["home"])).toEqual([]);
  });
  it("marks a page both sides have on either address", () => {
    const base = workspaceBase("acme");
    for (const page of ["audit", "settings"])
      for (const root of [base, "/org"]) expect(adminCurrent(menu(true, false), `${root}/${page}`)).toBe(page);
    expect(adminCurrent(menu(true, false), "/org/people/p1")).toBe("people");
    expect(adminCurrent(menu(true, false), `${base}/sql`)).toBeUndefined();
  });
});

describe("the Admin area with several workspaces", () => {
  it("holds the workspace's own pages, for everybody who may see them", () => {
    for (const org of [true, false])
      expect(ids(menu(org, true))).toEqual(["access", "computes", "usage", "audit", "settings"]);
  });
  it("marks the organization's entry a path is under, and Overview at its root", () => {
    const org = orgMenu(true);
    expect(adminCurrent(org, "/org/people")).toBe("people");
    expect(adminCurrent(org, "/org/people/p1")).toBe("people");
    expect(adminCurrent(org, "/org/service-principals/sp1/tokens")).toBe("service-principals");
    expect(adminCurrent(org, "/org")).toBe("overview");
    for (const path of ["/organization/people", "/me"]) expect(adminCurrent(org, path), path).toBeUndefined();
  });
  it("leaves the workspaces to the organization's area", () => {
    expect(ids(orgMenu(true))).toContain("workspaces");
    expect(ids(orgMenu(false))).not.toContain("workspaces");
  });
  it("adds no page of the installation while the number of workspaces is not known", () => {
    expect(ids(menu(true, undefined))).toEqual(["access", "computes", "usage", "audit", "settings"]);
  });
});

it("names every entry", () => {
  for (const e of [...ORG_MENU, ...menu(true, false)]) expect(adminLabel(e.id), e.id).not.toBe("");
});

describe("the menu a page of the settings is shown with", () => {
  const at = (ws: string | undefined, several: boolean | undefined) =>
    adminEntries({ ws, ids: ADMIN, org: true, several });
  it("is the workspace's, with the installation's pages where there is one workspace", () => {
    expect(at("acme", true)).toEqual(menu(true, true));
    expect(at("acme", false)).toEqual(menu(true, false));
  });
  it("is the organization's on its own pages, each once, in the same groups", () => {
    expect(new Set(ids(at(undefined, true)))).toEqual(new Set(ids(orgMenu(true))));
    expect(at(undefined, true)).toHaveLength(orgMenu(true).length);
    expect(ids(at(undefined, undefined))).not.toContain("workspaces");
    expect(at(undefined, true).every((e) => e.root === "/org" && groupName(e.group))).toBe(true);
  });
  it("is empty for a person without a workspace who does not administer the organization", () => {
    for (const several of [true, false, undefined])
      expect(adminEntries({ ws: undefined, ids: undefined, org: false, several })).toEqual([]);
  });
});
