// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { problems } from "./check.ts";
import {
  addPanel,
  addVariable,
  blankDocument,
  nameOf,
  patchPanel,
  patchVariable,
  place,
  removePanel,
  removeVariable,
  same,
  variablesOf,
  showable,
  vizAs,
  type Raw,
} from "./edit.ts";
import { merge } from "./merge.ts";

const panel = (id: string, x: number, y: number, w = 4, h = 4, more: Raw = {}): Raw => ({
  id,
  title: id,
  grid: { x, y, w, h },
  source: { type: "sql", sql: "SELECT 1" },
  viz: { type: "table" },
  ...more,
});
const doc = (panels: Raw[], more: Raw = {}): Raw => ({ ...blankDocument("Sales"), panels, ...more });
const grids = (d: Raw) =>
  (d.panels as { id: string; grid: Record<string, number> }[]).map(
    ({ id, grid: g }) => `${id} ${g.x},${g.y} ${g.w}x${g.h}`,
  );

describe("the document", () => {
  it("is taken by the server's rules when it is new", () => {
    expect(problems(blankDocument("Sales"))).toEqual([]);
  });

  it("compares a field left out with null, and lists by order", () => {
    expect(same({ a: null, b: [1, { c: 2 }] }, { b: [1, { c: 2 }] })).toBe(true);
    expect(same({ b: [1, 2] }, { b: [2, 1] })).toBe(false);
    expect(same([], {})).toBe(false);
  });

  it("makes a name from a title", () => {
    expect(nameOf("Sales, 2026")).toBe("sales_2026");
    expect(nameOf("  24h Érrors! ")).toBe("h_errors");
    expect(nameOf("売上")).toBe("");
    expect(nameOf("a".repeat(80))).toHaveLength(64);
  });

  it("keeps what it does not know of a panel", () => {
    const d = patchPanel(doc([panel("a", 0, 0, 4, 4, { note: "kept" })]), "a", { title: "New" });
    expect(d.panels).toEqual([panel("a", 0, 0, 4, 4, { note: "kept", title: "New" })]);
  });
});

describe("places", () => {
  it("pushes the panels under a moved one down, and those under them", () => {
    const d = place(doc([panel("a", 0, 0), panel("b", 4, 0), panel("c", 4, 4)]), "a", { x: 4, y: 0, w: 4, h: 4 });
    expect(grids(d)).toEqual(["a 4,0 4x4", "b 4,4 4x4", "c 4,8 4x4"]);
  });

  it("leaves a gap, and keeps a panel inside the columns", () => {
    const d = place(doc([panel("a", 0, 0), panel("b", 0, 9)]), "a", { x: 11, y: -2, w: 4, h: 0 });
    expect(grids(d)).toEqual(["a 8,0 4x1", "b 0,9 4x4"]);
  });

  it("does not move past the last row", () => {
    const d = doc([panel("a", 0, 0), panel("b", 0, 996)]);
    expect(place(d, "a", { x: 0, y: 994, w: 4, h: 4 })).toBe(d);
  });

  it("keeps a grid field it does not know, on the panel moved and on those pushed", () => {
    const d = doc([panel("a", 0, 0), { ...panel("b", 4, 0), grid: { x: 4, y: 0, w: 4, h: 4, pinned: true } }]);
    const moved = place(d, "a", { x: 4, y: 0, w: 4, h: 4 });
    expect((moved.panels as Raw[])[1]?.grid).toEqual({ x: 4, y: 4, w: 4, h: 4, pinned: true });
    const kept = place(d, "a", { x: 0, y: 4, w: 4, h: 4 });
    expect((kept.panels as Raw[])[1]).toBe((d.panels as Raw[])[1]);
  });

  it("adds a panel at the first free place, with an id of its own", () => {
    const one = addPanel(doc([panel("panel_1", 0, 0, 6, 5)]), {
      title: "",
      source: { type: "sql", sql: "" },
      viz: { type: "table" },
    });
    expect(one.id).toBe("panel_2");
    expect(grids(one.doc)).toEqual(["panel_1 0,0 6x5", "panel_2 6,0 6x5"]);
    const two = addPanel(one.doc, { title: "", source: { type: "none" }, viz: { type: "text", markdown: "x" } });
    expect(grids(two.doc)[2]).toBe("panel_3 0,5 6x2");
    expect(grids(removePanel(two.doc, "panel_1"))).toEqual(["panel_2 6,0 6x5", "panel_3 0,5 6x2"]);
  });
});

