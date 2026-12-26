// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import type { CatalogColumn } from "./objects.ts";

/** The columns that hold every word of the search in their name, type or comment, in the table's own order. */
export function columnsMatching(columns: CatalogColumn[], search: string): CatalogColumn[] {
  const words = search.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return columns;
  return columns.filter((c) => {
    const text = `${c.name} ${c.type} ${c.comment ?? ""}`.toLowerCase();
    return words.every((w) => text.includes(w));
  });
}
