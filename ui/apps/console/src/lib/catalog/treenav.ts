// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The catalog tree's keyboard model (WAI-ARIA tree view pattern): Up and Down move between visible rows, Home and
// End go to the ends, Right opens a closed node or enters an open one, Left closes an open node or goes to the
// parent, Enter inserts the row's name. Pure over the visible rows so the tree component only applies the answer.

/** A visible row: its depth (1 = top) and whether it is open (`null` for a leaf). */
export type TreeRow = { level: number; expanded: boolean | null };

/** What a key does to the row at `index`. */
export type TreeAction = { kind: "focus" | "expand" | "collapse" | "insert"; index: number };

/** The action of `key` on the row at `index`, or null when the key does nothing there. */
export function treeAction(rows: readonly TreeRow[], index: number, key: string): TreeAction | null {
  const row = rows[index];
  if (row === undefined) return null;
  const focus = (i: number): TreeAction | null => (i >= 0 && i < rows.length ? { kind: "focus", index: i } : null);
  switch (key) {
    case "ArrowDown":
      return focus(index + 1);
    case "ArrowUp":
      return focus(index - 1);
    case "Home":
      return focus(0);
    case "End":
      return focus(rows.length - 1);
    case "ArrowRight":
      if (row.expanded === false) return { kind: "expand", index };
      if (row.expanded === true && (rows[index + 1]?.level ?? 0) > row.level) return focus(index + 1);
      return null;
    case "ArrowLeft": {
      if (row.expanded === true) return { kind: "collapse", index };
      for (let i = index - 1; i >= 0; i--) if ((rows[i]?.level ?? 0) < row.level) return focus(i);
      return null;
    }
    case "Enter":
      return { kind: "insert", index };
    default:
      return null;
  }
}
