// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { problems } from "./check.ts";
import { readDashboard } from "./document.ts";
import { blankDocument, MAX_PANELS, type Raw } from "./edit.ts";
import { appendNew, dropAt, fills, flows, inOrder, linesOf, moveTo, setWidth, without } from "./flow.ts";

const panel = (id: string, x: number, y: number, w = 6, h = 4, more: Raw = {}): Raw => ({
  id,
  title: id,
  grid: { x, y, w, h },
  source: { type: "sql", sql: "SELECT 1" },
  viz: { type: "table" },
  ...more,
});
const doc = (panels: Raw[]): Raw => ({ ...blankDocument("Sales"), panels });
const cells = (d: Raw) => readDashboard(d).panels.map(({ id, grid: g }) => `${id} ${g.x},${g.y} ${g.w}x${g.h}`);
const three = doc([panel("c", 6, 4), panel("a", 0, 0, 12), panel("b", 0, 4)]);

describe("the order", () => {
  it("is from the top and from the left, whatever the stored order", () => {
    expect(inOrder(three).map((p) => p.id)).toEqual(["a", "b", "c"]);
  });

  it("moves a panel and lays the rows out again, by the server's rules", () => {
    const moved = moveTo(three, "c", 0);
    expect(cells(moved)).toEqual(["c 0,0 6x4", "a 0,4 12x4", "b 0,8 6x4"]);
    expect(problems(moved)).toEqual([]);
  });

  it("does not change the document when nothing moves", () => {
    expect(moveTo(three, "a", -1)).toBe(three);
    expect(moveTo(three, "c", 9)).toBe(three);
    expect(moveTo(three, "gone", 0)).toBe(three);
    expect(setWidth(three, "b", 6)).toBe(three);
  });

  it("starts the next row under the tallest of a row", () => {
    const d = doc([panel("a", 0, 0, 6, 2), panel("b", 6, 0, 6, 7), panel("c", 0, 7, 6, 3)]);
    expect(cells(moveTo(d, "b", 0))).toEqual(["b 0,0 6x7", "a 6,0 6x2", "c 0,7 6x3"]);
  });

  it("puts a dragged panel before or after the one under the pointer", () => {
    expect([dropAt(0, 2, true), dropAt(0, 2, false), dropAt(2, 0, false), dropAt(2, 0, true)]).toEqual([2, 1, 0, 1]);
    // Over its neighbour, not yet past the middle: it stays.
    expect(dropAt(0, 1, false)).toBe(0);
  });
});

describe("the width", () => {
  it("goes from a quarter of the page to all of it", () => {
    expect(cells(setWidth(three, "a", 1))[0]).toBe("a 0,0 3x4");
    expect(cells(setWidth(three, "c", 40))).toEqual(["a 0,0 12x4", "b 0,4 6x4", "c 0,8 12x4"]);
  });

  it("fills a wider grid only when no row has a hole", () => {
    expect(fills([12, 6, 6, 6, 6], 18)).toBe(true);
    expect(fills([12, 6, 6], 18)).toBe(false);
    expect(fills([6, 12, 12, 6], 18)).toBe(true);
    expect(fills([], 18)).toBe(false);
  });
});

