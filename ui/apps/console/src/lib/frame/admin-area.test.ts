// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The menu of the Admin area: one for the workspace and the installation, or two, by the number of workspaces.
import { describe, expect, it } from "vitest";
import { ORG_MENU, orgMenu } from "./admin.ts";
import { adminCurrent, adminEntries, adminLabel, adminMenu, type AdminPage } from "./admin-area.ts";
import { workspaceBase } from "./menu.ts";

const ADMIN = ["home", "access", "usage", "audit", "settings"];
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
    expect(ids(menu(false, false))).toEqual(["access", "usage", "audit", "settings"]);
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
    for (const org of [true, false]) expect(ids(menu(org, true))).toEqual(["access", "usage", "audit", "settings"]);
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
    expect(ids(menu(true, undefined))).toEqual(["access", "usage", "audit", "settings"]);
  });
});

it("names every entry", () => {
  for (const e of [...ORG_MENU, ...menu(true, false)]) expect(adminLabel(e.id), e.id).not.toBe("");
});

describe("the menu an Admin page is shown with", () => {
  const at = (over: Partial<AdminPage>) =>
    adminEntries({
      ws: "acme",
      only: undefined,
      ids: ADMIN,
      org: true,
      several: true,
      route: "/(app)/w/[ws]/audit",
      search: "",
      ...over,
    });
  it("is the workspace's Admin menu on a workspace's page", () => {
    expect(at({})).toEqual(menu(true, true));
    expect(at({ only: "acme", several: false })).toEqual(menu(true, false));
  });
  it("is the workspace's own menu for a person without its Admin area, and until the number of workspaces is known", () => {
    expect(at({ ids: ["home"], org: false })).toBeUndefined();
    expect(at({ several: undefined })).toBeUndefined();
  });
  it("is the organization's on its pages, or the one area where there is one workspace", () => {
    expect(at({ ws: undefined })).toEqual(orgMenu(true));
    expect(at({ ws: undefined, several: undefined })).toEqual(orgMenu(undefined));
    expect(at({ ws: undefined, only: "acme", several: false })).toEqual(menu(true, false));
  });
});