describe("another form", () => {
  const columns = [
    { name: "day", type: "date", nullable: true },
    { name: "total", type: "decimal(18,2)", nullable: true },
  ];
  it("carries the fields over, and guesses the rest from the columns", () => {
    expect(vizAs("line", { type: "table" }, columns)).toEqual({ type: "line", x: "day", y: ["total"] });
    expect(vizAs("bar", { type: "number", value: "amount" }, columns)).toEqual({
      type: "bar",
      x: "day",
      y: ["amount"],
    });
    const ids = [{ name: "order_id", type: "bigint", nullable: false }, ...columns];
    expect(vizAs("number", { type: "table" }, ids)).toEqual({ type: "number", value: "total" });
    expect(vizAs("number", { type: "table" }, ids.slice(0, 1))).toEqual({ type: "number", value: "order_id" });
    expect(vizAs("number", { type: "line", x: "day", y: ["a", "b"] }, columns)).toEqual({ type: "number", value: "a" });
    expect(vizAs("bar", { type: "table" }, [])).toEqual({ type: "bar", x: "", y: [] });
    // Two numbers and nothing else: the one that is not shown goes across.
    const numbers = ["order_id", "amount"].map((name) => ({ name, type: "bigint", nullable: false }));
    expect(vizAs("bar", { type: "number", value: "order_id" }, numbers)).toEqual({
      type: "bar",
      x: "amount",
      y: ["order_id"],
    });
    expect(vizAs("bar", { type: "table" }, numbers)).toEqual({ type: "bar", x: "order_id", y: ["amount"] });
  });
  it("shows no column whose name finds another one", () => {
    const joined = [
      { name: "id", type: "string", nullable: false },
      { name: "id", type: "bigint", nullable: false },
      { name: "Total", type: "bigint", nullable: false },
      { name: "total", type: "bigint", nullable: false },
    ];
    expect(showable(joined)).toEqual([joined[0], joined[2], joined[3]]);
    expect(vizAs("number", { type: "table" }, joined.slice(0, 2))).toEqual({ type: "number", value: "" });
  });
});

describe("problems", () => {
  it("names each with its panel or filter", () => {
    const d = doc(
      [
        panel("a", 0, 0, 4, 4, { source: { type: "saved_query", name: "" }, viz: { type: "line", x: "", y: [] } }),
        panel("b", 4, 0, 4, 4, { source: { type: "sql", sql: " " }, viz: { type: "number", value: "" } }),
      ],
      {
        title: " ",
        time_range: "last_week",
        variables: [
          { name: "time_to", label: "", kind: { type: "text" } },
          { name: "region", label: "", kind: { type: "list", values: ["eu"] }, default: "us" },
          { name: "region", label: "", kind: { type: "list", values: [] } },
          { name: "1x", label: "", kind: { type: "query", saved_query: "" } },
        ],
      },
    );
    expect(problems(d).map((p) => [p.what, p.panel ?? p.variable ?? ""].join(" ").trim())).toEqual([
      "title",
      "range",
      "query a",
      "across a",
      "series a",
      "sql b",
      "value b",
      "reserved 0",
      "default 1",
      "taken 2",
      "values 2",
      "name 3",
      "query 3",
    ]);
  });

  it("names a panel over another, as a merge that could not fit them leaves it", () => {
    const tall = (id: string) => panel(id, 8, 0, 4, 600);
    const d = merge(
      doc([panel("a", 0, 0, 4, 600), panel("b", 4, 0, 4, 600)]),
      doc([tall("a"), panel("b", 4, 0, 4, 600)]),
      doc([panel("a", 0, 0, 4, 600), tall("b")]),
    ).doc;
    expect(problems(d).map((p) => `${p.what} ${p.panel ?? ""}`)).toEqual(["place b"]);
  });
});

