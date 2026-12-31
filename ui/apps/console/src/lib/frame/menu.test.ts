// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import type { QueryClient } from "@tanstack/svelte-query";
import { describe, expect, it } from "vitest";
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  currentEntry,
  NEW_PAGES,
  flatPages,
  keyRootOf,
  newKinds,
  ON_PHONE,
  shownMenu,
  WORKSPACE_MENU,
  WORKSPACE_PAGES,
  workspaceBase,
} from "./menu";
import { NEW_MENU, newEntries, newPath, originOf, takenBy } from "./new";
import { ORG_MENU, orgLabel } from "./admin";

describe("the workspace menu", () => {
  it("shows only what the capability report names, in menu order (X8)", () => {
    const ids = shownMenu(["audit", "home", "sql", "unknown-entry"], false).map((e) => e.id);
    expect(ids).toEqual(["home", "sql", "admin"]);
  });
  it("shows nothing before the report arrives", () => {
    expect(shownMenu([])).toEqual([]);
    expect(newKinds(undefined)).toEqual([]);
  });
  it("opens an entry of several pages on the first one the person may see, and leaves it out without any", () => {
    const activity = (ids: string[]) => shownMenu(ids, false).find((e) => e.id === "activity");
    expect(activity(["queries", "alerts"])?.path).toBe("/queries");
    expect(activity(["monitoring", "alerts"])?.path).toBe("/alerts");
    expect(activity(["monitoring", "alerts"])?.pages?.map((p) => p.id)).toEqual(["alerts", "monitoring"]);
    expect(activity(["home"])).toBeUndefined();
    expect(shownMenu(["approvals"], false).map((e) => [e.id, e.path])).toEqual([["activity", "/approvals"]]);
  });
  it("gives everybody the requests under Activity, once they are served", () => {
    const find = (ids: string[], id: string, served = true) => shownMenu(ids, served).find((e) => e.id === id);
    expect(find(["home"], "activity")?.path).toBe("/access?tab=requests");
    expect(find(["home", "queries"], "activity")?.path).toBe("/queries");
    expect(find(["home", "approvals"], "activity")?.pages?.map((p) => p.id)).toEqual(["requests", "approvals"]);
    expect(find(["home", "access"], "admin")?.pages?.map((p) => p.id)).toEqual(["access"]);
    expect(find(["home"], "activity", false)).toBeUndefined();
    expect(find([], "activity")).toBeUndefined();
    expect(currentEntry("/w/acme/access", workspaceBase("acme"), shownMenu(["home"], true))).toBe("activity");
  });
  it("shows Settings to the people who have one of its pages, and to nobody else", () => {
    const admin = (ids: string[], org = false) => shownMenu(ids, false, org).find((e) => e.id === "admin");
    for (const id of ["access", "usage", "audit", "settings", "computes"])
      expect(admin(["home", id])?.path, id).toBe(`/${id}`);
    expect(admin(["home", "sql", "approvals"])).toBeUndefined();
    expect(admin(["home"], true)?.root).toBe("/org");
  });
  it("has the entries of a phone's bar in the menu", () => {
    for (const id of ON_PHONE)
      expect(
        WORKSPACE_MENU.some((e) => e.id === id),
        id,
      ).toBe(true);
  });
  it("marks the entry a path is under", () => {
    const base = workspaceBase("acme");
    expect(currentEntry("/w/acme", base, WORKSPACE_MENU)).toBe("home");
    expect(currentEntry("/w/acme/", base, WORKSPACE_MENU)).toBe("home");
    expect(currentEntry("/w/acme/sql/f1", base, WORKSPACE_MENU)).toBe("sql");
    for (const page of ["queries/q1", "alerts/new", "monitoring"])
      expect(currentEntry(`/w/acme/${page}`, base, WORKSPACE_MENU), page).toBe("activity");
    expect(currentEntry("/w/acme/approvals/p1", base, WORKSPACE_MENU)).toBe("activity");
    for (const page of ["access", "usage/budgets", "audit", "settings/tags", "computes/new"])
      expect(currentEntry(`/w/acme/${page}`, base, WORKSPACE_MENU), page).toBe("admin");
    const at = (search: string, entries = WORKSPACE_MENU) => currentEntry("/w/acme/access", base, entries, search);
    expect(at("?tab=requests")).toBe("activity");
    expect(at("?tab=people")).toBe("admin");
    expect(at("", shownMenu(["home"], true))).toBe("activity");
    for (const page of ["catalog/main", "files"])
      expect(currentEntry(`/w/acme/${page}`, base, WORKSPACE_MENU), page).toBe("data");
    expect(currentEntry("/w/acme/projects", base, WORKSPACE_MENU)).toBe("jobs");
    // Pipelines have no entry of their own yet, and are still found under Jobs.
    expect(currentEntry("/w/acme/pipelines/p1", base, shownMenu(["home", "jobs"]))).toBe("jobs");
    expect(currentEntry("/w/acme/sqlx", base, WORKSPACE_MENU)).toBeUndefined();
    expect(currentEntry("/w/other/sql", base, WORKSPACE_MENU)).toBeUndefined();
    expect(currentEntry("/w/acmeco/sql", base, WORKSPACE_MENU)).toBeUndefined();
  });
  it("encodes the workspace name in its base", () => {
    expect(workspaceBase("a b/c")).toBe("/w/a%20b%2Fc");
  });
});

