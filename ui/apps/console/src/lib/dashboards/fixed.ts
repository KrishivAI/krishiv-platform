// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The charts of a dashboard that its period does not change: their query reads neither of its ends.
import { readsPeriod } from "./bind.ts";
import type { Dashboard } from "./document.ts";

/** The ids of the panels whose query does not read the period. A saved query that cannot be read (its text is
 * undefined in `texts`) says nothing, so its panels are not among them. */
export function fixedPanels(d: Dashboard, texts: ReadonlyMap<string, unknown>): Set<string> {
  const fixed = d.panels.filter(({ source }) => {
    if (source.type === "sql") return !readsPeriod(source, d);
    const document = source.type === "saved_query" ? texts.get(source.name) : undefined;
    return document !== undefined && !readsPeriod(document, d);
  });
  return new Set(fixed.map((p) => p.id));
}
