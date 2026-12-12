// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The catalog tree's keyboard model (WAI-ARIA tree view): one test per key over a small visible tree.
import { describe, expect, it } from "vitest";
import { treeAction, type TreeRow } from "./treenav.ts";

// cat (open) > sch (closed), cat2 (closed, empty is unknown until read), a leaf column row at the end.
const rows: TreeRow[] = [
  { level: 1, expanded: true },
  { level: 2, expanded: false },
  { level: 2, expanded: true },
  { level: 3, expanded: null },
  { level: 1, expanded: false },
];

describe("treeAction", () => {
  it("moves down and up, stopping at the ends", () => {
    expect(treeAction(rows, 0, "ArrowDown")).toEqual({ kind: "focus", index: 1 });
    expect(treeAction(rows, 4, "ArrowDown")).toBeNull();
    expect(treeAction(rows, 1, "ArrowUp")).toEqual({ kind: "focus", index: 0 });
    expect(treeAction(rows, 0, "ArrowUp")).toBeNull();
  });

  it("goes to the first and last row with Home and End", () => {
    expect(treeAction(rows, 3, "Home")).toEqual({ kind: "focus", index: 0 });
    expect(treeAction(rows, 1, "End")).toEqual({ kind: "focus", index: 4 });
  });

  it("opens a closed node with Right, then enters it", () => {
    expect(treeAction(rows, 1, "ArrowRight")).toEqual({ kind: "expand", index: 1 });
    expect(treeAction(rows, 2, "ArrowRight")).toEqual({ kind: "focus", index: 3 });
    expect(treeAction(rows, 3, "ArrowRight")).toBeNull();
  });

  it("does not enter an open node whose children are not shown yet", () => {
    expect(
      treeAction(
        [
          { level: 1, expanded: true },
          { level: 1, expanded: false },
        ],
        0,
        "ArrowRight",
      ),
    ).toBeNull();
  });

  it("closes an open node with Left, else goes to the parent", () => {
    expect(treeAction(rows, 2, "ArrowLeft")).toEqual({ kind: "collapse", index: 2 });
    expect(treeAction(rows, 3, "ArrowLeft")).toEqual({ kind: "focus", index: 2 });
    expect(treeAction(rows, 1, "ArrowLeft")).toEqual({ kind: "focus", index: 0 });
    expect(treeAction(rows, 4, "ArrowLeft")).toBeNull();
  });

  it("inserts the name with Enter and ignores other keys", () => {
    expect(treeAction(rows, 3, "Enter")).toEqual({ kind: "insert", index: 3 });
    expect(treeAction(rows, 3, "a")).toBeNull();
    expect(treeAction([], 0, "ArrowDown")).toBeNull();
  });
});