describe("adding and removing", () => {
  it("closes the hole a panel leaves", () => {
    expect(cells(without(three, "b"))).toEqual(["a 0,0 12x4", "c 0,4 6x4"]);
  });

  it("adds at the end, beside the last when there is room", () => {
    const added = appendNew(without(three, "b"), {
      title: "Note",
      source: { type: "none" },
      viz: { type: "text", markdown: "x" },
    });
    expect(added && cells(added.doc)).toEqual(["a 0,0 12x4", "c 0,4 6x4", "panel_1 6,4 6x2"]);
  });

  it("leaves cells somebody placed where they are", () => {
    // Two half-width panels under each other, a gap, and one at the right.
    const placed = doc([panel("a", 0, 0), panel("b", 0, 4), panel("c", 6, 12)]);
    expect(cells(without(placed, "a"))).toEqual(["b 0,4 6x4", "c 6,12 6x4"]);
    expect(cells(without(placed, "c"))).toEqual(["a 0,0 6x4", "b 0,4 6x4"]);
    const note = { title: "Note", source: { type: "none" }, viz: { type: "text", markdown: "x" } } as const;
    const added = appendNew(placed, note);
    expect(added && cells(added.doc)).toEqual(["a 0,0 6x4", "b 0,4 6x4", "c 6,12 6x4", "panel_1 0,16 6x2"]);
    const beside = appendNew(without(placed, "c"), note);
    expect(beside && cells(beside.doc)).toEqual(["a 0,0 6x4", "b 0,4 6x4", "panel_1 6,4 6x2"]);
    // The place beside the last is taken by a tall one of the row before.
    const tall = doc([panel("a", 6, 0, 6, 9), panel("b", 0, 4)]);
    const under = appendNew(tall, note);
    expect(under && cells(under.doc)).toEqual(["a 6,0 6x9", "b 0,4 6x4", "panel_1 0,9 6x2"]);
    for (const one of [added, beside, under]) expect(problems(one?.doc ?? {})).toEqual([]);
  });

  it("removes a panel where what stays has no room in rows", () => {
    const tall = doc([panel("a", 0, 0, 6, 1000), ...["b", "c", "d"].map((id, i) => panel(id, 6, i * 300, 6, 300))]);
    expect(cells(without(tall, "d"))).toEqual(["a 0,0 6x1000", "b 6,0 6x300", "c 6,300 6x300"]);
  });

  it("stops at the server's number of panels", () => {
    const full = doc(Array.from({ length: MAX_PANELS }, (_, i) => panel(`p${i}`, 0, i, 12, 1)));
    expect(appendNew(full, { title: "x", source: { type: "none" }, viz: { type: "text", markdown: "x" } })).toBeNull();
  });

  it("keeps the fields it does not know, and heights that cannot be laid out stay as they are", () => {
    const d = doc([
      { ...panel("a", 0, 0), grid: { x: 0, y: 0, w: 6, h: 4, pinned: true }, note: "kept" },
      panel("b", 6, 0),
    ]);
    expect(inOrder(moveTo(d, "a", 1))[1]).toMatchObject({ note: "kept", grid: { x: 6, pinned: true } });
    const tall = doc([panel("a", 0, 0, 12, 600), panel("b", 0, 600, 12, 400)]);
    expect(appendNew(tall, { title: "x", source: { type: "none" }, viz: { type: "table" } })).toBeNull();
  });
});

describe("the places on the page", () => {
  const of = (panels: Raw[]) => readDashboard(doc(panels)).panels;
  const lines = (panels: Raw[]) => [...linesOf(of(panels))].map(([id, { from, to }]) => `${id} ${from}-${to}`);

  it("keep a panel under another when the place beside it is free", () => {
    const under = [panel("a", 0, 0), panel("b", 0, 4)];
    expect(lines(under)).toEqual(["a 1-2", "b 2-3"]);
    expect(flows(of(under))).toBe(false);
  });

  it("let a tall panel stand beside two", () => {
    const tall = [panel("a", 0, 0, 6, 8), panel("b", 6, 0), panel("c", 6, 4)];
    expect(lines(tall)).toEqual(["a 1-3", "b 1-2", "c 2-3"]);
    expect(flows(of(tall))).toBe(false);
  });

  it("have no row for a height at which nothing starts", () => {
    expect(lines([panel("a", 0, 0, 12), panel("b", 0, 20, 12)])).toEqual(["a 1-2", "b 2-3"]);
  });

  it("are those of panels that follow each other once they were laid out", () => {
    const d = doc([panel("a", 0, 0, 6, 2), panel("b", 6, 0, 6, 7), panel("c", 0, 7, 6, 3)]);
    expect(flows(readDashboard(d).panels)).toBe(true);
    expect(flows(readDashboard(moveTo(d, "c", 0)).panels)).toBe(true);
    expect(flows(of([panel("a", 0, 0, 3), panel("b", 6, 0)]))).toBe(false);
  });
});
