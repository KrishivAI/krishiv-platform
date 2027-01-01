// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  ariaSort,
  choose,
  isShown,
  NOT_CHOSEN,
  parseChosen,
  parseSort,
  pressed,
  sortable,
  sortRows,
  sortSearch,
  storedChoice,
  type Column,
} from "./table.ts";

interface Row {
  name: string;
  size?: number;
}
const NAME: Column<Row> = { id: "name", name: "Name", value: (r) => r.name, show: "always" };
const SIZE: Column<Row> = { id: "size", name: "Size", value: (r) => r.size, highFirst: true, serverSort: true };
const OWNER: Column<Row> = { id: "owner", name: "Owner", show: "optional" };
const COLUMNS = [NAME, SIZE, OWNER];
const ALL = { complete: true, server: false };
const PAGED = { complete: false, server: false };
const SERVER = { complete: false, server: true };
const names = (rows: Row[]) => rows.map((r) => r.name);

describe("sortable", () => {
  it("sorts in the browser only when every row is here", () => {
    expect(COLUMNS.map((c) => sortable(c, ALL))).toEqual([true, true, false]);
    expect(COLUMNS.map((c) => sortable(c, PAGED))).toEqual([false, false, false]);
  });
  it("leaves it to the server for the columns the server knows", () => {
    expect(COLUMNS.map((c) => sortable(c, SERVER))).toEqual([false, true, false]);
  });
});

describe("the sort in the address", () => {
  const parse = (q: string, loaded = ALL) => parseSort(new URLSearchParams(q), COLUMNS, loaded);
  it("reads a column and its direction", () => {
    expect(parse("sort=name")).toEqual({ id: "name", desc: false });
    expect(parse("sort=-size")).toEqual({ id: "size", desc: true });
  });
  it("ignores what the table cannot sort by", () => {
    for (const q of ["", "sort=", "sort=-", "sort=owner", "sort=nothing", "sort=--name"])
      expect(parse(q)).toBeUndefined();
    expect(parse("sort=name", PAGED)).toBeUndefined();
  });
  it("keeps the rest of the address, and leaves the table's own order out", () => {
    const at = new URLSearchParams("person=me&sort=name");
    expect(sortSearch(at, { id: "size", desc: true })).toBe("?person=me&sort=-size");
    expect(sortSearch(at, { id: "name", desc: false }, { id: "name", desc: false })).toBe("?person=me");
    expect(sortSearch(new URLSearchParams("sort=name"), undefined)).toBe("");
    expect(at.toString()).toBe("person=me&sort=name");
  });
});

describe("a press on a header", () => {
  it("starts in the column's first direction, then turns around", () => {
    expect(pressed(NAME, undefined)).toEqual({ id: "name", desc: false });
    expect(pressed(SIZE, { id: "name", desc: false })).toEqual({ id: "size", desc: true });
    expect(pressed(SIZE, { id: "size", desc: true })).toEqual({ id: "size", desc: false });
  });
  it("is announced on sortable columns only", () => {
    const sort = { id: "size", desc: true };
    expect(ariaSort("size", sort, true)).toBe("descending");
    expect(ariaSort("size", { id: "size", desc: false }, true)).toBe("ascending");
    expect(ariaSort("name", sort, true)).toBe("none");
    expect(ariaSort("size", sort, false)).toBeUndefined();
  });
});

describe("sortRows", () => {
  const rows: Row[] = [
    { name: "run 10", size: 5 },
    { name: "Run 9" },
    { name: "äpfel", size: 0 },
    { name: "zeta", size: Number.NaN },
    { name: "beta", size: 5 },
  ];
  it("orders names as people read them", () => {
    expect(names(sortRows(rows, NAME, false, "en"))).toEqual(["äpfel", "beta", "Run 9", "run 10", "zeta"]);
  });
  it("puts missing values last in both directions, and keeps equal rows in their order", () => {
    expect(names(sortRows(rows, SIZE, false, "en"))).toEqual(["äpfel", "run 10", "beta", "Run 9", "zeta"]);
    expect(names(sortRows(rows, SIZE, true, "en"))).toEqual(["run 10", "beta", "äpfel", "Run 9", "zeta"]);
  });
  it("returns a new list and leaves the rows as they came without a column to sort by", () => {
    const same = sortRows(rows, undefined, false, "en");
    expect(same).toEqual(rows);
    expect(same).not.toBe(rows);
  });
});

describe("chosen columns", () => {
  const shown = (c = NOT_CHOSEN) => COLUMNS.filter((x) => isShown(x, c)).map((x) => x.id);
  it("hides optional columns until they are chosen", () => {
    expect(shown()).toEqual(["name", "size"]);
    expect(shown(choose(OWNER, true, NOT_CHOSEN))).toEqual(["name", "size", "owner"]);
    expect(shown(choose(SIZE, false, NOT_CHOSEN))).toEqual(["name"]);
  });
  it("goes back to no choice, and never hides a column that always shows", () => {
    expect(choose(SIZE, true, choose(SIZE, false, NOT_CHOSEN))).toEqual(NOT_CHOSEN);
    expect(choose(OWNER, false, choose(OWNER, true, NOT_CHOSEN))).toEqual(NOT_CHOSEN);
    expect(choose(NAME, false, NOT_CHOSEN)).toEqual(NOT_CHOSEN);
    expect(shown({ shown: [], hidden: ["name"] })).toContain("name");
  });
  it("reads back what was stored, and takes anything else as no choice", () => {
    const c = choose(OWNER, true, choose(SIZE, false, NOT_CHOSEN));
    expect(parseChosen(storedChoice(c))).toEqual(c);
    expect(storedChoice(NOT_CHOSEN)).toBeNull();
    for (const bad of [null, "", "{", "3", "null", '{"shown":1,"hidden":[2]}'])
      expect(parseChosen(bad)).toEqual(NOT_CHOSEN);
  });
});
