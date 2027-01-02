// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { WORKSPACE_PAGES } from "#lib/frame/menu.ts";
import { activityPages, activityTabs, asked, filtersOn, opened, type ActivityTab } from "./tabs.ts";

const of = (search: string) => new URLSearchParams(search);
const on = (tab: ActivityTab, search: string) => filtersOn(tab, of(search), asked(tab, of(search), true));

describe("the tabs of Activity", () => {
  const ids = (menu: string[] | undefined, requests = true) =>
    activityTabs(activityPages(menu, requests)).map((t) => t.id);
  it("are those the report names, with all of them first", () => {
    expect(ids(["queries", "alerts", "monitoring"])).toEqual(["activity", "queries", "alerts", "requests"]);
    // Runs come with the Jobs page.
    const runs = WORKSPACE_PAGES.has("jobs") ? ["runs"] : [];
    expect(ids(undefined)).toEqual(["activity", "queries", ...runs, "alerts", "requests"]);
  });
  it("have no page of all where there is one kind only", () => {
    expect(ids(["queries"], false)).toEqual(["queries"]);
    expect(ids(["home"])).toEqual(["requests"]);
    expect(ids(["monitoring"], false)).toEqual([]);
  });
});

describe("what an address asks for", () => {
  it("is everybody's queries of 30 days, or the person's own where they may see no others", () => {
    expect(asked("queries", of(""), true).queries).toMatchObject({ person: "everyone", time: "30d", status: "" });
    expect(asked("queries", of("person=everyone"), false).queries.person).toBe("me");
    expect(asked("queries", of("person=me&status=failed&time=1h"), true).queries).toMatchObject({
      person: "me",
      status: "failed",
      time: "1h",
    });
  });
  it("passes over a value the server does not know, and another tab's filters", () => {
    expect(asked("runs", of("state=lost&trigger=cron"), true).run).toEqual({ trigger: "cron" });
    expect(asked("activity", of("status=failed&state=failed&owner=me"), true)).toMatchObject({
      queries: { status: "" },
      run: {},
      mine: false,
    });
  });
  it("names the filters that are on", () => {
    expect(on("queries", "")).toEqual([]);
    expect(on("queries", "person=everyone&time=30d")).toEqual([]);
    expect(on("queries", "status=failed&compute=etl&person=me")).toEqual(["person", "status", "compute"]);
    expect(on("runs", "state=failed")).toEqual(["state"]);
    expect(on("alerts", "owner=me")).toEqual(["owner"]);
    expect(on("activity", "owner=me&status=failed")).toEqual([]);
  });
  it("names the row that is open", () => {
    expect(opened(of("open=query:a:b"))).toEqual({ kind: "query", id: "a:b" });
    expect(opened(of("open=run:a"))).toBeUndefined();
    expect(opened(of("open=query"))).toBeUndefined();
  });
});
