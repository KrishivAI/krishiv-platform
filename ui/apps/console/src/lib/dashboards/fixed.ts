// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The charts of a dashboard that its period does not change: their query reads neither of its ends.
import type { QueryClient } from "@tanstack/svelte-query";
import { readsPeriod } from "./bind.ts";
import type { Dashboard } from "./document.ts";
import { savedQueryQuery } from "./edit-queries.ts";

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

/** The documents of the saved queries the panels name; one the reader may not see is left out. */
export function savedTextsQuery(ws: string, d: Dashboard | undefined, client: QueryClient) {
  const names = [...new Set(d?.panels.flatMap((p) => (p.source.type === "saved_query" ? [p.source.name] : [])))].sort();
  return {
    queryKey: ["w", ws, "saved-query", "texts", names] as const,
    queryFn: async () => {
      const read = await Promise.allSettled(names.map((name) => client.fetchQuery(savedQueryQuery(ws, name))));
      return new Map<string, unknown>(
        read.flatMap((r, i) => (r.status === "fulfilled" ? [[names[i] ?? "", r.value.document] as const] : [])),
      );
    },
    enabled: d !== undefined && d.time_range !== null && names.length > 0,
    staleTime: 60_000,
  };
}