describe("merge", () => {
  const base = doc([panel("a", 0, 0), panel("b", 4, 0)], { refresh: "off" });

  it("takes each side's own changes", () => {
    const mine = patchPanel(base, "a", { title: "Mine" });
    const theirs = { ...patchPanel(base, "b", { title: "Theirs" }), refresh: "one_hour" };
    const { doc: d, clashes } = merge(base, mine, theirs);
    expect(clashes).toEqual([]);
    expect(d.refresh).toBe("one_hour");
    expect((d.panels as Raw[]).map((p) => p.title)).toEqual(["Mine", "Theirs"]);
  });

  it("keeps mine where both changed, and names it", () => {
    const { doc: d, clashes } = merge(
      base,
      { ...patchPanel(base, "a", { title: "Mine" }), title: "M" },
      { ...patchPanel(base, "a", { title: "Theirs" }), title: "T" },
    );
    expect(d.title).toBe("M");
    expect(clashes).toEqual([
      { kind: "setting", name: "title" },
      { kind: "panel", name: "Mine" },
    ]);
  });

  it("removes what one removed, unless the other changed it", () => {
    expect(grids(merge(base, removePanel(base, "a"), base).doc)).toEqual(["b 4,0 4x4"]);
    expect(grids(merge(base, base, removePanel(base, "a")).doc)).toEqual(["b 4,0 4x4"]);
    const kept = merge(base, patchPanel(base, "a", { title: "Mine" }), removePanel(base, "a"));
    expect(kept.clashes).toEqual([{ kind: "panel", name: "Mine" }]);
    expect(grids(kept.doc)).toHaveLength(2);
    const gone = merge(base, removePanel(base, "a"), patchPanel(base, "a", { title: "Theirs" }));
    expect(gone.clashes).toEqual([{ kind: "panel", name: "Theirs" }]);
    expect(grids(gone.doc)).toEqual(["b 4,0 4x4"]);
  });

  it("keeps both panels when both added one, under two ids and at two places", () => {
    const add = (title: string) =>
      addPanel(base, { title, source: { type: "sql", sql: title }, viz: { type: "table" } }).doc;
    const { doc: d, clashes } = merge(base, add("Mine"), add("Theirs"));
    expect(clashes).toEqual([]);
    expect((d.panels as Raw[]).map((p) => `${String(p.id)} ${String(p.title)}`)).toEqual([
      "a a",
      "b b",
      "panel_1 Theirs",
      "panel_2 Mine",
    ]);
    expect(new Set(grids(d).map((g) => g.split(" ")[1])).size).toBe(4);
  });

  it("takes the order only they gave the filters, with what I added after them", () => {
    const vars = (d: Raw) => variablesOf(d).map((v) => v.name);
    const three = addVariable(addVariable(addVariable(base)));
    const [one, two, last] = variablesOf(three);
    const theirs = { ...three, variables: [last, one, two] };
    expect(vars(merge(three, three, theirs).doc)).toEqual(["filter_3", "filter_1", "filter_2"]);
    const mine = patchVariable(addVariable(three), 0, { label: "Mine" });
    const { doc: d, clashes } = merge(three, mine, theirs);
    expect(clashes).toEqual([]);
    expect(vars(d)).toEqual(["filter_3", "filter_1", "filter_2", "filter_4"]);
    expect(variablesOf(d)[1]?.label).toBe("Mine");
    // One that they removed stays removed, and an order of mine stays mine.
    expect(vars(merge(three, three, { ...three, variables: [last, one] }).doc)).toEqual(["filter_3", "filter_1"]);
    expect(vars(merge(three, theirs, three).doc)).toEqual(["filter_3", "filter_1", "filter_2"]);
  });

  it("keeps the place at which one of us put a new filter, and names the filters when both moved them", () => {
    const named = (...names: string[]): Raw => ({
      ...base,
      variables: names.map((name) => ({ name, label: name, kind: { type: "text" }, default: null })),
    });
    const merged = (mine: Raw, theirs: Raw) => {
      const { doc: d, clashes } = merge(named("a", "b"), mine, theirs);
      return [
        variablesOf(d)
          .map((v) => v.name)
          .join(" "),
        clashes.map((c) => c.name).join(" "),
      ];
    };
    const mine = patchPanel(named("a", "b"), "a", { title: "Mine" });
    expect(merged(mine, named("x", "a", "b"))).toEqual(["x a b", ""]);
    expect(merged(mine, named("a", "x", "y", "b"))).toEqual(["a x y b", ""]);
    expect(merged(named("x", "a", "y", "b"), named("a", "b"))).toEqual(["x a y b", ""]);
    expect(merged(named("a", "b", "m"), named("x", "a", "b", "t"))).toEqual(["x a b t m", ""]);
    // My order with theirs in it, before what it stood before.
    expect(merged(named("b", "a"), named("a", "x", "b"))).toEqual(["x b a", ""]);
    expect(merged(named("b", "a"), named("b", "a"))).toEqual(["b a", ""]);
    // Both added the same ones, and no order of before says whose stands.
    expect(merged(named("a", "b", "x", "y"), named("a", "b", "y", "x"))).toEqual(["a b x y", "Filters"]);
    expect(merged(named("x", "a", "b"), named("a", "x", "b"))).toEqual(["x a b", "Filters"]);
    expect(merged(named("a", "b", "x", "y"), named("b", "a", "x", "y"))).toEqual(["b a x y", ""]);
    expect(merged(named("a", "b", "x", "m", "y"), named("a", "b", "x", "y"))).toEqual(["a b x m y", ""]);
    const three = named("a", "b", "c");
    const both = merge(three, named("b", "a", "c"), named("c", "a", "b"));
    expect(variablesOf(both.doc).map((v) => v.name)).toEqual(["b", "a", "c"]);
    expect(both.clashes).toEqual([{ kind: "setting", name: "Filters" }]);
  });

  it("keeps my filter and names a clash when both added one under one name, which panel SQL refers to", () => {
    const add = (label: string) => patchVariable(addVariable(base), 0, { label });
    const { doc: d, clashes } = merge(base, add("Mine"), add("Theirs"));
    expect(variablesOf(d).map((v) => `${String(v.name)} ${String(v.label)}`)).toEqual(["filter_1 Mine"]);
    expect(clashes).toEqual([{ kind: "variable", name: "Mine" }]);
  });
});

describe("filters", () => {
  it("are added under a free name, changed in place and removed", () => {
    let d = addVariable(addVariable(blankDocument("Sales")));
    expect(variablesOf(d).map((v) => v.name)).toEqual(["filter_1", "filter_2"]);
    d = patchVariable(d, 1, { name: "region", kind: { type: "list", values: ["north"] } });
    expect(variablesOf(d)[1]).toEqual({
      name: "region",
      label: "",
      kind: { type: "list", values: ["north"] },
      default: null,
    });
    expect(variablesOf(removeVariable(d, 0)).map((v) => v.name)).toEqual(["region"]);
  });
});
