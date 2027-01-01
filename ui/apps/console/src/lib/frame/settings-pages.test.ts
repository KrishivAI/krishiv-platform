// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { overviewPath, settingsPages } from "./settings-pages.ts";

const ALL = ["home", "computes", "access", "usage", "audit", "settings"];
const of = (org: boolean, several: boolean | undefined, ids: readonly string[] | undefined = ALL, ws?: string) =>
  settingsPages({ ws: ws ?? "acme", ids, org, several });
const paths = (pages: readonly { path: string }[]) => pages.map((p) => p.path);

describe("the pages of the settings", () => {
  it("are those of the organization and of the workspace for who administers both, each once", () => {
    const pages = of(true, false);
    expect(paths(pages.access)).toEqual(["/org/people", "/org/service-principals", "/org/sign-in"]);
    expect(paths(pages.running)).toEqual(["/w/acme/computes", "/w/acme/usage", "/w/acme/audit", "/org/system"]);
    const all = paths([...pages.access, ...pages.running, ...pages.more]);
    expect(new Set(all).size).toBe(all.length);
    expect(all).toContain("/w/acme/settings/general");
    expect(all).not.toContain("/org/workspaces");
    expect(all).toContain("/org/mail");
  });
  it("are the workspace's own for who administers only that", () => {
    const pages = of(false, false);
    expect(paths(pages.access)).toEqual(["/w/acme/access"]);
    expect(paths(pages.running)).toEqual(["/w/acme/computes", "/w/acme/usage", "/w/acme/audit"]);
    for (const path of paths(pages.more)) expect(path).toMatch(/^\/w\/acme\/settings\//);
  });
  it("are the computes for a member, and none where the server names no page", () => {
    const member = of(false, false, ["home", "computes"]);
    expect([member.access.length, paths(member.running), member.more.length]).toEqual([0, ["/w/acme/computes"], 0]);
    const none = of(false, false, ["home"]);
    expect([...none.access, ...none.running, ...none.more]).toEqual([]);
  });
  it("have the workspaces, and the organization's own audit log, only where there are several", () => {
    const more = (several: boolean | undefined) => paths(of(true, several).more);
    expect(more(true)).toEqual(expect.arrayContaining(["/org/workspaces", "/org/audit"]));
    for (const several of [false, undefined]) {
      expect(more(several)).not.toContain("/org/workspaces");
      expect(more(several)).not.toContain("/org/audit");
    }
  });
  it("have the organization's own settings where no tab of the workspace's leads there", () => {
    const has = (several: boolean, ids: readonly string[]) =>
      paths(of(true, several, ids).more).includes("/org/settings");
    expect([has(true, ALL), has(false, ["home"]), has(false, ALL)]).toEqual([true, true, false]);
    // A server without the report of what the person may open: the general settings show no tabs.
    const unsaid = settingsPages({ ws: "acme", ids: undefined, org: true, several: false });
    const all = paths([...unsaid.access, ...unsaid.running, ...unsaid.more]);
    expect(all).toContain("/w/acme/settings/general");
    expect(all.filter((p) => p === "/org/settings")).toHaveLength(1);
    expect(new Set(all).size).toBe(all.length);
    expect(paths(of(false, true).more)).not.toContain("/org/settings");
  });
  it("open the organization's audit log for an administrator who may not see the workspace's", () => {
    expect(paths(of(true, true, ["home"]).running)).toEqual(["/org/audit", "/org/system"]);
  });
  it("have the feature flags only where the server has one, for who administers the organization", () => {
    const has = (org: boolean, flags?: boolean) =>
      paths(settingsPages({ ws: "acme", ids: ALL, org, several: false, flags }).more).includes("/org/flags");
    expect([has(true, true), has(true, false), has(true), has(false, true)]).toEqual([true, false, false, false]);
  });
  it("are the organization's only where there is no workspace", () => {
    const pages = settingsPages({ ws: undefined, ids: undefined, org: true, several: false });
    for (const path of paths([...pages.access, ...pages.running, ...pages.more])) expect(path).toMatch(/^\/org/);
  });
  it("are none for a person without a workspace who does not administer the organization", () => {
    for (const several of [true, false, undefined]) {
      const none = settingsPages({ ws: undefined, ids: undefined, org: false, several });
      expect([...none.access, ...none.running, ...none.more]).toEqual([]);
    }
  });
  it("leave out what is a tab or a part of another page", () => {
    const pages = of(true, true);
    const all = paths([...pages.access, ...pages.running, ...pages.more]);
    for (const gone of ["/org", "/org/teams", "/w/acme/settings/compute-policies"]) expect(all).not.toContain(gone);
    // People is named above: this one is about what they can reach.
    expect(pages.more.find((p) => p.id === "access")?.path).toBe("/w/acme/access?tab=reach");
  });
  it("all have a name", () => {
    const pages = of(true, true);
    for (const p of [...pages.access, ...pages.running, ...pages.more]) expect(p.label, p.id).not.toBe("");
  });
  it("are under the workspace's address, encoded", () => {
    expect(overviewPath("a b")).toBe("/w/a%20b/settings");
  });
});
