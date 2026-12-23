// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  allowed,
  currentEntry,
  NEW_MENU,
  NEW_PAGES,
  keyRootOf,
  WORKSPACE_MENU,
  WORKSPACE_PAGES,
  withPages,
  workspaceBase,
} from "./menu";
import { ORG_MENU, orgLabel } from "./admin";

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

describe("entries without a page in this build", () => {
  const routes = fileURLToPath(new URL("../../routes/(app)/w/[ws]", import.meta.url));
  const pages = new Set(
    readdirSync(routes, { withFileTypes: true })
      .filter((d) => d.isDirectory())
      .map((d) => d.name),
  );

  it("are hidden even when the capability report names them", () => {
    const all = WORKSPACE_MENU.map((e) => e.id);
    const shown = withPages(
      allowed(WORKSPACE_MENU, all, (e) => e.id),
      WORKSPACE_PAGES,
      (e) => e.id,
    ).map((e) => e.id);
    expect(shown).toEqual([
      "home",
      "catalog",
      "sql",
      "dashboards",
      "alerts",
      "computes",
      "queries",
      "monitoring",
      "access",
      "approvals",
      "audit",
      "usage",
      "settings",
    ]);
    const created = withPages(NEW_MENU, NEW_PAGES, (e) => e.create).map((e) => e.path);
    expect(created.filter((p) => p !== "/catalog/__new-table")).toEqual([
      "/sql",
      "/computes/new",
      "/catalog/__connect",
    ]);
    // Its page exists; the entry waits until the server loads a file into a table.
    expect(created.includes("/catalog/__new-table")).toBe(TABLE_LOADS_SERVED);
  });

  // The entries that stay hidden although their pages are here. Jobs: the pinned engine cannot run a job's SQL task;
  // row CN-E1, which moves the pin, removes it. Files: no server route makes a volume yet, so the page would be empty.
  const HIDDEN_UNTIL_SERVED = ["jobs", "files"];

  it("are exactly the ones whose route is missing, and those the server cannot fill yet", () => {
    for (const e of WORKSPACE_MENU) {
      const page = e.path === "" || pages.has(e.path.slice(1));
      expect(WORKSPACE_PAGES.has(e.id), e.id).toBe(page && !HIDDEN_UNTIL_SERVED.includes(e.id));
    }
    expect(HIDDEN_UNTIL_SERVED.filter((p) => !pages.has(p))).toEqual([]);
    expect(NEW_PAGES.has("job")).toBe(false);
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
    expect(keyRootOf({ kind: "org", menu: ORG_MENU, label: orgLabel })).toEqual(["org"]);
    expect(keyRootOf({ kind: "me" })).toEqual(["me"]);
  });
});