describe("entries without a page in this build", () => {
  const routes = fileURLToPath(new URL("../../routes/(app)/w/[ws]", import.meta.url));
  const pages = new Set(
    readdirSync(routes, { withFileTypes: true })
      .filter((d) => d.isDirectory())
      .map((d) => d.name),
  );

  it("are hidden even when the capability report names them", () => {
    const all = flatPages(WORKSPACE_MENU).map((e) => e.id);
    expect(shownMenu(all).map((e) => e.id)).toEqual(["home", "data", "sql", "jobs", "dashboards", "activity", "admin"]);
    const created = newEntries(newKinds([...NEW_MENU.map((e) => e.create), "unknown"])).map((e) => e.path);
    expect(created.filter((p) => p !== "/catalog/__new-table")).toEqual([
      "/sql",
      "/dashboards?new=dashboard",
      "/catalog?new=catalog",
      "/catalog/__connect",
      "/jobs?new=job",
      "/alerts/new",
    ]);
    // Its page exists; the entry waits until the server loads a file into a table.
    expect(created.includes("/catalog/__new-table")).toBe(TABLE_LOADS_SERVED);
  });

  // The entries that stay hidden although their pages are here. Pipelines: the server cannot deploy one yet.
  const HIDDEN_UNTIL_SERVED = ["pipelines"];

  it("are exactly the ones whose route is missing, and those the server cannot fill yet", () => {
    // Requests are a tab of the Access page, not a page of their own.
    for (const e of flatPages(WORKSPACE_MENU).filter((e) => e.id !== "requests")) {
      const page = e.path === "" || pages.has(e.path.slice(1));
      expect(WORKSPACE_PAGES.has(e.id), e.id).toBe(page && !HIDDEN_UNTIL_SERVED.includes(e.id));
    }
    expect(HIDDEN_UNTIL_SERVED.filter((p) => !pages.has(p))).toEqual([]);
    expect(NEW_PAGES.has("job")).toBe(true);
  });
});

describe("+ New from an open object", () => {
  const entry = (create: string) => {
    const e = NEW_MENU.find((e) => e.create === create);
    if (!e) throw new Error(create);
    return e;
  };
  it("hands the schema to the page that takes it, encoded", () => {
    const into = "main.`sales & co`";
    expect(takenBy(entry("table"), { into })).toBe(into);
    expect(newPath(entry("table"), { into })).toBe(`/catalog/__new-table?into=${encodeURIComponent(into)}`);
  });
  it("starts from the open table, and from its schema when the object is no table", () => {
    const at = (path: string, kind?: string) =>
      originOf(
        { getQueryData: () => (kind ? { items: [{ kind }] } : undefined) } as unknown as QueryClient,
        "acme",
        new URL(path, "https://console.test"),
      );
    const table = "/w/acme/catalog/main/sales/orders";
    expect(at(table, "table")).toEqual({ from: "main.sales.orders", into: "main.sales" });
    expect(at(table, "view")).toEqual({ from: "main.sales.orders", into: "main.sales" });
    expect(at(table, "volume")).toEqual({ into: "main.sales" });
    expect(at(table)).toEqual({ into: "main.sales" });
    expect(at("/w/acme/catalog/main/sales", "schema")).toEqual({ into: "main.sales" });
    expect(at("/w/acme/catalog/main", "catalog")).toEqual({});
    expect(at("/w/acme/catalog/__new-table")).toEqual({});
    expect(at("/w/acme/sql")).toEqual({});
    expect(newPath(entry("query"), at(table, "table"))).toBe("/sql?from=main.sales.orders");
  });
  it("leaves the address alone when nothing is open, or the page takes nothing", () => {
    expect(newPath(entry("table"), {})).toBe("/catalog/__new-table");
    expect(newPath(entry("catalog"), { into: "main.sales" })).toBe("/catalog?new=catalog");
    expect(takenBy(entry("catalog"), { into: "main.sales" })).toBeUndefined();
  });
});

describe("the organization menu", () => {
  it("every entry of the Admin menu has a text of its own", () => {
    for (const { id } of ORG_MENU) expect(orgLabel(id)).not.toBe(id);
  });

  it("marks the entry a path is under, and Overview at the organization root", () => {
    expect(currentEntry("/org/people", "/org", ORG_MENU)).toBe("people");
    expect(currentEntry("/org/people/p1", "/org", ORG_MENU)).toBe("people");
    expect(currentEntry("/org/service-principals/sp1/tokens", "/org", ORG_MENU)).toBe("service-principals");
    expect(currentEntry("/org", "/org", ORG_MENU)).toBe("overview");
    expect(currentEntry("/organization/people", "/org", ORG_MENU)).toBeUndefined();
    expect(currentEntry("/me", "/org", ORG_MENU)).toBeUndefined();
  });
});

describe("the stream of an area", () => {
  it("is the workspace's, the organization's or the person's, each under its own key root", () => {
    expect(keyRootOf({ kind: "workspace", ws: "me" })).toEqual(["w", "me"]);
    expect(keyRootOf({ kind: "org" })).toEqual(["org"]);
    expect(keyRootOf({ kind: "me" })).toEqual(["me"]);
  });
});
