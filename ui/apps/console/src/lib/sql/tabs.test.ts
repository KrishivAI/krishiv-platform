// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  CLOSED_KEPT,
  closeTab,
  DRAFT,
  indexAfterKey,
  MAX_TABS,
  openTab,
  parseTabs,
  pushClosed,
  renameTab,
  reopen,
  storeTabs,
} from "./tabs.ts";

describe("opening a tab", () => {
  it("adds a file at the end and leaves an open one where it is", () => {
    expect(openTab(["a.sql"], "b.sql")).toEqual(["a.sql", "b.sql"]);
    expect(openTab(["a.sql", "b.sql"], "a.sql")).toEqual(["a.sql", "b.sql"]);
    expect(openTab([], DRAFT)).toEqual([DRAFT]);
  });

  it("drops the oldest other tab past the limit", () => {
    const full = Array.from({ length: MAX_TABS }, (_, i) => `q${i}.sql`);
    const after = openTab(full, "new.sql");
    expect(after).toHaveLength(MAX_TABS);
    expect(after[0]).toBe("q1.sql");
    expect(after.at(-1)).toBe("new.sql");
  });
});

describe("closing a tab", () => {
  it("goes to the right neighbour, else the left one", () => {
    expect(closeTab(["a", "b", "c"], "b", "b")).toEqual({ tabs: ["a", "c"], next: "c" });
    expect(closeTab(["a", "b", "c"], "c", "c")).toEqual({ tabs: ["a", "b"], next: "b" });
  });

  it("keeps the active tab when another one closes", () => {
    expect(closeTab(["a", "b", "c"], "a", "c")).toEqual({ tabs: ["b", "c"], next: "c" });
  });

  it("leaves a new query when the last tab closes", () => {
    expect(closeTab(["a"], "a", "a")).toEqual({ tabs: [DRAFT], next: DRAFT });
  });

  it("ignores a tab that is not open", () => {
    expect(closeTab(["a"], "z", "a")).toEqual({ tabs: ["a"], next: "a" });
  });
});

describe("renaming a tab", () => {
  it("follows a draft's first save and a copy, in place", () => {
    expect(renameTab(["a", DRAFT, "c"], DRAFT, "Untitled.sql")).toEqual(["a", "Untitled.sql", "c"]);
    expect(renameTab(["x.sql"], "x.sql", "x (copy).sql")).toEqual(["x (copy).sql"]);
  });

  it("merges into a tab that already shows the new path", () => {
    expect(renameTab(["n.sql", DRAFT], DRAFT, "n.sql")).toEqual(["n.sql"]);
  });

  it("changes nothing for a tab that is not open", () => {
    expect(renameTab(["a"], DRAFT, "b")).toEqual(["a"]);
  });
});

describe("closed tabs", () => {
  it("come back newest first, skipping ones open again", () => {
    let closed: string[] = [];
    closed = pushClosed(closed, "a");
    closed = pushClosed(closed, "b");
    expect(reopen(closed, ["x"])).toEqual({ path: "b", closed: ["a"] });
    expect(reopen(["a", "b"], ["b"])).toEqual({ path: "a", closed: [] });
    expect(reopen(["a"], ["a"])).toEqual({ path: undefined, closed: [] });
  });

  it("keep the newest few, once each", () => {
    let closed: string[] = [];
    for (let i = 0; i < CLOSED_KEPT + 3; i++) closed = pushClosed(closed, `q${i}`);
    closed = pushClosed(closed, `q${CLOSED_KEPT + 1}`);
    expect(closed).toHaveLength(CLOSED_KEPT);
    expect(closed.at(-1)).toBe(`q${CLOSED_KEPT + 1}`);
    expect(closed.filter((p) => p === `q${CLOSED_KEPT + 1}`)).toHaveLength(1);
  });
});

describe("remembered tabs", () => {
  it("read back what was stored", () => {
    const tabs = ["query:a", DRAFT, "query:f_b"];
    expect(parseTabs(storeTabs(tabs, "query:f_b"))).toEqual({ tabs, active: "query:f_b" });
    expect(parseTabs(storeTabs(tabs, DRAFT))).toEqual({ tabs, active: DRAFT });
  });

  it("drop what is no saved query, repeats, and anything past the limit", () => {
    const many = Array.from({ length: MAX_TABS + 5 }, (_, i) => `query:q${i}`);
    const odd = JSON.stringify({
      tabs: ["query:a", "query:a", "late devices.sql", "../x", 3, null, ".versions/v"],
      active: "../x",
    });
    expect(parseTabs(odd)).toEqual({ tabs: ["query:a"], active: undefined });
    expect(parseTabs(storeTabs(many, `query:q${MAX_TABS + 2}`))).toEqual({
      tabs: many.slice(0, MAX_TABS),
      active: undefined,
    });
  });

  it("read nothing from junk", () => {
    const none = { tabs: [], active: undefined };
    expect(parseTabs(null)).toEqual(none);
    expect(parseTabs("{")).toEqual(none);
    expect(parseTabs("null")).toEqual(none);
    expect(parseTabs('["query:a"]')).toEqual(none);
    expect(parseTabs('{"tabs":1}')).toEqual(none);
  });
});

describe("tab keys", () => {
  it("wrap with the arrows and jump with Home and End", () => {
    expect(indexAfterKey(0, 3, "ArrowRight")).toBe(1);
    expect(indexAfterKey(2, 3, "ArrowRight")).toBe(0);
    expect(indexAfterKey(0, 3, "ArrowLeft")).toBe(2);
    expect(indexAfterKey(1, 3, "Home")).toBe(0);
    expect(indexAfterKey(1, 3, "End")).toBe(2);
    expect(indexAfterKey(1, 3, "a")).toBeNull();
    expect(indexAfterKey(0, 0, "ArrowRight")).toBeNull();
  });
});
